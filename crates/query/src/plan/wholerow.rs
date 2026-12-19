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
//! - a set operation's or DISTINCT subquery's, or a function's: a
//!   PlaceHolderVar its scan computes, still marked as the whole-row Var
//!   (EXPLAIN's `ss.*`), which a UNION ALL appendrel's members translate
//!   (`adjust_appendrel_attrs`);
//! - a join's: a PlaceHolderVar the join computes ([`place_join_placeholders`]
//!   decides after pull-up), else (or for any other relation)
//!   `CASE WHEN <present> THEN ROW(...) END`, with `<present>` a constant
//!   `true` computed at a relation that has a row whenever the join does.
//!
//! ponytail: a relation that can't carry the `true` (VALUES) keeps the ROW
//! where it would need one.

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
    q.for_each_expr_mut(|e| {
        crate::rewrite::sublinks_mut(e, &mut |sq| null_whole_rows(cat, sq));
    });
    null_whole_rows_level(cat, q);
}

/// [`null_whole_rows`] of `q`'s own level only (it nests no queries).
pub(crate) fn null_whole_rows_level(cat: &catalog::CatalogSnapshot, q: &mut Query) {
    let mut nulls = BTreeSet::new();
    for n in &q.jointree.fromlist {
        nullable_items(n, false, &mut nulls);
    }
    // RETURNING of UPDATE/DELETE: the Vars it reads end the target list
    let extras = super::returning_extras_block(q);
    replace_rows(cat, q, &nulls);
    super::refresh_returning_extras(q, extras);
}

/// Whole-row references to the plain tables of a level that joins (after
/// pull-up): a PlaceHolderVar the table's scan computes, as stock's
/// whole-row Var is in the scan's reltarget (`build_base_rel_tlists`; no
/// physical tlist then, createplan.c `use_physical_tlist`).
// ponytail: single-table levels keep the ROW (the scan computes the final
// target list there anyway)
pub(crate) fn scan_whole_rows(cat: &catalog::CatalogSnapshot, q: &mut Query) {
    if !matches!(
        q.command_type,
        CmdType::Select | CmdType::Update | CmdType::Delete
    ) {
        return;
    }
    let mut rels = BTreeSet::new();
    for n in &q.jointree.fromlist {
        super::rels_of(n, &mut rels);
    }
    // (a grouped level's scan computes the grouping input, not the final
    // target list)
    let grouped = q.has_aggs || !q.group_clause.is_empty() || !q.grouping_sets.is_empty();
    // (nor does a plain inheritance parent's: its members compute its
    // whole row, adjust_appendrel_attrs, keeping dropped columns' values;
    // a partitioned table's members get the projection, inherit.rs)
    let inh = rels.first().is_some_and(|&r| {
        super::is_inh_parent(cat, &q.rte(r).kind)
            && !matches!(q.rte(r).kind, RteKind::Relation { relkind: b'p', .. })
    });
    if rels.len() < 2 && !grouped && !inh {
        return;
    }
    // (and of the relations computing their whole-row Var at their scan;
    // not the UPDATE/DELETE target's, read through its row identity)
    rels.remove(&q.result_relation);
    rels.retain(|&r| match &q.rte(r).kind {
        RteKind::Subquery(sub) => !takes_column(sub),
        RteKind::Function { .. } | RteKind::Values { .. } => true,
        _ => plain_table(q.rte(r)),
    });
    let extras = super::returning_extras_block(q);
    replace_rows(cat, q, &rels);
    super::refresh_returning_extras(q, extras);
}

/// Replace the whole-row ROWs of relations `targets` by their recipes.
fn replace_rows(cat: &catalog::CatalogSnapshot, q: &mut Query, targets: &BTreeSet<usize>) {
    let nulls = targets;
    if nulls.is_empty() {
        return;
    }
    // The whole-row ROWs in a placeholder's expression of a relation it is
    // computed at (a pulled-up subquery's output) stay: the placeholder is
    // computed at the scan and nulled as a whole, and a placeholder can't
    // read another one there. A row of another relation (a LATERAL
    // reference) is that relation's value, passed in as a parameter.
    const HIDE: usize = 1 << (usize::BITS - 2);
    for p in &mut q.placeholders {
        let mut scope = p.eval_at.clone();
        scope.insert(p.rti);
        map_rows(&mut p.expr, 0, &mut |r, d| {
            (r.wholerow.2 == d && scope.contains(&r.wholerow.0)).then(|| {
                let mut r = r.clone();
                r.wholerow.0 += HIDE;
                Expr::Row(r)
            })
        });
    }
    replace_rows_in(cat, q, nulls);
    for p in &mut q.placeholders {
        map_rows(&mut p.expr, 0, &mut |r, _| {
            (r.wholerow.0 > HIDE).then(|| {
                let mut r = r.clone();
                r.wholerow.0 -= HIDE;
                Expr::Row(r)
            })
        });
    }
}

fn replace_rows_in(cat: &catalog::CatalogSnapshot, q: &mut Query, nulls: &BTreeSet<usize>) {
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
    let n0 = q.placeholders.len();
    for (rti, row) in rows {
        if let Some(r) = recipe(cat, q, rti, row) {
            recipes.insert(rti, r);
        }
    }
    if recipes.is_empty() {
        return;
    }
    // (their Vars marked where they are read, below)
    let mut made: Vec<&Expr> = (recipes.values())
        .map(|r| match r {
            Recipe::Var(e) | Recipe::Case(e) => e,
        })
        .collect();
    made.extend(q.placeholders[n0..].iter().map(|p| &p.expr));
    let made = var_ids(&made);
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
    // a kept subquery's or a function's row is its whole-row Var at its
    // scan (`ss.*`; a UNION ALL's members translate it)
    // matches src/backend/optimizer/util/appendinfo.c
    // adjust_appendrel_attrs_mutator (a whole-row Var of the parent)
    for p in &mut q.placeholders[n0..] {
        if let Expr::Row(r) = &mut p.expr
            && matches!(
                q.rtable[p.rti - 1].kind,
                RteKind::Subquery(_) | RteKind::Function { .. } | RteKind::Values { .. }
            )
        {
            r.wholerow = Syn(p.rti, 0, 0);
        }
    }
    remark(q, &made);
}

/// The (varno, varattno) of the level-0 Vars of `exprs`.
pub(super) fn var_ids(exprs: &[&Expr]) -> BTreeSet<(usize, i16)> {
    let mut out = BTreeSet::new();
    for e in exprs {
        walk_expr(e, 0, &mut |e, d| {
            if let Expr::Var(v) = e
                && v.varlevelsup == d
            {
                out.insert((v.varno, v.varattno));
            }
            true
        });
    }
    out
}

/// The Vars `ids` of `q` marked with the outer joins nulling them where
/// they are read: they stand for stock's whole-row Vars and
/// PlaceHolderVars, which carry the marks of where they are read.
pub(super) fn remark(q: &mut Query, ids: &BTreeSet<(usize, i16)>) {
    if !ids.is_empty() {
        crate::nodes::nullingrels::mark_positional(q, &|v| ids.contains(&(v.varno, v.varattno)));
    }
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

/// The join tree node at or under `n` whose relations are `rels`.
fn node_of<'a>(n: &'a JoinNode, rels: &BTreeSet<usize>) -> Option<&'a JoinNode> {
    let mut mine = BTreeSet::new();
    super::rels_of(n, &mut mine);
    if mine == *rels {
        return Some(n);
    }
    match n {
        JoinNode::Join(j) if rels.is_subset(&mine) => {
            node_of(&j.larg, rels).or_else(|| node_of(&j.rarg, rels))
        }
        _ => None,
    }
}

/// A placeholder of `expr` computed at table `rti`'s scan: its Var.
pub(super) fn placeholder(q: &mut Query, rti: usize, expr: Expr) -> Expr {
    let attno = PHV_ATTNO + q.placeholders.iter().filter(|p| p.rti == rti).count() as i16;
    let v = crate::analyze::var(rti, attno, expr.typ(), expr.typmod(), expr.collation());
    q.placeholders.push(PlaceHolder {
        rti,
        attno,
        expr,
        eval_at: BTreeSet::new(),
    });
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
        // the whole-row Var its scan computes
        RteKind::Subquery(sub) if !takes_column(sub) => {
            Some(Recipe::Var(placeholder(q, rti, Expr::Row(row))))
        }
        RteKind::Function { .. } | RteKind::Values { .. } if own(&row) => {
            // (a named composite's row as that type: its version stamped,
            // like the row mark's, ExecEvalWholeRowVar)
            let mut row = row;
            if let Some((t, _)) = super::function_rowtype(cat, rte) {
                row.row_typeid = t;
            }
            Some(Recipe::Var(placeholder(q, rti, Expr::Row(row))))
        }
        RteKind::Join { aliasvars, .. } if aliasvars.len() != row.args.len() => None,
        RteKind::Join { .. } => {
            let n = q.jointree.fromlist.iter().find_map(|n| find_node(n, rti))?;
            let mut eval_at = BTreeSet::new();
            super::rels_of(n, &mut eval_at);
            let attno = PHV_ATTNO + q.placeholders.iter().filter(|p| p.rti == rti).count() as i16;
            let expr = Expr::Row(row);
            let v = crate::analyze::var(rti, attno, expr.typ(), expr.typmod(), expr.collation());
            q.placeholders.push(PlaceHolder {
                rti,
                attno,
                expr,
                eval_at,
            });
            Some(Recipe::Var(v))
        }
        RteKind::Subquery(_) | RteKind::Cte { .. } => {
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

/// After pull-up, before planning (placeholder.c `find_placeholder_info`):
/// each join PlaceHolderVar's `ph_eval_at`, the relations of its scope its
/// expression reads (else the scope), with both sides of the outer joins
/// in the scope nulling them (stock's Vars' `varnullingrels`). One of a
/// single plain table becomes that table's scan's; one read only above
/// the join search (`joins`: there is one), not by quals, LATERAL items or
/// other placeholders, stays the join's; any other is replaced by
/// `CASE WHEN <present> THEN <expr> END`.
// matches src/backend/optimizer/util/placeholder.c find_placeholder_info
pub(super) fn place_join_placeholders(q: &mut Query, joins: bool) {
    let mut made = BTreeSet::new();
    let mut i = 0;
    while i < q.placeholders.len() {
        let p = &q.placeholders[i];
        if p.eval_at.is_empty() {
            i += 1;
            continue;
        }
        let (rti, attno, scope) = (p.rti, p.attno, p.eval_at.clone());
        let used = super::sublinks::level_varnos(&p.expr, 0);
        let mut eval: BTreeSet<usize> = &used & &scope;
        if eval.is_empty() {
            eval = scope.clone();
        }
        loop {
            let before = eval.len();
            for n in &q.jointree.fromlist {
                outer_sides(n, &scope, &mut eval);
            }
            if eval.len() == before {
                break;
            }
        }
        // one RESULT entry's: a column of it (its subquery's output)
        if joins
            && let [r] = eval.iter().copied().collect::<Vec<_>>()[..]
            && super::pullup::result_column(q, r, rti, attno, i)
        {
            continue;
        }
        let keep = joins && (eval.len() > 1 || plain_table(q.rte(*eval.first().unwrap())));
        if keep && eval.len() == 1 {
            // the scan's
            let r = *eval.first().unwrap();
            let a = PHV_ATTNO
                + q.placeholders
                    .iter()
                    .filter(|p| p.rti == r && p.eval_at.is_empty())
                    .count() as i16;
            let p = &mut q.placeholders[i];
            (p.rti, p.attno, p.eval_at) = (r, a, BTreeSet::new());
            let v = crate::analyze::var(r, a, p.expr.typ(), p.expr.typmod(), p.expr.collation());
            made.extend(var_ids(&[&v, &q.placeholders[i].expr]));
            replace_var(q, rti, attno, &v);
        } else if keep {
            q.placeholders[i].eval_at = eval;
        } else {
            let p = q.placeholders.remove(i);
            // (a join alias's node, else the one of the scope's relations)
            let n = (q.jointree.fromlist.iter())
                .find_map(|n| find_node(n, rti).or_else(|| node_of(n, &scope)))
                .cloned();
            let e = match n.and_then(|n| present(q, &n)) {
                Some(present) => Expr::Case(CaseExpr {
                    casetype: p.expr.typ(),
                    casecollid: p.expr.collation(),
                    arg: None,
                    args: vec![CaseWhen {
                        expr: present,
                        result: p.expr.clone(),
                        location: Loc(-1),
                    }],
                    defresult: Box::new(crate::analyze::null_const(p.expr.typ())),
                    location: Loc(-1),
                }),
                // ponytail: not nulled
                None => p.expr,
            };
            made.extend(var_ids(&[&e]));
            replace_var(q, rti, attno, &e);
            continue;
        }
        i += 1;
    }
    remark(q, &made);
}

/// Both sides of the outer joins at or under `n` whose relations are all
/// in `scope` and whose nullable side has a relation of `eval`, into `eval`.
fn outer_sides(n: &JoinNode, scope: &BTreeSet<usize>, eval: &mut BTreeSet<usize>) {
    let JoinNode::Join(j) = n else { return };
    outer_sides(&j.larg, scope, eval);
    outer_sides(&j.rarg, scope, eval);
    let (mut l, mut r) = (BTreeSet::new(), BTreeSet::new());
    super::rels_of(&j.larg, &mut l);
    super::rels_of(&j.rarg, &mut r);
    let nulls = match j.jointype {
        JoinType::Left => r.clone(),
        JoinType::Right => l.clone(),
        JoinType::Full => &l | &r,
        _ => return,
    };
    if l.is_subset(scope) && r.is_subset(scope) && !nulls.is_disjoint(eval) {
        eval.extend(l);
        eval.extend(r);
    }
}

/// Placeholder `i`'s Var `(rti, attno)` is read by a LATERAL item other
/// than a subquery or another placeholder (not only by quals, above the
/// join search or as a parameter of a LATERAL subquery).
pub(super) fn reads_below(q: &Query, i: usize, rti: usize, attno: i16) -> bool {
    let mut found = false;
    let mut f = |e: &Expr, d: u32| {
        if let Expr::Var(v) = e
            && (v.varno, v.varattno, v.varlevelsup) == (rti, attno, d)
        {
            found = true;
        }
        !found
    };
    for (k, p) in q.placeholders.iter().enumerate() {
        if k != i {
            walk_expr(&p.expr, 0, &mut f);
        }
    }
    for rte in &q.rtable {
        for e in rte
            .security_quals
            .iter()
            .chain(rte.tablesample.iter().flat_map(|t| t.exprs()))
        {
            walk_expr(e, 0, &mut f);
        }
        match &rte.kind {
            RteKind::Function { functions, .. } => functions
                .iter()
                .for_each(|x| walk_expr(&x.funcexpr, 0, &mut f)),
            RteKind::Values { lists, .. } => {
                lists.iter().flatten().for_each(|e| walk_expr(e, 0, &mut f))
            }
            RteKind::TableFunc(tf) => tf.exprs().for_each(|e| walk_expr(e, 0, &mut f)),
            _ => {}
        }
    }
    found
}

/// Every Var `(rti, attno)` of `q` (any depth) replaced by `e`.
fn replace_var(q: &mut Query, rti: usize, attno: i16, e: &Expr) {
    crate::nodes::read::map_query_vars(q, 0, &mut |v, d| {
        ((v.varno, v.varattno, v.varlevelsup) == (rti, attno, d)).then(|| level_copy(e, d))
    });
}

/// A level-0 expression that is true where `n` has a row and NULL where an
/// outer join above null-extends it.
fn present(q: &mut Query, n: &JoinNode) -> Option<Expr> {
    match n {
        JoinNode::Rel(r) => {
            let r = *r;
            let rte = &q.rtable[r - 1];
            if plain_table(rte) || matches!(rte.kind, RteKind::Cte { .. }) {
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
    // FieldSelect of a level-0 whole-row Var), which outer joins null already
    if let Expr::FieldSelect(fs) = e
        && let Expr::Row(r) = &mut fs.arg
        && r.wholerow.0 > 0
        && r.wholerow.2 == 0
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
    q.for_each_expr_mut(|e| {
        map_rows(e, depth, f);
    });
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            map_query_rows(sq, depth + 1, f);
        }
    }
    for c in &mut q.cte_list {
        map_query_rows(&mut c.query, depth + 1, f);
    }
}

/// Add `off` to the relation of the whole-row markers referring to
/// `q`'s own level (at `depth`), as merging `q` into its parent offsets its
/// Vars' varnos.
pub(super) fn offset_rows(q: &mut Query, depth: u32, off: usize) {
    fn expr(e: &mut Expr, depth: u32, off: usize) {
        if let Expr::Row(r) = e
            && r.wholerow.0 > 0
            && r.wholerow.2 == depth
        {
            r.wholerow.0 += off;
        }
        if let Expr::SubLink(s) = e {
            offset_rows(&mut s.subselect, depth + 1, off);
        }
        for c in e.children_mut() {
            expr(c, depth, off);
        }
    }
    q.for_each_expr_mut(|e| {
        expr(e, depth, off);
    });
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            offset_rows(sq, depth + 1, off);
        }
    }
    for c in &mut q.cte_list {
        offset_rows(&mut c.query, depth + 1, off);
    }
}
