//! Whole-row references to relations an outer join can null. The analyzer
//! expands a whole-row Var into the ROW of its columns ([`RowExpr`]
//! `wholerow`); above the outer join that null-extends the relation that
//! row would be `(,,)`, where stock's whole-row Var is NULL. So before
//! pull-up each such row becomes a value computed below the join and
//! nulled with the rest of the relation's columns:
//!
//! - a table's: a PlaceHolderVar its scan computes (stock evaluates the
//!   whole-row Var at the scan too);
//! - a FROM subquery's: an extra output column of the subquery,
//!   which pull-up turns into a PlaceHolderVar like any non-strict output
//!   (`pullup_replace_vars_callback`'s whole-row RowExpr);
//! - a join's (or any other): `CASE WHEN <present> THEN ROW(...) END`,
//!   with `<present>` a constant `true` computed at a relation that has a
//!   row whenever the join does.
//!
//! ponytail: stock evaluates a join's whole row as a PlaceHolderVar at the
//! join (no PHVs at joins here), so EXPLAIN shows the CASE instead; a
//! relation that can't carry the `true` (a function, VALUES, a set
//! operation) keeps the ROW.

use super::clauses::bool_const;
use super::pullup::plain_table;
use crate::nodes::read::level_copy;
use crate::nodes::*;
use parser::ast::JoinType;
use std::collections::{BTreeMap, BTreeSet};

/// What replaces the whole-row ROWs of one relation.
enum Recipe {
    /// This (level-0) Var.
    Var(Expr),
    /// `CASE WHEN <this level-0 expression> THEN ROW(...) END`.
    Case(Expr),
}

/// Rewrite the whole-row references to relations an outer join nulls, in
/// `q` and the queries in it.
// matches src/backend/optimizer/prep/prepjointree.c
// pullup_replace_vars_callback (a whole-row Var under an outer join)
pub(crate) fn null_whole_rows(cat: &catalog::CatalogSnapshot, q: &mut Query) {
    // the nested queries' own levels first
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            null_whole_rows(cat, sq);
        }
    }
    for c in &mut q.cte_list {
        null_whole_rows(cat, &mut c.query);
    }
    for e in q.exprs_mut() {
        crate::rewrite::sublinks_mut(e, &mut |sq| null_whole_rows(cat, sq));
    }
    // ponytail: not in UPDATE/DELETE/MERGE (their scans compute no
    // PlaceHolderVars yet), which keep the ROW
    if q.command_type != CmdType::Select {
        return;
    }
    let mut nulls = BTreeSet::new();
    for n in &q.jointree.fromlist {
        nullable_items(n, false, &mut nulls);
    }
    if nulls.is_empty() {
        return;
    }
    // the rows referring to them (one of each, at level 0)
    let mut rows: BTreeMap<usize, RowExpr> = BTreeMap::new();
    map_query_rows(q, 0, &mut |r, d| {
        if r.wholerow.2 == d && nulls.contains(&r.wholerow.0) {
            rows.entry(r.wholerow.0).or_insert_with(|| {
                let mut r = r.clone();
                for a in &mut r.args {
                    adjust_levels(a, -(d as i32), d);
                }
                r.wholerow = Syn::default();
                r
            });
        }
        None
    });
    let mut recipes = BTreeMap::new();
    for (rti, row) in rows {
        if let Some(r) = recipe(cat, q, rti, row) {
            recipes.insert(rti, r);
        }
    }
    if recipes.is_empty() {
        return;
    }
    map_query_rows(q, 0, &mut |r, d| {
        if r.wholerow.2 != d {
            return None;
        }
        let rec = recipes.get(&r.wholerow.0)?;
        Some(match rec {
            Recipe::Var(v) => level_copy(v, d),
            Recipe::Case(present) => {
                let mut row = r.clone();
                row.wholerow = Syn::default();
                Expr::Case(CaseExpr {
                    casetype: row.row_typeid,
                    casecollid: 0,
                    arg: None,
                    args: vec![CaseWhen {
                        expr: level_copy(present, d),
                        result: Expr::Row(row),
                        location: Loc(-1),
                    }],
                    defresult: Box::new(crate::analyze::null_const(r.row_typeid)),
                    location: Loc(-1),
                })
            }
        })
    });
}

/// The relations and joins (range table indexes) on the nullable side of
/// some outer join at or under `n`.
fn nullable_items(n: &JoinNode, under: bool, out: &mut BTreeSet<usize>) {
    match n {
        JoinNode::Rel(r) => {
            if under {
                out.insert(*r);
            }
        }
        JoinNode::Join(j) => {
            if under {
                out.insert(j.rtindex);
            }
            let (l, r) = match j.jointype {
                JoinType::Left => (under, true),
                JoinType::Right => (true, under),
                JoinType::Full => (true, true),
                _ => (under, under),
            };
            nullable_items(&j.larg, l, out);
            nullable_items(&j.rarg, r, out);
        }
    }
}

fn find_node(n: &JoinNode, rti: usize) -> Option<&JoinNode> {
    match n {
        JoinNode::Rel(r) => (*r == rti).then_some(n),
        JoinNode::Join(j) if j.rtindex == rti => Some(n),
        JoinNode::Join(j) => find_node(&j.larg, rti).or_else(|| find_node(&j.rarg, rti)),
    }
}

/// A placeholder of `expr` computed at table `rti`'s scan: its Var.
fn placeholder(q: &mut Query, rti: usize, expr: Expr) -> Expr {
    let attno = PHV_ATTNO + q.placeholders.iter().filter(|p| p.rti == rti).count() as i16;
    let v = crate::analyze::var(rti, attno, expr.typ(), expr.typmod(), expr.collation());
    q.placeholders.push(PlaceHolder { rti, attno, expr });
    v
}

/// A FROM subquery that can take an extra junk output column.
fn takes_column(sub: &Query) -> bool {
    sub.set_operations.is_none() && sub.distinct_clause.is_empty()
}

/// `expr` as a new output column of subquery `rti` (after the named
/// ones, which EXPLAIN shows as `rti.*`): its Var.
fn add_output(q: &mut Query, rti: usize, expr: Expr) -> Expr {
    let RteKind::Subquery(sub) = &mut q.rtable[rti - 1].kind else {
        unreachable!("a subquery")
    };
    let at = sub.target_list.iter().filter(|t| !t.resjunk).count();
    for t in &mut sub.target_list[at..] {
        t.resno += 1;
    }
    let resno = at as i16 + 1;
    let v = crate::analyze::var(rti, resno, expr.typ(), expr.typmod(), expr.collation());
    sub.target_list.insert(
        at,
        TargetEntry {
            expr,
            resno,
            resname: None,
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        },
    );
    v
}

fn recipe(
    cat: &catalog::CatalogSnapshot,
    q: &mut Query,
    rti: usize,
    row: RowExpr,
) -> Option<Recipe> {
    let rte = q.rtable.get(rti - 1)?;
    let own = |r: &RowExpr| {
        r.args.iter().all(|a| match a {
            Expr::Var(v) => v.varno == rti && v.varlevelsup == 0,
            Expr::Const(c) => c.value.is_none(),
            _ => false,
        })
    };
    match &rte.kind {
        RteKind::Relation { .. } => (plain_table(rte) && own(&row))
            .then(|| Recipe::Var(placeholder(q, rti, Expr::Row(row)))),
        RteKind::Subquery(_) if !own(&row) => None,
        RteKind::Subquery(sub)
            if takes_column(sub)
                && !sub.target_list.iter().any(|t| super::has_srf(&t.expr))
                && !super::has_volatile(cat, sub) =>
        {
            // the row of the subquery's outputs
            let mut row = row;
            for a in &mut row.args {
                if let Expr::Var(v) = a {
                    *a = (sub.target_list.iter())
                        .find(|t| t.resno == v.varattno)?
                        .expr
                        .clone();
                }
            }
            Some(Recipe::Var(add_output(q, rti, Expr::Row(row))))
        }
        RteKind::Join { aliasvars, .. } if aliasvars.len() != row.args.len() => None,
        RteKind::Subquery(_) | RteKind::Join { .. } => {
            let n = q
                .jointree
                .fromlist
                .iter()
                .find_map(|n| find_node(n, rti))?
                .clone();
            present(q, &n).map(Recipe::Case)
        }
        _ => None,
    }
}

/// A level-0 expression that is true where `n` has a row and NULL where an
/// outer join above null-extends it.
fn present(q: &mut Query, n: &JoinNode) -> Option<Expr> {
    match n {
        JoinNode::Rel(r) => {
            let r = *r;
            let rte = &q.rtable[r - 1];
            if plain_table(rte) {
                Some(placeholder(q, r, bool_const(Some(true))))
            } else if matches!(&rte.kind, RteKind::Subquery(sub) if takes_column(sub)) {
                Some(add_output(q, r, bool_const(Some(true))))
            } else {
                None
            }
        }
        JoinNode::Join(j) => match j.jointype {
            JoinType::Inner => present(q, &j.larg).or_else(|| present(q, &j.rarg)),
            JoinType::Left => present(q, &j.larg),
            JoinType::Right => present(q, &j.rarg),
            JoinType::Full => {
                let (l, r) = (present(q, &j.larg)?, present(q, &j.rarg)?);
                Some(Expr::Bool(BoolExpr {
                    boolop: parser::ast::BoolExprType::Or,
                    args: vec![l, r],
                    location: Loc(-1),
                }))
            }
            _ => None,
        },
    }
}

/// Replace the whole-row ROWs `f` maps (top down) in `e`, at `depth`, and
/// in the queries in it.
fn map_rows(e: &mut Expr, depth: u32, f: &mut dyn FnMut(&RowExpr, u32) -> Option<Expr>) {
    errors::check_stack_depth_unwind();
    if let Expr::Row(r) = e
        && r.wholerow.0 > 0
        && let Some(n) = f(r, depth)
    {
        *e = n;
        return;
    }
    // a field of the row: folding makes it the column (stock folds the
    // FieldSelect of a whole-row Var), which outer joins null already
    if let Expr::FieldSelect(fs) = e
        && let Expr::Row(r) = &mut fs.arg
        && r.wholerow.0 > 0
    {
        for c in &mut r.args {
            map_rows(c, depth, f);
        }
        return;
    }
    if let Expr::SubLink(s) = e {
        map_query_rows(&mut s.subselect, depth + 1, f);
    }
    for c in e.children_mut() {
        map_rows(c, depth, f);
    }
}

fn map_query_rows(q: &mut Query, depth: u32, f: &mut dyn FnMut(&RowExpr, u32) -> Option<Expr>) {
    for e in q.exprs_mut() {
        map_rows(e, depth, f);
    }
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            map_query_rows(sq, depth + 1, f);
        }
    }
    for c in &mut q.cte_list {
        map_query_rows(&mut c.query, depth + 1, f);
    }
}
