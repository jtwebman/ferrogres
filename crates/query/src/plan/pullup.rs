//! FROM subqueries flattened into the query (prepjointree.c
//! `pull_up_subqueries` / `pull_up_simple_subquery` /
//! `is_simple_subquery` / `jointree_contains_lateral_outer_refs`): a
//! simple subquery's relations join the level, its WHERE goes to the
//! nearest place that filters the same rows, and its outputs replace the
//! Vars that read it. A FROM-less one under an inner join vanishes
//! (`remove_useless_result_rtes`).
//!
//! An output read above the outer join nulling it (or in a FULL JOIN's
//! quals) that isn't a strict expression of the subquery's own Vars
//! becomes a PlaceHolderVar (`pullup_replace_vars_callback`): a column of
//! the table that evaluates it ([`PlaceHolder`]); a FROM-less one there
//! stays a subquery (stock's RTE_RESULT, shown as a Result).
//!
//! ponytail: PlaceHolderVars are evaluated at one plain table only (not
//! at joins or RTE_RESULTs, no lateral ones), else the subquery stays a
//! subquery scan, as does one with a WHERE on the preserved side of an
//! outer join (no FromExpr nodes in our join tree), and whole-row
//! references.

use super::rels_of;
use super::sublinks::{and_of, from_node, is_simple, level_varnos, merge_level};
use crate::nodes::read::{level_copy, map_query_vars};
use crate::nodes::*;
use catalog::CatalogSnapshot;
use parser::ast::{BoolExprType, JoinType};
use std::collections::BTreeSet;

/// Where a join tree node is: its FROM list item and the larg (false) /
/// rarg (true) steps down from it.
#[derive(Clone, Debug)]
struct Path {
    top: usize,
    steps: Vec<bool>,
}

#[derive(Clone, Debug)]
struct Slot {
    rti: usize,
    path: Path,
    /// Quals placed here filter the same rows as below it (top level, an
    /// inner join, an outer join's nullable side, a semi join's inner).
    accepts: bool,
    /// The parent is an inner join (or a FROM list of more than one item)
    /// the node can vanish from, and whether the parent's own position
    /// accepts quals.
    vanish: Option<bool>,
    /// The lowest outer join above (`lowest_outer_join`).
    outer: Option<Path>,
    /// The lowest outer join that nulls the node.
    nulling: Option<Path>,
}

fn node_at<'a>(q: &'a mut Query, p: &Path) -> &'a mut JoinNode {
    let mut n = &mut q.jointree.fromlist[p.top];
    for &r in &p.steps {
        let JoinNode::Join(j) = n else {
            unreachable!("join tree path")
        };
        n = if r { &mut j.rarg } else { &mut j.larg };
    }
    n
}

fn collect(q: &Query, n: &JoinNode, s: Slot, out: &mut Vec<Slot>) {
    match n {
        JoinNode::Rel(rti) => {
            if matches!(q.rte(*rti).kind, RteKind::Subquery(_)) {
                out.push(Slot { rti: *rti, ..s });
            }
        }
        JoinNode::Join(j) => {
            let here = Some(s.path.clone());
            for (side, arg) in [(false, &j.larg), (true, &j.rarg)] {
                let mut path = s.path.clone();
                path.steps.push(side);
                let (accepts, outer, nulling) = match j.jointype {
                    JoinType::Inner => (true, s.outer.clone(), s.nulling.clone()),
                    JoinType::Left => (
                        side,
                        here.clone(),
                        if side {
                            here.clone()
                        } else {
                            s.nulling.clone()
                        },
                    ),
                    JoinType::Right => (
                        !side,
                        here.clone(),
                        if side {
                            s.nulling.clone()
                        } else {
                            here.clone()
                        },
                    ),
                    JoinType::Full => (false, here.clone(), here.clone()),
                    // semi/anti: the inner side isn't read above
                    _ => (side, here.clone(), s.nulling.clone()),
                };
                let vanish = (j.jointype == JoinType::Inner).then_some(s.accepts);
                let slot = Slot {
                    rti: 0,
                    path,
                    accepts,
                    vanish,
                    outer,
                    nulling,
                };
                collect(q, arg, slot, out);
            }
        }
    }
}

/// `pull_up_subqueries` of a plain SELECT.
pub(super) fn pull_up_subqueries(cat: &CatalogSnapshot, q: &mut Query) {
    if q.command_type != CmdType::Select
        || q.set_operations.is_some()
        || !q.row_marks.is_empty()
        || !q.locked.is_empty()
    {
        return;
    }
    let mut tried = BTreeSet::new();
    // where the next subquery WHERE goes among the top-level conjuncts
    let mut top_at = 0;
    loop {
        let mut slots = Vec::new();
        let many = q.jointree.fromlist.len() > 1;
        for (i, n) in q.jointree.fromlist.iter().enumerate() {
            let s = Slot {
                rti: 0,
                path: Path {
                    top: i,
                    steps: Vec::new(),
                },
                accepts: true,
                vanish: many.then_some(true),
                outer: None,
                nulling: None,
            };
            collect(q, n, s, &mut slots);
        }
        let Some(s) = slots.into_iter().find(|s| !tried.contains(&s.rti)) else {
            return;
        };
        tried.insert(s.rti);
        pull_up_one(cat, q, &s, &mut top_at);
    }
}

/// `contain_nonstrict_functions`.
fn nonstrict(cat: &CatalogSnapshot, e: &Expr) -> bool {
    let strict = |f: u32| cat.proc(f).is_some_and(|p| p.proisstrict);
    let mut found = false;
    walk_expr(e, 0, &mut |e, _| {
        found |= match e {
            Expr::Var(_) | Expr::Const(_) | Expr::Param(_) => false,
            Expr::Func(f) => !strict(f.funcid),
            Expr::Op(o) => o.kind != OpKind::Op || !strict(o.opfuncid),
            Expr::ScalarArrayOp(s) => !strict(s.opfuncid),
            Expr::Bool(b) => b.boolop != BoolExprType::Not,
            Expr::Relabel(_) | Expr::CoerceViaIO(_) | Expr::Collate(_) => false,
            Expr::SubscriptingRef(s) => s.refassgnexpr.is_some(),
            _ => true,
        };
        !found
    });
    found
}

/// Whether reading output `e` of a subquery above an outer join nulling
/// it needs a PlaceHolderVar (`pullup_replace_vars_callback`), in the
/// subquery's terms: a lateral reference, or no Var of the subquery's
/// own, or a non-strict construct.
fn needs_phv(cat: &CatalogSnapshot, e: &Expr) -> bool {
    match e {
        Expr::Var(v) => v.varlevelsup != 0,
        _ => level_varnos(e, 0).is_empty() || nonstrict(cat, e),
    }
}

/// `e` (at the scan of `rti`) with `rti`'s PlaceHolderVars replaced by
/// their expressions.
pub(super) fn expand_placeholders(q: &Query, rti: usize, e: &mut Expr) {
    crate::nodes::read::map_vars(e, 0, &mut |v, d| {
        if v.varno != rti || v.varlevelsup != d || v.varattno < PHV_ATTNO {
            return None;
        }
        let p = q
            .placeholders
            .iter()
            .find(|p| p.rti == rti && p.attno == v.varattno)?;
        Some(level_copy(&p.expr, d))
    });
}

/// Output `a` of subquery `s` is read above the outer join nulling it by
/// a qual, a LATERAL item other than a subquery or a placeholder (a join
/// PlaceHolderVar can't be, [`super::wholerow::place_join_placeholders`]).
fn reads_below(q: &mut Query, s: &Slot, a: i16) -> bool {
    let Some(n) = &s.nulling else { return false };
    let inside = std::mem::replace(node_at(q, n), JoinNode::Rel(usize::MAX));
    let r = super::wholerow::reads_below(q, usize::MAX, s.rti, a);
    *node_at(q, n) = inside;
    r
}

/// The quals of the FULL JOINs at and under `n`.
fn full_join_quals(n: &mut JoinNode) -> Vec<&mut Expr> {
    let JoinNode::Join(j) = n else {
        return Vec::new();
    };
    let j = &mut **j;
    let mut out = full_join_quals(&mut j.larg);
    out.extend(full_join_quals(&mut j.rarg));
    if j.jointype == JoinType::Full {
        out.extend(&mut j.quals);
    }
    out
}

/// A table whose scan can compute PlaceHolderVars
/// ([`super::Planner::virtual_scan`]).
pub(super) fn plain_table(rte: &RangeTblEntry) -> bool {
    matches!(
        rte.kind,
        RteKind::Relation {
            relkind: b'r' | b'm' | b'p',
            ..
        }
    )
}

/// `jointree_contains_lateral_outer_refs` (level-1 references of `sub`'s
/// join tree outside `safe`, where restricted).
fn lateral_outer_refs(n: &JoinNode, restricted: bool, safe: &BTreeSet<usize>) -> bool {
    let JoinNode::Join(j) = n else { return false };
    let (restricted, empty) = match j.jointype {
        JoinType::Inner => (restricted, false),
        _ => (true, true),
    };
    let safe = if empty { &BTreeSet::new() } else { safe };
    lateral_outer_refs(&j.larg, restricted, safe)
        || lateral_outer_refs(&j.rarg, restricted, safe)
        || restricted
            && j.quals
                .as_ref()
                .is_some_and(|w| !level_varnos(w, 1).is_subset(safe))
}

/// The attnums of `rti` read (at any depth) by `q` outside the node at
/// `skip`, if any; `None` for a whole-row reference.
fn reads_outside(q: &mut Query, rti: usize, skip: Option<&Path>) -> Option<BTreeSet<i16>> {
    let taken = skip.map(|p| std::mem::replace(node_at(q, p), JoinNode::Rel(usize::MAX)));
    let mut out = Some(BTreeSet::new());
    walk_query(q, 0, &mut |e, d| {
        if let Expr::Var(v) = e
            && v.varno == rti
            && v.varlevelsup == d
            && let Some(s) = &mut out
        {
            if v.varattno <= 0 {
                out = None;
            } else {
                s.insert(v.varattno);
            }
        }
        true
    });
    if let (Some(p), Some(n)) = (skip, taken) {
        *node_at(q, p) = n;
    }
    out
}

fn pull_up_one(cat: &CatalogSnapshot, q: &mut Query, s: &Slot, top_at: &mut usize) {
    let rte = q.rte(s.rti);
    let RteKind::Subquery(sub) = &rte.kind else {
        return;
    };
    if rte.security_barrier {
        return;
    }
    let mut sub = (**sub).clone();
    super::sublinks::pull_up_sublinks(cat, &mut sub);
    pull_up_subqueries(cat, &mut sub);
    simple_values_to_result(cat, &mut sub);
    if !is_simple(cat, &sub) || !sub.row_marks.is_empty() {
        return;
    }
    // is_simple_subquery's LATERAL rules
    let lat = super::sublinks::query_level_varnos(&sub, 1);
    if !lat.is_empty() {
        // ponytail: an inheritance parent's TABLESAMPLE can't read other
        // relations yet; it stays a LATERAL subquery scan
        if (sub.rtable.iter()).any(|r| {
            !plain_table(r)
                && (r.tablesample.iter()).any(|t| t.exprs().any(|e| !level_varnos(e, 1).is_empty()))
        }) {
            return;
        }
        let mut safe = BTreeSet::new();
        if let Some(p) = &s.outer {
            rels_of(node_at(q, p), &mut safe);
        }
        let restricted = s.outer.is_some();
        if sub
            .jointree
            .fromlist
            .iter()
            .any(|n| lateral_outer_refs(n, restricted, &safe))
            || restricted
                && (sub.jointree.quals.as_ref())
                    .is_some_and(|w| !level_varnos(w, 1).is_subset(&safe))
        {
            return;
        }
        if restricted {
            let mut tl = BTreeSet::new();
            for t in &sub.target_list {
                tl.extend(level_varnos(&t.expr, 1));
            }
            if !tl.is_subset(&safe) {
                return;
            }
        }
    }
    let Some(read) = reads_outside(q, s.rti, None) else {
        return;
    };
    // ponytail: stock wraps every output in a PlaceHolderVar under
    // grouping sets (`REPLACE_WRAP_ALL`); only distinct plain columns here
    if !q.grouping_sets.is_empty() {
        let mut cols = BTreeSet::new();
        for a in &read {
            match sub
                .target_list
                .iter()
                .find(|t| t.resno == *a)
                .map(|t| &t.expr)
            {
                Some(Expr::Var(v)) if v.varlevelsup == 0 && cols.insert((v.varno, v.varattno)) => {}
                _ => return,
            }
        }
    }
    // the outputs read above the outer join nulling it that need
    // PlaceHolderVars
    let mut phv_cols = Vec::new();
    let mut full = BTreeSet::new();
    if let Some(nulling) = &s.nulling {
        let Some(outside) = reads_outside(q, s.rti, Some(nulling)) else {
            return;
        };
        // and in FULL JOIN quals below it (`REPLACE_WRAP_VARFREE`)
        for e in full_join_quals(node_at(q, nulling)) {
            walk_expr(e, 0, &mut |e, d| {
                if let Expr::Var(v) = e
                    && v.varno == s.rti
                    && v.varlevelsup == d
                {
                    full.insert(v.varattno);
                }
                true
            });
        }
        for a in &outside | &full {
            let Some(t) = sub.target_list.iter().find(|t| t.resno == a) else {
                return;
            };
            if needs_phv(cat, &t.expr) {
                phv_cols.push(a);
            }
        }
    }
    // where its FROM list and WHERE go
    let empty = sub.jointree.fromlist.is_empty();
    let quals = sub.jointree.quals.is_some();
    // the sole FROM item: the query becomes FROM-less (stock's lone
    // RTE_RESULT)
    let sole = s.path.steps.is_empty() && q.jointree.fromlist.len() == 1;
    if empty && s.vanish.is_none() && !sole {
        // stays a FROM-less subquery: stock's RTE_RESULT
        q.rtable[s.rti - 1].kind = RteKind::Subquery(Box::new(sub));
        return;
    }
    // where each PlaceHolderVar is evaluated (`ph_eval_at`), in the
    // subquery's range table (FROM-less: in ours, the relation it
    // vanishes into): one plain table
    let mut eval_at = Vec::new();
    let sibling = (empty && !phv_cols.is_empty()).then(|| {
        let mut pp = s.path.clone();
        let side = pp.steps.pop()?;
        match node_at(q, &pp) {
            JoinNode::Join(j) => match if side { &j.larg } else { &j.rarg } {
                JoinNode::Rel(r) => Some(*r),
                _ => None,
            },
            _ => None,
        }
    });
    let mut subrels = BTreeSet::new();
    sub.jointree
        .fromlist
        .iter()
        .for_each(|n| rels_of(n, &mut subrels));
    for &a in &phv_cols {
        let e = &sub.target_list.iter().find(|t| t.resno == a).unwrap().expr;
        // ponytail: no lateral PlaceHolderVars (`ph_lateral`)
        if !level_varnos(e, 1).is_empty() {
            return;
        }
        let r = match sibling {
            Some(Some(r)) => plain_table(q.rte(r)).then_some(Some(r)),
            Some(None) => None,
            None => {
                let used = &level_varnos(e, 0) & &subrels;
                // (reading a relation an outer join in the subquery nulls,
                // like a PlaceHolderVar of it: not below that join)
                let mut nulls = BTreeSet::new();
                for n in &sub.jointree.fromlist {
                    super::nullable(n, &mut nulls);
                }
                let at = if used.is_empty() || !used.is_disjoint(&nulls) {
                    &subrels
                } else {
                    &used
                };
                match at.iter().collect::<Vec<_>>().as_slice() {
                    [r] if plain_table(sub.rte(**r)) => Some(Some(**r + q.rtable.len())),
                    // a join's, read only above the join search
                    [_, _, ..] if !full.contains(&a) && !reads_below(q, s, a) => Some(None),
                    _ => None,
                }
            }
        };
        // ponytail: one table or a join evaluates it; stock also evaluates
        // them at RTE_RESULTs, and reads them in quals
        let Some(r) = r else { return };
        eval_at.push((a, r));
    }
    let top = s.path.steps.is_empty();
    // ponytail: in a nested FromExpr a LATERAL WHERE wouldn't reduce the
    // outer joins beside it; in the top WHERE it would
    if top && let Some(w) = &sub.jointree.quals {
        let mut nulls = BTreeSet::new();
        for n in &q.jointree.fromlist {
            super::nullable(n, &mut nulls);
        }
        if !level_varnos(w, 1).is_disjoint(&nulls) {
            return;
        }
    }
    if quals && !s.accepts && !empty {
        let inner_join = matches!(sub.jointree.fromlist.as_slice(),
            [JoinNode::Join(j)] if j.jointype == JoinType::Inner);
        if sub.jointree.fromlist.len() < 2 && !inner_join {
            return;
        }
    }
    if empty {
        // the parent join's quals (and ours) move up a level
        let parent_quals = !top && {
            let mut pp = s.path.clone();
            pp.steps.pop();
            matches!(node_at(q, &pp), JoinNode::Join(j) if j.quals.is_some())
        };
        if (quals || parent_quals) && s.vanish == Some(false) {
            return;
        }
    }

    // pull it up
    if let RteKind::Subquery(dead) = &mut q.rtable[s.rti - 1].kind {
        dead.rtable.clear();
        dead.jointree = FromExpr::default();
        dead.target_list.clear();
    }
    let off = merge_level(q, &mut sub);
    // the join PlaceHolderVars' scopes have its relations now
    for p in &mut q.placeholders {
        if p.eval_at.remove(&s.rti) {
            p.eval_at.extend(subrels.iter().map(|r| r + off));
        }
    }
    let tlist = std::mem::take(&mut sub.target_list);
    let rti = s.rti;
    // the reads above the nulling outer join read the PlaceHolderVars
    let mut phvs = Vec::new();
    for (a, r) in eval_at {
        let e = tlist.iter().find(|t| t.resno == a).unwrap().expr.clone();
        // a join's: the Var of the subquery's entry, no scan reads it
        let (r, scope) = match r {
            Some(r) => (r, BTreeSet::new()),
            None => (rti, subrels.iter().map(|r| r + off).collect()),
        };
        let attno = PHV_ATTNO + q.placeholders.iter().filter(|p| p.rti == r).count() as i16;
        phvs.push((
            a,
            crate::analyze::var(r, attno, e.typ(), e.typmod(), e.collation()),
        ));
        q.placeholders.push(PlaceHolder {
            rti: r,
            attno,
            expr: e,
            eval_at: scope,
        });
    }
    if let Some(n) = s.nulling.as_ref().filter(|_| !phvs.is_empty()) {
        let inside = std::mem::replace(node_at(q, n), JoinNode::Rel(usize::MAX));
        map_query_vars(q, 0, &mut |v, d| {
            if v.varno != rti || v.varlevelsup != d {
                return None;
            }
            let (_, p) = phvs.iter().find(|p| p.0 == v.varattno)?;
            Some(level_copy(p, d))
        });
        *node_at(q, n) = inside;
        for e in full_join_quals(node_at(q, n)) {
            crate::nodes::read::map_vars(e, 0, &mut |v, d| {
                if v.varno != rti || v.varlevelsup != d {
                    return None;
                }
                let (_, p) = phvs.iter().find(|p| p.0 == v.varattno)?;
                Some(level_copy(p, d))
            });
        }
    }
    map_query_vars(q, 0, &mut |v, d| {
        if v.varno != rti || v.varlevelsup != d {
            return None;
        }
        let t = tlist.iter().find(|t| t.resno == v.varattno)?;
        Some(level_copy(&t.expr, d))
    });
    super::clauses::expand_whole_row_null_tests(q, 0, rti);
    // A relabeled output under a relabeling of the Var collapses, as the
    // eval_const_expressions after stock's pull-up does (applyRelabelType).
    for e in q.exprs_mut() {
        collapse_relabels(e);
    }
    let mut items = std::mem::take(&mut sub.jointree.fromlist);
    let mut wq = Vec::new();
    if let Some(w) = sub.jointree.quals.take() {
        super::conjuncts(w, &mut wq);
    }
    if top {
        let at = s.path.top;
        q.jointree.fromlist.splice(at..=at, items);
        add_top_quals(q, wq, top_at);
        return;
    }
    if !s.accepts && !wq.is_empty() {
        // on the inner join of the FROM list's items
        if items.len() > 1 {
            let mut n = from_node(items);
            if let JoinNode::Join(j) = &mut n {
                j.quals = Some(and_of(wq));
            }
            *node_at(q, &s.path) = n;
        } else if let [JoinNode::Join(j)] = items.as_mut_slice() {
            wq.extend(
                j.quals
                    .take()
                    .map(|e| {
                        let mut v = Vec::new();
                        super::conjuncts(e, &mut v);
                        v
                    })
                    .unwrap_or_default(),
            );
            j.quals = Some(and_of(wq));
            *node_at(q, &s.path) = items.pop().unwrap();
        }
        return;
    }
    let mut pp = s.path.clone();
    let side = pp.steps.pop().unwrap();
    if !empty {
        *node_at(q, &s.path) = from_node(items);
        let JoinNode::Join(j) = node_at(q, &pp) else {
            unreachable!()
        };
        prepend(&mut j.quals, wq);
        return;
    }
    // FROM-less under an inner join: the join becomes its other side,
    // its quals go up
    let JoinNode::Join(j) = std::mem::replace(node_at(q, &pp), JoinNode::Rel(0)) else {
        unreachable!()
    };
    let j = *j;
    let other = if side { j.larg } else { j.rarg };
    if let Some(w) = j.quals {
        super::conjuncts(w, &mut wq);
    }
    *node_at(q, &pp) = other;
    if wq.is_empty() {
        return;
    }
    if pp.steps.is_empty() {
        add_top_quals(q, wq, top_at);
    } else {
        pp.steps.pop();
        let JoinNode::Join(g) = node_at(q, &pp) else {
            unreachable!()
        };
        prepend(&mut g.quals, wq);
    }
}

/// `applyRelabelType`'s stripping of a relabeling under a relabeling.
fn collapse_relabels(e: &mut Expr) {
    for c in e.children_mut() {
        collapse_relabels(c);
    }
    if let Expr::Relabel(r) = e
        && matches!(*r.arg, Expr::Relabel(_))
    {
        let mut arg = (*r.arg).clone();
        while let Expr::Relabel(inner) = arg {
            arg = *inner.arg;
        }
        *e = if arg.typ() == r.resulttype
            && arg.typmod() == r.resulttypmod
            && arg.collation() == r.resultcollid
        {
            arg
        } else {
            *r.arg = arg;
            Expr::Relabel(r.clone())
        };
    }
}

fn prepend(quals: &mut Option<Expr>, mut wq: Vec<Expr>) {
    if wq.is_empty() {
        return;
    }
    if let Some(e) = quals.take() {
        super::conjuncts(e, &mut wq);
    }
    *quals = Some(and_of(wq));
}

/// A pulled-up WHERE among the top-level conjuncts, after earlier ones.
fn add_top_quals(q: &mut Query, wq: Vec<Expr>, top_at: &mut usize) {
    if wq.is_empty() {
        return;
    }
    let mut cs = Vec::new();
    if let Some(e) = q.jointree.quals.take() {
        super::conjuncts(e, &mut cs);
    }
    let at = (*top_at).min(cs.len());
    *top_at = at + wq.len();
    cs.splice(at..at, wq);
    q.jointree.quals = Some(and_of(cs));
}

/// `is_simple_values` + `pull_up_simple_values`: a query whose only
/// range table entry is a one-row VALUES becomes FROM-less, its Vars the
/// row's expressions (the entry stays, as stock's `*RESULT*`).
fn simple_values_to_result(cat: &CatalogSnapshot, q: &mut Query) {
    let ([rte], [JoinNode::Rel(1)]) = (q.rtable.as_slice(), q.jointree.fromlist.as_slice()) else {
        return;
    };
    let RteKind::Values { lists, .. } = &rte.kind else {
        return;
    };
    let [row] = lists.as_slice() else { return };
    if row
        .iter()
        .any(|e| super::has_srf(e) || super::cost::func_volatility(cat, e, b'v'))
    {
        return;
    }
    let row = row.clone();
    map_query_vars(q, 0, &mut |v, d| {
        if v.varno != 1 || v.varlevelsup != d || v.varattno <= 0 {
            return None;
        }
        Some(level_copy(row.get(v.varattno as usize - 1)?, d))
    });
    q.jointree.fromlist.clear();
    let rte = &mut q.rtable[0];
    rte.kind = RteKind::Values {
        lists: Vec::new(),
        coltypes: Vec::new(),
        coltypmods: Vec::new(),
    };
    rte.eref.aliasname = "*RESULT*".into();
    rte.alias = None;
}

/// prepjointree.c `pull_up_constant_function`: a FROM-list function
/// call that folded to a scalar constant goes away, its column replaced
/// by the constant.
// ponytail: top-level FROM items only (not inside joins).
pub(super) fn pull_up_constant_functions(cat: &CatalogSnapshot, q: &mut Query) {
    if q.command_type != CmdType::Select || !q.grouping_sets.is_empty() {
        return;
    }
    let mut i = 0;
    while i < q.jointree.fromlist.len() {
        let JoinNode::Rel(rti) = q.jointree.fromlist[i] else {
            i += 1;
            continue;
        };
        let k = match &q.rtable[rti - 1].kind {
            RteKind::Function {
                functions,
                ordinality: false,
            } => match functions.as_slice() {
                [f] if f.colcount == 1 && f.coldefs.is_empty() => match &f.funcexpr {
                    Expr::Const(k) if cat.typ(k.consttype).is_some_and(|t| t.typtype != b'c') => {
                        Some(k.clone())
                    }
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let Some(k) = k else {
            i += 1;
            continue;
        };
        let k = Expr::Const(k);
        map_query_vars(q, 0, &mut |v, d| {
            (v.varno == rti && v.varlevelsup == d && v.varattno == 1).then(|| level_copy(&k, d))
        });
        q.jointree.fromlist.remove(i);
    }
}
