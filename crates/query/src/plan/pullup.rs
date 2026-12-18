//! FROM subqueries flattened into the query (prepjointree.c
//! `pull_up_subqueries` / `pull_up_simple_subquery` /
//! `is_simple_subquery` / `jointree_contains_lateral_outer_refs`): a
//! simple subquery's relations join the level, its WHERE goes to the
//! nearest place that filters the same rows, and its outputs replace the
//! Vars that read it. A FROM-less one under an inner join vanishes; one
//! elsewhere (and a constant function in FROM, `pull_up_constant_function`)
//! is a RESULT entry: a FROM-less subquery entry `*RESULT*` whose columns
//! are its PlaceHolderVars. After outer-join reduction
//! `remove_useless_result_rtes` drops the RESULT entries whose one row
//! changes nothing, moving their PlaceHolderVars to what stays.
//!
//! An output read above the outer join nulling it (or in a FULL JOIN's
//! quals) that isn't a strict expression of the subquery's own Vars
//! becomes a PlaceHolderVar (`pullup_replace_vars_callback`): a column of
//! the table or RESULT entry that evaluates it ([`PlaceHolder`]).
//!
//! ponytail: PlaceHolderVars are evaluated at one plain table or RESULT
//! entry, or a join read only above the join search (no lateral ones),
//! else the subquery stays a subquery scan, as do whole-row references.
//! A FromExpr of one item under a join is an inner join with an empty
//! RESULT entry ([`empty_result`]), which the join search skips.

use super::rels_of;
use super::sublinks::{and_of, from_node, is_simple, level_varnos, merge_level};
use crate::nodes::read::{level_copy, map_query_vars};
use crate::nodes::*;
use catalog::CatalogSnapshot;
use parser::ast::{BoolExprType, JoinType};
use std::collections::{BTreeMap, BTreeSet};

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

/// `pull_up_subqueries` (prepjointree.c `pull_up_subqueries_recurse`):
/// the result relation is a table entry, never a subquery, so only the
/// FROM items are flattened (an INSERT's `*SELECT*`, its only one).
pub(super) fn pull_up_subqueries(cat: &CatalogSnapshot, q: &mut Query) {
    if q.set_operations.is_some() {
        return;
    }
    // (under FOR UPDATE a subquery is flattened unless it locks rows
    // itself, is_simple_subquery's hasForUpdate: preprocess_rowmarks then
    // marks its relations)
    let locking = !q.row_marks.is_empty() || !q.locked.is_empty();
    if !locking {
        // a query of a lone one-row VALUES (e.g. a set operation's leaf)
        simple_values_to_result(cat, q);
        const_functions_to_results(cat, q);
    }
    let mut tried = super::Relids::default();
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
        let n0 = q.rtable.len();
        pull_up_one(cat, q, &s, &mut top_at);
        // (the RESULT entries made, here or in it)
        tried.extend((n0 + 1..=q.rtable.len()).filter(|&r| q.rte(r).eref.aliasname == "*RESULT*"));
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

/// A RESULT entry of no columns and no quals: joining it changes nothing.
pub(super) fn empty_result(rte: &RangeTblEntry) -> bool {
    matches!(&rte.kind, RteKind::Subquery(sub) if sub.jointree.fromlist.is_empty()
        && sub.jointree.quals.is_none()
        && sub.target_list.is_empty()
        && sub.set_operations.is_none())
        && rte.eref.aliasname == "*RESULT*"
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

/// `f` run on `q` without its join PlaceHolderVars evaluated within
/// `side` (the nulled side holding the subquery): their reads of the
/// subquery's outputs are below the nulling outer join (stock's join alias
/// Vars inside them carry no nullingrels; `pullup_replace_vars_callback`).
fn without_inner_phvs<T>(
    q: &mut Query,
    side: &BTreeSet<usize>,
    f: impl FnOnce(&mut Query) -> T,
) -> T {
    let all = std::mem::take(&mut q.placeholders);
    let (inner, outer): (Vec<_>, Vec<_>) = all
        .into_iter()
        .enumerate()
        .partition(|(_, p)| !p.eval_at.is_empty() && p.eval_at.is_subset(side));
    let n = inner.len() + outer.len();
    q.placeholders = outer.into_iter().map(|x| x.1).collect();
    let r = f(q);
    let mut outer = std::mem::take(&mut q.placeholders).into_iter();
    let mut inner = inner.into_iter().peekable();
    for i in 0..n {
        let p = match inner.next_if(|x| x.0 == i) {
            Some(x) => x.1,
            None => outer.next().expect("placeholder"),
        };
        q.placeholders.push(p);
    }
    r
}

/// A temporary varno for reads [`renumber_alias_reads`] sets aside.
const HIDE_ALIAS: usize = usize::MAX - 2;

/// The joins of the side of `s`'s lowest nulling outer join that holds it:
/// `s` is not nulled within them, so their join columns' reads of it are
/// not nulled reads (stock's alias Vars carry the nullingrels, not the
/// Vars in `joinaliasvars`; `pullup_replace_vars_callback`).
fn alias_joins(q: &mut Query, s: &Slot) -> BTreeSet<usize> {
    fn joins(n: &JoinNode, out: &mut BTreeSet<usize>) {
        if let JoinNode::Join(j) = n {
            out.insert(j.rtindex);
            joins(&j.larg, out);
            joins(&j.rarg, out);
        }
    }
    let mut out = BTreeSet::new();
    if let Some(nulling) = &s.nulling {
        let mut side = nulling.clone();
        side.steps.push(s.path.steps[nulling.steps.len()]);
        joins(node_at(q, &side), &mut out);
    }
    out
}

fn syn_of(e: &Expr) -> Option<Syn> {
    match e {
        Expr::Coalesce(c) => Some(c.syn),
        Expr::Func(f) if f.funcformat == parser::ast::CoercionForm::ImplicitCast => Some(f.syn),
        _ => None,
    }
    .filter(|s| s.0 > 0)
}

/// The join that made each coerced or FULL JOIN merged USING column of
/// `q`'s joins ([`Syn`]): the column of a join over it names that join,
/// so follow the alias lists down.
fn alias_origins(q: &Query) -> BTreeMap<(usize, i16), usize> {
    let alias = |rti: usize, attno: i16| match &q.rtable.get(rti - 1)?.kind {
        RteKind::Join { aliasvars, .. } => aliasvars.get(attno as usize - 1).and_then(syn_of),
        _ => None,
    };
    let mut out = BTreeMap::new();
    for (i, rte) in q.rtable.iter().enumerate() {
        let RteKind::Join { aliasvars, .. } = &rte.kind else {
            continue;
        };
        for a in 1..=aliasvars.len() as i16 {
            let (mut rti, mut attno) = (i + 1, a);
            while let Some(s) = alias(rti, attno)
                && s.2 == 0
                && s.0 != rti
            {
                (rti, attno) = (s.0, s.1);
            }
            out.insert((i + 1, a), rti);
        }
    }
    out
}

/// The join that made the join column `e` (at depth `d`) is, if it is
/// one.
fn alias_of(origins: &BTreeMap<(usize, i16), usize>, e: &Expr, d: u32) -> Option<usize> {
    let s = syn_of(e).filter(|s| s.2 == d)?;
    origins.get(&(s.0, s.1)).copied()
}

/// The Vars of `from` in the join columns of `joins` as Vars of `to`.
fn renumber_alias_reads(q: &mut Query, joins: &BTreeSet<usize>, from: usize, to: usize) {
    if joins.is_empty() {
        return;
    }
    let origins = alias_origins(q);
    crate::nodes::read::map_query_exprs(q, 0, &mut |e, d| {
        if alias_of(&origins, e, d).is_some_and(|j| joins.contains(&j)) {
            crate::nodes::read::map_vars(e, d, &mut |v, vd| renumber(v, vd, from, to));
            return false;
        }
        true
    });
}

fn pull_up_one(cat: &CatalogSnapshot, q: &mut Query, s: &Slot, top_at: &mut usize) {
    let rte = q.rte(s.rti);
    let RteKind::Subquery(sub) = &rte.kind else {
        return;
    };
    // (a FromExpr's, no subquery)
    if from_marker(rte) {
        return;
    }
    // ponytail: a MERGE into a view with INSTEAD OF triggers reads the
    // view's columns by its entry ([`super::merge`]), so it stays; stock
    // flattens it and reads the old row as ROW(...)
    if rte.security_barrier || q.command_type == CmdType::Merge && s.rti == q.merge_target() {
        return;
    }
    let mut sub = (**sub).clone();
    super::sublinks::pull_up_sublinks(cat, &mut sub);
    pull_up_subqueries(cat, &mut sub);
    simple_values_to_result(cat, &mut sub);
    // (row marks pushed down into it go up with its relations; its own
    // FOR UPDATE keeps it: hasForUpdate)
    let marks = std::mem::take(&mut sub.row_marks);
    let locked = std::mem::take(&mut sub.locked);
    if !is_simple(cat, &sub) || marks.iter().any(|m| !m.pushed) {
        return;
    }
    sub.row_marks = marks;
    sub.locked = locked;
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
        // (get_relids_in_jointree with its joins' relids too)
        fn relids(n: &JoinNode, out: &mut BTreeSet<usize>) {
            rels_of(n, out);
            if let JoinNode::Join(j) = n {
                out.insert(j.rtindex);
                relids(&j.larg, out);
                relids(&j.rarg, out);
            }
        }
        let mut safe = BTreeSet::new();
        if let Some(p) = &s.outer {
            relids(node_at(q, p), &mut safe);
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
            // (a join PlaceHolderVar's: the relations evaluating it,
            // pull_varnos' ph_eval_at)
            let mut tl = BTreeSet::new();
            for t in &sub.target_list {
                walk_expr(&t.expr, 0, &mut |e, d| {
                    if let Expr::Var(v) = e
                        && v.varlevelsup == d + 1
                    {
                        match (q.placeholders.iter()).find(|p| {
                            (p.rti, p.attno) == (v.varno, v.varattno) && !p.eval_at.is_empty()
                        }) {
                            Some(p) => tl.extend(&p.eval_at),
                            None => {
                                tl.insert(v.varno);
                            }
                        }
                    }
                    true
                });
            }
            if !tl.is_subset(&safe) {
                return;
            }
        }
    }
    let Some(read) = reads_outside(q, s.rti, None) else {
        return;
    };
    // stock wraps every output in a PlaceHolderVar under grouping sets
    // (`REPLACE_WRAP_ALL`); here distinct plain columns stay Vars
    let mut gs_wrap = Vec::new();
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
                // a FROM-less one: a RESULT entry, every read of it a
                // PlaceHolderVar
                _ if sub.jointree.fromlist.is_empty() => {
                    q.rtable[s.rti - 1].kind = RteKind::Subquery(Box::new(sub));
                    return;
                }
                // (ponytail: not under an outer join, nor read by quals,
                // which stock matches to indexes through the PlaceHolderVar)
                Some(_) if s.nulling.is_none() => gs_wrap.push(*a),
                _ => return,
            }
        }
        fn quals<'a>(n: &'a JoinNode, out: &mut Vec<&'a Expr>) {
            if let JoinNode::Join(j) = n {
                quals(&j.larg, out);
                quals(&j.rarg, out);
                out.extend(&j.quals);
            }
        }
        let mut qs: Vec<&Expr> = q.jointree.quals.iter().collect();
        q.jointree.fromlist.iter().for_each(|n| quals(n, &mut qs));
        let mut in_quals = false;
        for e in qs {
            walk_expr(e, 0, &mut |e, d| {
                in_quals |= matches!(e, Expr::Var(v) if v.varno == s.rti
                    && v.varlevelsup == d && gs_wrap.contains(&v.varattno));
                !in_quals
            });
        }
        if in_quals {
            return;
        }
    }
    // the outputs read above the outer join nulling it that need
    // PlaceHolderVars
    let mut phv_cols = Vec::new();
    let mut full = BTreeSet::new();
    // the relations under the same lowest nulling outer join
    let mut same = BTreeSet::new();
    if let Some(nulling) = &s.nulling {
        let mut side = nulling.clone();
        side.steps.push(s.path.steps[nulling.steps.len()]);
        rels_of(node_at(q, &side), &mut same);
    }
    if let Some(nulling) = &s.nulling {
        let aj = alias_joins(q, s);
        renumber_alias_reads(q, &aj, s.rti, HIDE_ALIAS);
        let outside = without_inner_phvs(q, &same, |q| reads_outside(q, s.rti, Some(nulling)));
        crate::nodes::read::map_query_vars(q, 0, &mut |v, d| renumber(v, d, HIDE_ALIAS, s.rti));
        let Some(outside) = outside else {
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
        // (a join PlaceHolderVar's: the relations evaluating it)
        let lateral: Vec<(usize, i16, BTreeSet<usize>)> = (q.placeholders.iter())
            .filter(|p| !p.eval_at.is_empty())
            .map(|p| (p.rti, p.attno, p.eval_at.clone()))
            .collect();
        let lateral_rels = |e: &Expr| {
            let mut rels = BTreeSet::new();
            walk_expr(e, 0, &mut |e, d| {
                if let Expr::Var(v) = e
                    && v.varlevelsup == d + 1
                {
                    match lateral.iter().find(|p| (p.0, p.1) == (v.varno, v.varattno)) {
                        Some(p) => rels.extend(&p.2),
                        None => {
                            rels.insert(v.varno);
                        }
                    }
                }
                true
            });
            rels
        };
        for a in &outside | &full {
            let Some(t) = sub.target_list.iter().find(|t| t.resno == a) else {
                return;
            };
            // matches prepjointree.c pullup_replace_vars_callback: a
            // LATERAL reference to a relation under the same lowest
            // nulling outer join (alone, or in a strict expression) needs
            // no PlaceHolderVar
            let wrap = match &t.expr {
                Expr::Var(v) if v.varlevelsup == 1 => !lateral_rels(&t.expr).is_subset(&same),
                e if !level_varnos(e, 1).is_empty() => {
                    let nullable =
                        !level_varnos(e, 0).is_empty() || !lateral_rels(e).is_disjoint(&same);
                    !nullable || nonstrict(cat, e)
                }
                e => needs_phv(cat, e),
            };
            if wrap {
                phv_cols.push(a);
            }
        }
    }
    phv_cols.extend(
        gs_wrap
            .iter()
            .filter(|a| !phv_cols.contains(a))
            .collect::<Vec<_>>(),
    );
    // where its FROM list and WHERE go
    let empty = sub.jointree.fromlist.is_empty();
    let quals = sub.jointree.quals.is_some();
    // the sole FROM item: the query becomes FROM-less (stock's lone
    // RTE_RESULT)
    let sole = s.path.steps.is_empty() && q.jointree.fromlist.len() == 1;
    if empty && s.vanish.is_none() && !sole {
        return keep_result(q, s, sub);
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
    // (an empty RESULT entry beside another item of an inner join is
    // stock's FromExpr holding a WHERE, no relation: the join search skips
    // it, so no join's relids cover it)
    // matches src/backend/optimizer/prep/prepjointree.c pull_up_simple_subquery
    fn skipped(q: &Query, n: &JoinNode, out: &mut BTreeSet<usize>) {
        if let JoinNode::Join(j) = n {
            let empty = |n: &JoinNode| matches!(n, JoinNode::Rel(r) if empty_result(q.rte(*r)));
            if j.jointype == JoinType::Inner {
                for (a, b) in [(&j.larg, &j.rarg), (&j.rarg, &j.larg)] {
                    if let JoinNode::Rel(r) = a
                        && empty(a)
                        && !empty(b)
                    {
                        out.insert(*r);
                    }
                }
            }
            skipped(q, &j.larg, out);
            skipped(q, &j.rarg, out);
        }
    }
    let mut skip = BTreeSet::new();
    sub.jointree
        .fromlist
        .iter()
        .for_each(|n| skipped(&sub, n, &mut skip));
    subrels.retain(|r| !skip.contains(r));
    for &a in &phv_cols {
        let e = &sub.target_list.iter().find(|t| t.resno == a).unwrap().expr;
        // a lateral one (`ph_lateral`): evaluated at one plain table of the
        // subquery, whose scan reads the other relations as nested loop
        // parameters (ponytail: not at a join or RESULT entry)
        let lateral = !level_varnos(e, 1).is_empty();
        if lateral && sibling.is_some() {
            return keep_result(q, s, sub);
        }
        let r = match sibling {
            Some(Some(r)) => (plain_table(q.rte(r))
                || result_rel(cat, q, &JoinNode::Rel(r)).is_some())
            .then_some(Some(r)),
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
                let kept = (sub.jointree.fromlist.iter())
                    .find_map(|n| kept_result(cat, &sub, n))
                    .filter(|_| level_varnos(e, 0).is_empty());
                match at.iter().collect::<Vec<_>>().as_slice() {
                    // a constant: a column of a RESULT entry that stays
                    _ if kept.is_some() && !lateral => Some(kept.map(|r| r + q.rtable.len())),
                    // (or a function scan: set_function_pathlist's
                    // reltarget computes it too)
                    [r] if plain_table(sub.rte(**r))
                        || matches!(
                            sub.rte(**r).kind,
                            RteKind::Function { .. } | RteKind::Relation { relkind: b'f', .. }
                        ) =>
                    {
                        Some(Some(**r + q.rtable.len()))
                    }
                    // a join's, read only above the join search
                    [_, _, ..] if !full.contains(&a) => Some(None),
                    _ => None,
                }
            }
        };
        // ponytail: one table or a join evaluates it; stock also evaluates
        // them at RTE_RESULTs, and reads them in quals
        let Some(r) = r else {
            return keep_result(q, s, sub);
        };
        eval_at.push((a, r));
    }
    let top = s.path.steps.is_empty();
    // a LATERAL WHERE reading an outer join's nullable side stays on the
    // subquery's items (a nested FromExpr: it reduces no outer join
    // beside it, as the top WHERE would)
    let own_where = top
        && sub.jointree.quals.as_ref().is_some_and(|w| {
            let mut nulls = BTreeSet::new();
            for n in &q.jointree.fromlist {
                super::nullable(n, &mut nulls);
            }
            !level_varnos(w, 1).is_disjoint(&nulls)
        });
    if own_where && empty {
        return keep_result(q, s, sub);
    }
    if empty {
        // the parent join's quals (and ours) move up a level
        let parent_quals = !top && {
            let mut pp = s.path.clone();
            pp.steps.pop();
            matches!(node_at(q, &pp), JoinNode::Join(j) if j.quals.is_some())
        };
        if (quals || parent_quals) && s.vanish == Some(false) {
            return keep_result(q, s, sub);
        }
    }

    // pull it up
    if let RteKind::Subquery(dead) = &mut q.rtable[s.rti - 1].kind {
        dead.rtable.clear();
        dead.jointree = FromExpr::default();
        dead.target_list.clear();
    }
    let off = merge_level(q, &mut sub);
    let own = off + 1..=q.rtable.len();
    // (its row marks are the parent's now)
    for m in std::mem::take(&mut sub.row_marks) {
        q.row_marks.push(RowMark {
            rti: m.rti + off,
            ..m
        });
    }
    q.locked.extend(sub.locked.iter().map(|r| r + off));
    let top_nulling = crate::nodes::nullingrels::top_nulling(q);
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
        // a RESULT entry's column
        if let Some(r) = r
            && let RteKind::Subquery(rs) = &mut q.rtable[r - 1].kind
        {
            let resno = rs.target_list.len() as i16 + 1;
            let v = crate::analyze::var(r, resno, e.typ(), e.typmod(), e.collation());
            let mut e = e;
            adjust_levels(&mut e, 1, 0);
            rs.target_list.push(TargetEntry {
                expr: e,
                resno,
                resname: None,
                ressortgroupref: 0,
                resorigtbl: 0,
                resorigcol: 0,
                resjunk: false,
            });
            phvs.push((a, v));
            continue;
        }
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
        let aj = alias_joins(q, s);
        renumber_alias_reads(q, &aj, rti, HIDE_ALIAS);
        let inside = std::mem::replace(node_at(q, n), JoinNode::Rel(usize::MAX));
        same.remove(&rti);
        same.extend(subrels.iter().map(|r| r + off));
        without_inner_phvs(q, &same, |q| {
            map_query_vars(q, 0, &mut |v, d| {
                if v.varno != rti || v.varlevelsup != d {
                    return None;
                }
                let (_, p) = phvs.iter().find(|p| p.0 == v.varattno)?;
                Some(replaced_nulling(level_copy(p, d), v, d, &own, &top_nulling))
            })
        });
        *node_at(q, n) = inside;
        for e in full_join_quals(node_at(q, n)) {
            crate::nodes::read::map_vars(e, 0, &mut |v, d| {
                if v.varno != rti || v.varlevelsup != d {
                    return None;
                }
                let (_, p) = phvs.iter().find(|p| p.0 == v.varattno)?;
                Some(replaced_nulling(level_copy(p, d), v, d, &own, &top_nulling))
            });
        }
        map_query_vars(q, 0, &mut |v, d| renumber(v, d, HIDE_ALIAS, rti));
    }
    if !gs_wrap.is_empty() {
        map_query_vars(q, 0, &mut |v, d| {
            if v.varno != rti || v.varlevelsup != d || !gs_wrap.contains(&v.varattno) {
                return None;
            }
            let (_, p) = phvs.iter().find(|p| p.0 == v.varattno)?;
            Some(replaced_nulling(level_copy(p, d), v, d, &own, &top_nulling))
        });
    }
    map_query_vars(q, 0, &mut |v, d| {
        if v.varno != rti || v.varlevelsup != d {
            return None;
        }
        let t = tlist.iter().find(|t| t.resno == v.varattno)?;
        Some(replaced_nulling(
            level_copy(&t.expr, d),
            v,
            d,
            &own,
            &top_nulling,
        ))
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
    if own_where {
        let at = s.path.top;
        let n = match items.len() {
            1 => one_item_from(q, items.pop().unwrap(), s.rti),
            _ => from_node(items),
        };
        let mut n = n;
        if let JoinNode::Join(j) = &mut n {
            j.quals = Some(and_of(wq));
        }
        q.jointree.fromlist[at] = n;
        return;
    }
    if top {
        let at = s.path.top;
        // (a FROM list of its own among others: from_collapse_limit sees
        // it, deconstruct_recurse)
        if items.len() > 1 && q.jointree.fromlist.len() > 1 {
            // (a volatile variable-free conjunct runs where they are
            // joined: distribute_qual_to_rels' qualscope)
            let (vol, rest): (Vec<Expr>, Vec<Expr>) =
                wq.into_iter().partition(|e| volatile_const(cat, e));
            wq = rest;
            let mut n = from_node(items);
            if let JoinNode::Join(j) = &mut n
                && !vol.is_empty()
            {
                j.quals = Some(and_of(vol));
            }
            q.jointree.fromlist[at] = n;
        } else if items.len() == 1
            && q.jointree.fromlist.len() > 1
            && wq.iter().any(|e| volatile_const(cat, e))
        {
            // (and one item's stays on it: its FromExpr's qualscope)
            let (vol, rest): (Vec<Expr>, Vec<Expr>) =
                wq.into_iter().partition(|e| volatile_const(cat, e));
            wq = rest;
            let mut n = one_item_from(q, items.pop().unwrap(), s.rti);
            if let JoinNode::Join(j) = &mut n {
                j.quals = Some(and_of(vol));
            }
            q.jointree.fromlist[at] = n;
        } else {
            q.jointree.fromlist.splice(at..=at, items);
        }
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
        } else if let [JoinNode::Join(j)] = items.as_mut_slice()
            && j.jointype == JoinType::Inner
        {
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
        } else {
            let mut n = one_item_from(q, items.pop().unwrap(), s.rti);
            if let JoinNode::Join(j) = &mut n {
                j.quals = Some(and_of(wq));
            }
            *node_at(q, &s.path) = n;
        }
        return;
    }
    let mut pp = s.path.clone();
    let side = pp.steps.pop().unwrap();
    if !empty {
        // (a variable-free conjunct stays the FROM list's gating qual:
        // distribute_qual_to_rels' qualscope)
        let is_const = |e: &Expr| {
            level_varnos(e, 0).is_empty()
                && !matches!(e, Expr::SubLink(_))
                && !super::cost::func_volatility(cat, e, b'v')
        };
        // (and a volatile one where the FROM list's items are joined, or
        // on its one item)
        let vol = |e: &Expr| volatile_const(cat, e);
        let mut n = match items.len() {
            // a lone join's quals are its ON's, not the WHERE's: a
            // FromExpr of its own holds those
            1 if matches!(items[0], JoinNode::Join(_)) && wq.iter().any(is_const)
                || wq.iter().any(vol) =>
            {
                one_item_from(q, items.pop().unwrap(), s.rti)
            }
            _ => from_node(items),
        };
        if let JoinNode::Join(j) = &mut n {
            let (consts, rest): (Vec<Expr>, Vec<Expr>) =
                (wq.into_iter()).partition(|e| is_const(e) || vol(e));
            wq = rest;
            if !consts.is_empty() {
                j.quals = Some(and_of(consts));
            }
        }
        *node_at(q, &s.path) = n;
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

/// A FROM-less subquery that stays: stock's RTE_RESULT (under a FromExpr
/// with its WHERE). The reads of its outputs above the outer join nulling
/// it (and in FULL JOIN quals under that) are its PlaceHolderVars and stay
/// Vars of it; the others read the outputs themselves
/// (`pullup_replace_vars_callback`).
fn keep_result(q: &mut Query, s: &Slot, sub: Query) {
    // (one with a FROM list stays as it was)
    if !sub.jointree.fromlist.is_empty() {
        return;
    }
    // ponytail: a lateral item under the nulling join counts as above it
    let rti = s.rti;
    let hide = usize::MAX - 1;
    if let Some(n) = &s.nulling {
        let aj = alias_joins(q, s);
        renumber_alias_reads(q, &aj, rti, HIDE_ALIAS);
        let inside = std::mem::replace(node_at(q, n), JoinNode::Rel(usize::MAX));
        map_query_vars(q, 0, &mut |v, d| renumber(v, d, rti, hide));
        *node_at(q, n) = inside;
        for e in full_join_quals(node_at(q, n)) {
            crate::nodes::read::map_vars(e, 0, &mut |v, d| renumber(v, d, rti, hide));
        }
        map_query_vars(q, 0, &mut |v, d| renumber(v, d, HIDE_ALIAS, rti));
    }
    map_query_vars(q, 0, &mut |v, d| {
        if v.varno != rti || v.varlevelsup != d {
            return None;
        }
        Some(level_copy(&result_output(&sub, v.varattno)?, d))
    });
    // the entry is a new `*RESULT*` one at the end (replace_empty_jointree's,
    // pulled up); the subquery's stays, dead
    let colnames = q.rtable[rti - 1].eref.colnames.clone();
    q.rtable.push(RangeTblEntry::new(
        RteKind::Subquery(Box::new(sub)),
        None,
        Alias {
            aliasname: "*RESULT*".into(),
            colnames,
        },
    ));
    let new = q.rtable.len();
    if let RteKind::Subquery(dead) = &mut q.rtable[rti - 1].kind {
        dead.rtable.clear();
        dead.jointree = FromExpr::default();
        dead.target_list.clear();
    }
    *node_at(q, &s.path) = JoinNode::Rel(new);
    map_query_vars(q, 0, &mut |v, d| renumber(v, d, hide, new));
    for p in &mut q.placeholders {
        if p.eval_at.remove(&rti) {
            p.eval_at.insert(new);
        }
    }
    compact_result(q, new);
}

/// Only the outputs of RESULT entry `rti` still read stay, renumbered (a
/// RESULT's columns are its PlaceHolderVars).
fn compact_result(q: &mut Query, rti: usize) {
    let Some(read) = reads_of(q, rti) else { return };
    let RteKind::Subquery(sub) = &mut q.rtable[rti - 1].kind else {
        return;
    };
    let mut map = Vec::new();
    sub.target_list.retain(|t| read.contains(&t.resno));
    let old = std::mem::take(&mut q.rtable[rti - 1].eref.colnames);
    let RteKind::Subquery(sub) = &mut q.rtable[rti - 1].kind else {
        unreachable!()
    };
    let mut names = Vec::new();
    for (i, t) in sub.target_list.iter_mut().enumerate() {
        map.push((t.resno, i as i16 + 1));
        names.push(
            (old.get(t.resno as usize - 1).cloned())
                .or_else(|| t.resname.clone())
                .unwrap_or_else(|| "?column?".into()),
        );
        t.resno = i as i16 + 1;
    }
    q.rtable[rti - 1].eref.colnames = names.into();
    map_query_vars(q, 0, &mut |v, d| {
        if v.varno != rti || v.varlevelsup != d {
            return None;
        }
        let (_, a) = map.iter().find(|m| m.0 == v.varattno)?;
        Some(Expr::Var(Var {
            varattno: *a,
            ..v.clone()
        }))
    });
}

/// The attnums of `rti` read (at any depth) in `q`; `None` for a
/// whole-row reference.
fn reads_of(q: &Query, rti: usize) -> Option<BTreeSet<i16>> {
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
    out
}

/// `e` replacing Var `v` (at depth `d`) of a subquery pulled up, whose
/// entries are `own` now, with `v`'s nullingrels: on `e` if it is a Var
/// or PlaceHolderVar, else on its Vars, a LATERAL reference's only those
/// that can null it (`top`: each entry's nulling above the join tree).
// matches src/backend/optimizer/prep/prepjointree.c pullup_replace_vars_callback
fn replaced_nulling(
    mut e: Expr,
    v: &Var,
    d: u32,
    own: &std::ops::RangeInclusive<usize>,
    top: &[BTreeSet<usize>],
) -> Expr {
    if v.varnullingrels.is_empty() {
        return e;
    }
    if let Expr::Var(x) = &mut e
        && x.varlevelsup == d
    {
        x.varnullingrels.extend(v.varnullingrels.iter());
        return e;
    }
    crate::nodes::read::map_exprs(&mut e, d, &mut |e, dd| {
        if let Expr::Var(x) = e
            && x.varlevelsup == dd
        {
            if own.contains(&x.varno) {
                x.varnullingrels.extend(v.varnullingrels.iter());
            } else if let Some(t) = top.get(x.varno) {
                x.varnullingrels.extend(v.varnullingrels.intersection(t));
            }
        }
        true
    });
    e
}

/// `v` (at depth `d`) of entry `from` as one of entry `to`.
fn renumber(v: &Var, d: u32, from: usize, to: usize) -> Option<Expr> {
    (v.varno == from && v.varlevelsup == d).then(|| {
        Expr::Var(Var {
            varno: to,
            ..v.clone()
        })
    })
}

/// Output `a` of FROM-less `sub`, in the terms of the query above.
fn result_output(sub: &Query, a: i16) -> Option<Expr> {
    let mut e = sub.target_list.iter().find(|t| t.resno == a)?.expr.clone();
    adjust_levels(&mut e, -1, 1);
    Some(e)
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

/// A FromExpr of one item (to hold a pulled-up subquery's WHERE): an
/// inner join with an empty RESULT entry, which the join search skips.
// matches src/backend/optimizer/prep/prepjointree.c pull_up_simple_subquery
// (the subquery's FromExpr replaces its RangeTblRef whole)
// (the entry takes the pulled-up subquery's slot, which nothing reads any
// more, so later entries keep stock's range table numbers)
// (its alias `*FROM*` tells it from stock's RTE_RESULTs: [`from_marker`])
pub(super) fn one_item_from(q: &mut Query, item: JoinNode, slot: usize) -> JoinNode {
    q.rtable[slot - 1] = RangeTblEntry::new(
        RteKind::Subquery(Box::new(crate::analyze::empty_query(CmdType::Select))),
        Some(Alias {
            aliasname: FROM_MARKER.into(),
            colnames: Default::default(),
        }),
        Alias {
            aliasname: "*RESULT*".into(),
            colnames: Default::default(),
        },
    );
    from_node(vec![item, JoinNode::Rel(slot)])
}

const FROM_MARKER: &str = "*FROM*";

/// The entry is [`one_item_from`]'s (a FromExpr, not an RTE_RESULT).
fn from_marker(rte: &RangeTblEntry) -> bool {
    rte.alias
        .as_ref()
        .is_some_and(|a| a.aliasname == FROM_MARKER)
}

/// A volatile variable-free conjunct: not a pseudoconstant, it stays at
/// its syntactic level (initsplan.c distribute_qual_to_rels).
pub(super) fn volatile_const(cat: &CatalogSnapshot, e: &Expr) -> bool {
    level_varnos(e, 0).is_empty()
        && !matches!(e, Expr::SubLink(_))
        && super::cost::func_volatility(cat, e, b'v')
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

/// prepjointree.c `pull_up_constant_function`: a function call in FROM
/// that folded to a scalar constant becomes a FROM-less subquery of it,
/// which [`pull_up_subqueries`] pulls up like any (a RESULT entry where
/// it has to stay).
fn const_functions_to_results(cat: &CatalogSnapshot, q: &mut Query) {
    if !q.grouping_sets.is_empty() {
        return;
    }
    let mut rels = super::Relids::default();
    for n in &q.jointree.fromlist {
        rels_of(n, &mut rels);
    }
    for rti in rels {
        let rte = &q.rtable[rti - 1];
        let k = match &rte.kind {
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
        let Some(k) = k else { continue };
        let mut sub = crate::analyze::empty_query(CmdType::Select);
        sub.target_list.push(TargetEntry {
            expr: Expr::Const(k),
            resno: 1,
            resname: rte.eref.colnames.first().cloned(),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        });
        q.rtable[rti - 1].kind = RteKind::Subquery(Box::new(sub));
    }
}

/// A RESULT entry at `n`: a simple FROM-less subquery with no WHERE that
/// stayed one (stock's RTE_RESULT; its columns are PlaceHolderVars
/// evaluated there), not read whole (`get_result_relid`).
fn result_rel(cat: &CatalogSnapshot, q: &Query, n: &JoinNode) -> Option<usize> {
    let JoinNode::Rel(r) = n else { return None };
    let rte = q.rte(*r);
    let RteKind::Subquery(sub) = &rte.kind else {
        return None;
    };
    (sub.jointree.fromlist.is_empty()
        && sub.jointree.quals.is_none()
        && !rte.security_barrier
        && is_simple(cat, sub)
        && reads_of(q, *r).is_some())
    .then_some(*r)
}

fn node_ref<'a>(q: &'a Query, p: &Path) -> &'a JoinNode {
    let mut n = &q.jointree.fromlist[p.top];
    for &r in &p.steps {
        let JoinNode::Join(j) = n else {
            unreachable!("join tree path")
        };
        n = if r { &j.rarg } else { &j.larg };
    }
    n
}

/// `find_dependent_phvs_in_jointree`: something at or under `n` (a qual,
/// a LATERAL item) reads RESULT entry `r`'s columns.
fn node_reads(q: &Query, n: &JoinNode, r: usize) -> bool {
    let mut found = false;
    let mut f = |e: &Expr, d: u32| {
        if let Expr::Var(v) = e
            && v.varno == r
            && v.varlevelsup == d
        {
            found = true;
        }
        !found
    };
    fn quals<'a>(n: &'a JoinNode, out: &mut Vec<&'a Expr>) {
        if let JoinNode::Join(j) = n {
            quals(&j.larg, out);
            quals(&j.rarg, out);
            out.extend(&j.quals);
        }
    }
    let mut es = Vec::new();
    quals(n, &mut es);
    let mut rels = BTreeSet::new();
    rels_of(n, &mut rels);
    for &t in &rels {
        let rte = q.rte(t);
        es.extend(rte.tablesample.iter().flat_map(|t| t.exprs()));
        match &rte.kind {
            RteKind::Subquery(sub) => walk_query(sub, 1, &mut f),
            RteKind::Function { functions, .. } => es.extend(functions.iter().map(|f| &f.funcexpr)),
            RteKind::Values { lists, .. } => es.extend(lists.iter().flatten()),
            RteKind::TableFunc(tf) => es.extend(tf.exprs()),
            _ => {}
        }
    }
    for e in es {
        walk_expr(e, 0, &mut f);
    }
    found
}

/// Where quals of the node at `p` can go if it goes away (the
/// `parent_quals` of `remove_useless_results_recurse`): the top WHERE
/// (`None`) or the quals of a join.
fn qual_home(q: &Query, p: &Path) -> Option<Option<Path>> {
    let mut pp = p.clone();
    let Some(side) = pp.steps.pop() else {
        return Some(None);
    };
    let JoinNode::Join(j) = node_ref(q, &pp) else {
        unreachable!()
    };
    match (j.jointype, side) {
        (JoinType::Inner, _) | (JoinType::Left, true) | (JoinType::Right, false) => Some(Some(pp)),
        (JoinType::Left, false) | (JoinType::Right, true) => qual_home(q, &pp),
        _ => None,
    }
}

/// Join placeholder `i`, Var `(rti, attno)`, evaluated at RESULT entry
/// `r`, becomes a column of it; false if `r` isn't one.
pub(super) fn result_column(q: &mut Query, r: usize, rti: usize, attno: i16, i: usize) -> bool {
    let RteKind::Subquery(sub) = &q.rte(r).kind else {
        return false;
    };
    if !sub.jointree.fromlist.is_empty() || sub.set_operations.is_some() {
        return false;
    }
    let sub = (**sub).clone();
    let mut e = q.placeholders.remove(i).expr;
    crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
        if v.varno != r || v.varlevelsup != d {
            return None;
        }
        Some(level_copy(&result_output(&sub, v.varattno)?, d))
    });
    let resno = sub.target_list.len() as i16 + 1;
    let v = crate::analyze::var(r, resno, e.typ(), e.typmod(), e.collation());
    adjust_levels(&mut e, 1, 0);
    let RteKind::Subquery(sub) = &mut q.rtable[r - 1].kind else {
        unreachable!()
    };
    sub.target_list.push(TargetEntry {
        expr: e,
        resno,
        resname: None,
        ressortgroupref: 0,
        resorigtbl: 0,
        resorigcol: 0,
        resjunk: false,
    });
    map_query_vars(q, 0, &mut |w, d| {
        (w.varno == rti && w.varattno == attno && w.varlevelsup == d).then(|| {
            let mut x = level_copy(&v, d);
            if let Expr::Var(x) = &mut x {
                x.varnullingrels = w.varnullingrels.clone();
            }
            x
        })
    });
    compact_result(q, r);
    true
}

/// A RESULT entry of `q` at or under `n` that `remove_useless_result_rtes`
/// keeps: the preserved side of an outer join, not nulled in `n`.
fn kept_result(cat: &CatalogSnapshot, q: &Query, n: &JoinNode) -> Option<usize> {
    let JoinNode::Join(j) = n else { return None };
    let keeps = |arg: &JoinNode, side: bool| match (j.jointype, side) {
        (JoinType::Left | JoinType::Semi | JoinType::Anti, false) | (JoinType::Right, true) => {
            result_rel(cat, q, arg)
        }
        _ => None,
    };
    keeps(&j.larg, false)
        .or_else(|| keeps(&j.rarg, true))
        .or_else(|| match j.jointype {
            JoinType::Inner => {
                kept_result(cat, q, &j.larg).or_else(|| kept_result(cat, q, &j.rarg))
            }
            JoinType::Left | JoinType::Semi | JoinType::Anti => kept_result(cat, q, &j.larg),
            JoinType::Right => kept_result(cat, q, &j.rarg),
            _ => None,
        })
}

/// [`remove_result_refs`] can move RESULT entry `r`'s columns to `at`.
// ponytail: no lateral PlaceHolderVars (`ph_lateral`) at a scan or join
fn rehomable(cat: &CatalogSnapshot, q: &Query, r: usize, at: &JoinNode, nulled: bool) -> bool {
    if result_rel(cat, q, at).is_some() || !nulled {
        return true;
    }
    let mut rels = BTreeSet::new();
    rels_of(at, &mut rels);
    let (Some(read), RteKind::Subquery(sub)) = (reads_of(q, r), &q.rte(r).kind) else {
        return false;
    };
    // a join's is read by no other placeholder or LATERAL item
    // (find_dependent_phvs_in_jointree)
    let join = !matches!(at, JoinNode::Rel(t) if plain_table(q.rte(*t)));
    read.iter().all(|&a| {
        result_output(sub, a).is_some_and(|e| level_varnos(&e, 0).is_subset(&rels))
            && !(join && super::wholerow::reads_below(q, usize::MAX, r, a))
    })
}

/// The node at `p` is on the nullable side of an outer join above it.
fn nulled(q: &Query, p: &Path) -> bool {
    let mut n = &q.jointree.fromlist[p.top];
    for &side in &p.steps {
        let JoinNode::Join(j) = n else {
            unreachable!("join tree path")
        };
        if matches!(
            (j.jointype, side),
            (JoinType::Left, true) | (JoinType::Right, false) | (JoinType::Full, _)
        ) {
            return true;
        }
        n = if side { &j.rarg } else { &j.larg };
    }
    false
}

/// The first RESULT entry (in `remove_useless_results_recurse`'s order)
/// that can go: the join at a path and the side it is on.
/// (`keep_from`: [`one_item_from`]'s entries scoping a volatile qual stay)
fn removable(
    cat: &CatalogSnapshot,
    q: &Query,
    n: &JoinNode,
    p: Path,
    keep_from: bool,
) -> Option<(Path, bool)> {
    let JoinNode::Join(j) = n else { return None };
    for (side, arg) in [(false, &j.larg), (true, &j.rarg)] {
        let mut c = p.clone();
        c.steps.push(side);
        if let Some(f) = removable(cat, q, arg, c, keep_from) {
            return Some(f);
        }
    }
    let quals_ok = || j.quals.is_none() || qual_home(q, &p).is_some();
    // each row of the other side joins exactly one row, null-extended or
    // not; only its PlaceHolderVars could tell (`find_dependent_phvs`)
    let unread = |r: usize| j.quals.is_none() || reads_of(q, r).is_some_and(|s| s.is_empty());
    // (a RESULT on an outer join's nullable side: its columns were
    // PlaceHolderVars, evaluated where the other side is)
    let nl = nulled(q, &p);
    let (nl_l, nl_r) = (
        nl || j.jointype == JoinType::Right,
        nl || j.jointype == JoinType::Left,
    );
    // (one holding a volatile variable-free qual, whose scope it is)
    let kept = |r: usize| {
        keep_from
            && from_marker(q.rte(r))
            && (j.quals.iter()).any(|w| {
                let mut cs = Vec::new();
                super::conjuncts(w.clone(), &mut cs);
                cs.iter().any(|e| volatile_const(cat, e))
            })
    };
    let l =
        (result_rel(cat, q, &j.larg)).filter(|&l| !kept(l) && rehomable(cat, q, l, &j.rarg, nl_l));
    let r =
        (result_rel(cat, q, &j.rarg)).filter(|&r| !kept(r) && rehomable(cat, q, r, &j.larg, nl_r));
    let side = match j.jointype {
        JoinType::Inner if !quals_ok() => None,
        JoinType::Inner => match (l, r) {
            (Some(l), _) if !node_reads(q, &j.rarg, l) => Some(false),
            (_, Some(_)) => Some(true),
            _ => None,
        },
        JoinType::Left => r.filter(|&r| unread(r)).map(|_| true),
        JoinType::Right => l.filter(|&l| unread(l)).map(|_| false),
        JoinType::Semi if quals_ok() => r.map(|_| true),
        _ => None,
    };
    side.map(|s| (p, s))
}

/// The paths of the relations in the join tree.
fn rel_paths(n: &JoinNode, p: Path, out: &mut Vec<(Path, usize)>) {
    match n {
        JoinNode::Rel(r) => out.push((p, *r)),
        JoinNode::Join(j) => {
            for (side, arg) in [(false, &j.larg), (true, &j.rarg)] {
                let mut c = p.clone();
                c.steps.push(side);
                rel_paths(arg, c, out);
            }
        }
    }
}

/// A kept FROM-less subquery's WHERE (stock's FromExpr over a RESULT)
/// goes up where the parent takes quals, leaving a RESULT entry
/// (`remove_useless_results_recurse`'s single-child FromExpr).
fn hoist_result_quals(cat: &CatalogSnapshot, q: &mut Query) {
    let mut rels = Vec::new();
    for (i, n) in q.jointree.fromlist.iter().enumerate() {
        let p = Path {
            top: i,
            steps: Vec::new(),
        };
        rel_paths(n, p, &mut rels);
    }
    for (p, r) in rels {
        let rte = q.rte(r);
        let RteKind::Subquery(sub) = &rte.kind else {
            continue;
        };
        let Some(w) = &sub.jointree.quals else {
            continue;
        };
        if !sub.jointree.fromlist.is_empty()
            || rte.security_barrier
            || !is_simple(cat, sub)
            || !level_varnos(w, 0).is_empty()
        {
            continue;
        }
        let Some(home) = qual_home(q, &p) else {
            continue;
        };
        // ponytail: a LATERAL WHERE only onto a join over what it reads
        let lat = level_varnos(w, 1);
        if let Some(h) = &home
            && !lat.is_empty()
        {
            let mut under = BTreeSet::new();
            rels_of(node_ref(q, h), &mut under);
            if !lat.is_subset(&under) {
                continue;
            }
        }
        let RteKind::Subquery(sub) = &mut q.rtable[r - 1].kind else {
            unreachable!()
        };
        let mut w = sub.jointree.quals.take().unwrap();
        adjust_levels(&mut w, -1, 1);
        let mut wq = Vec::new();
        super::conjuncts(w, &mut wq);
        match home {
            None => add_top_quals(q, wq, &mut 0),
            Some(h) => {
                let JoinNode::Join(g) = node_at(q, &h) else {
                    unreachable!()
                };
                prepend(&mut g.quals, wq);
            }
        }
    }
}

/// prepjointree.c `remove_useless_result_rtes`: RESULT entries go from
/// the join tree where joining their one row changes nothing; their
/// PlaceHolderVars are evaluated at what stays (`remove_result_refs`).
pub(super) fn remove_useless_result_rtes(cat: &CatalogSnapshot, q: &mut Query) {
    if !matches!(q.command_type, CmdType::Select | CmdType::Merge) || !q.row_marks.is_empty() {
        return;
    }
    // (under grouping sets, whose RESULT columns are all PlaceHolderVars,
    // `REPLACE_WRAP_ALL`, a lone RESULT stays)
    let gs = !q.grouping_sets.is_empty();
    // stock runs it only with outer joins or RTE_RESULTs (subquery_planner's
    // hasOuterJoins / hasResultRTEs): else a FromExpr of one item keeps its
    // quals' scope (ponytail: a FROM-less subquery that vanished at
    // pull-up isn't counted)
    let keep_from = !q.rtable.iter().any(|r| match &r.kind {
        RteKind::Join { jointype, .. } => matches!(
            jointype,
            JoinType::Left | JoinType::Right | JoinType::Full | JoinType::Anti
        ),
        _ => r.eref.aliasname == "*RESULT*" && !from_marker(r),
    });
    hoist_result_quals(cat, q);
    'outer: loop {
        let many = q.jointree.fromlist.len() > 1;
        for i in 0..q.jointree.fromlist.len() {
            let p = Path {
                top: i,
                steps: Vec::new(),
            };
            if let Some((p, side)) = removable(cat, q, &q.jointree.fromlist[i], p, keep_from) {
                remove_from_join(q, &p, side);
                continue 'outer;
            }
            if let Some(r) = result_rel(cat, q, &q.jointree.fromlist[i]).filter(|_| many)
                && !(q.jointree.fromlist.iter().enumerate())
                    .any(|(k, n)| k != i && node_reads(q, n, r))
            {
                let mut rest = q.jointree.fromlist.clone();
                rest.remove(i);
                let rest = from_node(rest);
                if rehomable(cat, q, r, &rest, false) {
                    q.jointree.fromlist.remove(i);
                    remove_result_refs(q, r, &rest, false);
                    continue 'outer;
                }
            }
        }
        break;
    }
    // a lone RESULT: the query is FROM-less
    if !gs
        && let [n] = q.jointree.fromlist.as_slice()
        && let Some(r) = result_rel(cat, q, n)
        && let RteKind::Subquery(sub) = &q.rte(r).kind
    {
        let sub = (**sub).clone();
        map_query_vars(q, 0, &mut |v, d| {
            if v.varno != r || v.varlevelsup != d {
                return None;
            }
            Some(level_copy(&result_output(&sub, v.varattno)?, d))
        });
        q.jointree.fromlist.clear();
        if let RteKind::Subquery(dead) = &mut q.rtable[r - 1].kind {
            dead.target_list.clear();
        }
    }
}

/// The join at `p` becomes its side other than the RESULT entry on
/// `side`; an inner or semi join's quals go to the parent.
fn remove_from_join(q: &mut Query, p: &Path, side: bool) {
    let home = qual_home(q, p);
    let JoinNode::Join(j) = std::mem::replace(node_at(q, p), JoinNode::Rel(0)) else {
        unreachable!()
    };
    let j = *j;
    let (keep, gone) = if side {
        (j.larg, j.rarg)
    } else {
        (j.rarg, j.larg)
    };
    let JoinNode::Rel(r) = gone else {
        unreachable!()
    };
    let mut wq = Vec::new();
    if let Some(w) = j
        .quals
        .filter(|_| matches!(j.jointype, JoinType::Inner | JoinType::Semi))
    {
        super::conjuncts(w, &mut wq);
    }
    *node_at(q, p) = keep.clone();
    // its columns in the join's own quals aren't nulled yet
    if let RteKind::Subquery(sub) = &q.rte(r).kind {
        let sub = (**sub).clone();
        for e in &mut wq {
            crate::nodes::read::map_vars(e, 0, &mut |v, d| {
                if v.varno != r || v.varlevelsup != d {
                    return None;
                }
                Some(level_copy(&result_output(&sub, v.varattno)?, d))
            });
        }
    }
    match home {
        _ if wq.is_empty() => {}
        Some(None) => add_top_quals(q, wq, &mut 0),
        Some(Some(h)) => {
            let JoinNode::Join(g) = node_at(q, &h) else {
                unreachable!()
            };
            prepend(&mut g.quals, wq);
        }
        None => unreachable!("removable checked the quals' home"),
    }
    let nl = nulled(q, p)
        || matches!(
            (j.jointype, side),
            (JoinType::Left, true) | (JoinType::Right, false)
        );
    remove_result_refs(q, r, &keep, nl);
    // the outer join is gone
    if matches!(j.jointype, JoinType::Left | JoinType::Right) {
        let none = BTreeSet::new();
        crate::nodes::nullingrels::remove_nulling(q, &BTreeSet::from([j.rtindex]), &none);
    }
}

/// `remove_result_refs`: RESULT entry `r`'s columns (PlaceHolderVars) are
/// evaluated at `at` instead: another RESULT's columns, else
/// PlaceHolderVars of `at`'s relations
/// ([`super::wholerow::place_join_placeholders`] places them).
fn remove_result_refs(q: &mut Query, r: usize, at: &JoinNode, nulled: bool) {
    let RteKind::Subquery(sub) = &mut q.rtable[r - 1].kind else {
        return;
    };
    let sub = std::mem::replace(&mut **sub, crate::analyze::empty_query(CmdType::Select));
    let mut rels = BTreeSet::new();
    rels_of(at, &mut rels);
    for p in &mut q.placeholders {
        if p.eval_at.remove(&r) {
            p.eval_at.extend(&rels);
        }
    }
    // one now evaluated at one RESULT entry is a column of it (so that
    // entry has dependent PlaceHolderVars)
    let mut i = 0;
    while i < q.placeholders.len() {
        let p = &q.placeholders[i];
        let (rti, attno) = (p.rti, p.attno);
        if let [o] = p.eval_at.iter().copied().collect::<Vec<_>>()[..]
            && result_column(q, o, rti, attno, i)
        {
            continue;
        }
        i += 1;
    }
    let read = reads_of(q, r).unwrap_or_default();
    let mut new = Vec::new();
    let n0 = q.placeholders.len();
    for t in sub.target_list.iter().filter(|t| read.contains(&t.resno)) {
        let e = &t.expr;
        let v = match at {
            JoinNode::Rel(o)
                if matches!(&q.rte(*o).kind,
                    RteKind::Subquery(s) if s.jointree.fromlist.is_empty()) =>
            {
                let RteKind::Subquery(s) = &mut q.rtable[o - 1].kind else {
                    unreachable!()
                };
                let resno = s.target_list.len() as i16 + 1;
                s.target_list.push(TargetEntry { resno, ..t.clone() });
                crate::analyze::var(*o, resno, e.typ(), e.typmod(), e.collation())
            }
            // not nulled, moving to a join: the expression itself
            // (ponytail: stock keeps the PlaceHolderVar, shown in
            // parentheses above where it's computed; a join's gives join
            // 8421 an extra Result)
            _ if !nulled && !matches!(at, JoinNode::Rel(o) if plain_table(q.rte(*o))) => {
                result_output(&sub, t.resno).unwrap()
            }
            // the table's scan's
            JoinNode::Rel(o) if plain_table(q.rte(*o)) => {
                let attno = PHV_ATTNO
                    + (q.placeholders.iter())
                        .filter(|p| p.rti == *o && p.eval_at.is_empty())
                        .count() as i16;
                q.placeholders.push(PlaceHolder {
                    rti: *o,
                    attno,
                    expr: result_output(&sub, t.resno).unwrap(),
                    eval_at: BTreeSet::new(),
                });
                crate::analyze::var(*o, attno, e.typ(), e.typmod(), e.collation())
            }
            _ => {
                let attno = PHV_ATTNO + q.placeholders.iter().filter(|p| p.rti == r).count() as i16;
                q.placeholders.push(PlaceHolder {
                    rti: r,
                    attno,
                    expr: result_output(&sub, t.resno).unwrap(),
                    eval_at: rels.clone(),
                });
                crate::analyze::var(r, attno, e.typ(), e.typmod(), e.collation())
            }
        };
        new.push((t.resno, v));
    }
    // (in the table's scan's other PlaceHolderVars: the expressions)
    if let JoinNode::Rel(o) = at
        && plain_table(q.rte(*o))
    {
        for p in q.placeholders[..n0].iter_mut() {
            // (also the join placeholders now evaluated at that scan)
            if p.rti == *o && p.eval_at.is_empty() || p.eval_at.len() == 1 && p.eval_at.contains(o)
            {
                crate::nodes::read::map_vars(&mut p.expr, 0, &mut |v, d| {
                    if v.varno != r || v.varlevelsup != d {
                        return None;
                    }
                    Some(level_copy(&result_output(&sub, v.varattno)?, d))
                });
            }
        }
    }
    map_query_vars(q, 0, &mut |v, d| {
        if v.varno != r || v.varlevelsup != d {
            return None;
        }
        let (_, n) = new.iter().find(|n| n.0 == v.varattno)?;
        let mut n = level_copy(n, d);
        if let Expr::Var(x) = &mut n {
            x.varnullingrels.extend(v.varnullingrels.iter());
        }
        Some(n)
    });
}

/// prepjointree.c `flatten_simple_union_all`: a query that is only UNION
/// ALLs of leaves with its column types scans an appendrel instead. The
/// leftmost leaf's entry becomes the parent (the target list's Vars read
/// it), a subquery of the set operation, whose leftmost leaf is a copy of
/// that entry at the end of the range table; the leaves are expanded with
/// the other UNION ALL subqueries in FROM. Returns the parent's index:
/// its subquery members keep their entries (`childRToffset` 0).
pub(super) fn flatten_simple_union_all(cat: &CatalogSnapshot, q: &mut Query) -> Option<usize> {
    let op = q.set_operations.as_deref()?;
    if q.command_type != CmdType::Select || !super::simple_union_all(op, op) {
        return None;
    }
    let mut op = Box::new(op.clone());
    let mut node = &mut op.larg;
    while let SetOpChild::Op(o) = node {
        node = &mut o.larg;
    }
    let SetOpChild::Leaf(l) = node else {
        unreachable!("set operation tree without a leaf")
    };
    let lrti = *l;
    let copy = q.rte(lrti).clone();
    *l = q.rtable.len() + 1;
    let mut sq = q.clone();
    sq.rtable.push(copy.clone());
    // (the leaves are a level deeper now)
    for r in &mut sq.rtable {
        if let RteKind::Subquery(lq) = &mut r.kind {
            adjust_query_levels(lq, 1, 1);
        }
    }
    sq.set_operations = Some(op);
    sq.target_list.retain(|t| !t.resjunk);
    sq.sort_clause.clear();
    sq.limit_offset = None;
    sq.limit_count = None;
    sq.limit_with_ties = false;
    sq.cte_list.clear();
    union_all_leaves(cat, &sq)?;
    q.rtable.push(copy);
    q.rtable[lrti - 1].kind = RteKind::Subquery(Box::new(sq));
    q.set_operations = None;
    q.jointree.fromlist = vec![JoinNode::Rel(lrti)];
    Some(lrti)
}

/// A leaf of a UNION ALL appendrel: the table its pulled-up query reads
/// and the set operation's columns as expressions over it (varno 1).
pub(super) struct UnionLeaf {
    pub rte: RangeTblEntry,
    pub exprs: Vec<Expr>,
    /// A subquery member (not pulled up): the leaf's range table index
    /// in the UNION ALL query (its entry keeps that place in stock).
    pub member: Option<usize>,
}

/// prepjointree.c `is_simple_union_all` + `pull_up_simple_union_all` /
/// `pull_up_union_leaf_queries`: a FROM subquery that is only UNION ALLs
/// of leaves with the set operation's column types, each leaf pulled up
/// (`is_simple_subquery` + `is_safe_append_member`: one relation, no
/// WHERE), nested UNION ALL subqueries flattened into one list; a leaf
/// that doesn't pull up is a subquery member. The leaves are range table
/// entries of `sq`'s level.
/// ponytail: a leaf reading an outer level stays a subquery member.
pub(super) fn union_all_leaves(cat: &CatalogSnapshot, sq: &Query) -> Option<Vec<UnionLeaf>> {
    let op = sq.set_operations.as_deref()?;
    if sq.command_type != CmdType::Select
        || !sq.sort_clause.is_empty()
        || sq.limit_offset.is_some()
        || sq.limit_count.is_some()
        || !sq.row_marks.is_empty()
        || !sq.locked.is_empty()
        || !sq.cte_list.is_empty()
    {
        return None;
    }
    let leaves = setop_leaves(cat, sq, op)?;
    // the query's columns are the set operation's, in order
    let n = sq.target_list.iter().filter(|t| !t.resjunk).count();
    (n == op.col_types.len()).then_some(leaves)
}

/// `is_simple_union_all_recurse` + `pull_up_union_leaf_queries`.
fn setop_leaves(
    cat: &CatalogSnapshot,
    sq: &Query,
    op: &SetOperationStmt,
) -> Option<Vec<UnionLeaf>> {
    if op.op != SetOpKind::Union || !op.all {
        return None;
    }
    let mut out = Vec::new();
    for (c, tlist) in [(&op.larg, &op.larg_tlist), (&op.rarg, &op.rarg_tlist)] {
        let kids = match c {
            SetOpChild::Leaf(r) => {
                let RteKind::Subquery(lq) = &sq.rte(*r).kind else {
                    return None;
                };
                let mut kids = leaf_query(cat, sq.rte(*r), lq);
                for k in &mut kids {
                    k.member = k.member.map(|_| *r);
                }
                kids
            }
            SetOpChild::Op(o) => setop_leaves(cat, sq, o)?,
        };
        for k in kids {
            // tlist_same_datatypes
            if k.exprs.len() != op.col_types.len()
                || (k.exprs.iter().zip(&op.col_types)).any(|(e, &t)| e.typ() != t)
            {
                return None;
            }
            let exprs = (tlist.iter().cloned())
                .map(|mut e| {
                    crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
                        (v.varno == SETOP_VARNO && v.varlevelsup == d)
                            .then(|| k.exprs[v.varattno as usize - 1].clone())
                    });
                    e
                })
                .collect();
            out.push(UnionLeaf {
                rte: k.rte,
                exprs,
                member: k.member,
            });
        }
    }
    Some(out)
}

/// A UNION ALL leaf (`rte`, reading `lq`) pulled up into appendrel
/// members, else a subquery member (`pull_up_union_leaf_queries`: the
/// leaf entry stays when `pull_up_subqueries_recurse` can't pull it up).
fn leaf_query(cat: &CatalogSnapshot, rte: &RangeTblEntry, lq: &Query) -> Vec<UnionLeaf> {
    // a FROM-less leaf pulls up into a RESULT member
    // (replace_empty_jointree; is_safe_append_member's empty case): its
    // columns are its expressions, LATERAL references and sublinks
    // included
    if lq.jointree.fromlist.is_empty()
        && lq.jointree.quals.is_none()
        && is_simple(cat, lq)
        && lq.target_list.iter().all(|t| {
            let mut found = false;
            walk_expr(&t.expr, 0, &mut |e, d| {
                found |= match e {
                    Expr::Var(v) => v.varlevelsup == d,
                    Expr::SubPlan(_) => true,
                    _ => false,
                };
                !found
            });
            !found
        })
    {
        let exprs = (lq.target_list.iter().filter(|t| !t.resjunk))
            .map(|t| t.expr.clone())
            .collect();
        return vec![UnionLeaf {
            rte: rte.clone(),
            exprs,
            member: None,
        }];
    }
    pulled_leaf(cat, lq).unwrap_or_else(|| {
        let exprs = (lq.target_list.iter().filter(|t| !t.resjunk))
            .zip(1..)
            .map(|(t, i)| {
                crate::analyze::var(1, i, t.expr.typ(), t.expr.typmod(), t.expr.collation())
            })
            .collect();
        vec![UnionLeaf {
            rte: rte.clone(),
            exprs,
            member: Some(0),
        }]
    })
}

/// The leaves of a query one level down as entries of this level: its
/// subquery members' outer references come one level closer.
fn lift(mut kids: Vec<UnionLeaf>) -> Vec<UnionLeaf> {
    for k in &mut kids {
        if let RteKind::Subquery(q) = &mut k.rte.kind {
            adjust_query_levels(q, -1, 1);
        }
        // (a RESULT member's LATERAL references)
        k.exprs.iter_mut().for_each(|e| adjust_levels(e, -1, 1));
    }
    kids
}

fn pulled_leaf(cat: &CatalogSnapshot, lq: &Query) -> Option<Vec<UnionLeaf>> {
    if lq.set_operations.is_some() {
        return union_all_leaves(cat, lq).map(lift);
    }
    if !is_simple(cat, lq) || !lq.row_marks.is_empty() || lq.jointree.quals.is_some() {
        return None;
    }
    let [JoinNode::Rel(r)] = lq.jointree.fromlist.as_slice() else {
        return None;
    };
    let tl: Vec<&Expr> = (lq.target_list.iter())
        .filter(|t| !t.resjunk)
        .map(|t| &t.expr)
        .collect();
    // (LATERAL references stay, outer levels' Vars)
    let mut outer = false;
    for e in &tl {
        walk_expr(e, 0, &mut |e, d| {
            outer |= match e {
                Expr::Var(v) => {
                    v.varlevelsup < d || v.varlevelsup == d && (v.varno != *r || v.varattno == 0)
                }
                Expr::SubLink(_) | Expr::SubPlan(_) => true,
                _ => false,
            };
            !outer
        });
    }
    let rte = lq.rte(*r);
    if outer || rte.security_barrier || !rte.security_quals.is_empty() || rte.tablesample.is_some()
    {
        return None;
    }
    match &rte.kind {
        RteKind::Relation {
            relkind: b'r' | b'm' | b'f',
            ..
        }
        | RteKind::Relation {
            relkind: b'p',
            inh: true,
            ..
        } => {
            let exprs = (tl.into_iter().cloned())
                .map(|mut e| {
                    super::inherit::set_own_varno(&mut e, 1);
                    e
                })
                .collect();
            Some(vec![UnionLeaf {
                rte: rte.clone(),
                exprs,
                member: None,
            }])
        }
        RteKind::Subquery(inner) if inner.set_operations.is_some() => {
            let kids = union_all_leaves(cat, inner)?;
            // (a subquery member of the inner UNION ALL, or LATERAL
            // references in one: the leaf stays one)
            if kids
                .iter()
                .any(|k| matches!(k.rte.kind, RteKind::Subquery(_)) || reads_outer(&k.exprs))
            {
                return None;
            }
            let compose = |k: UnionLeaf| {
                let exprs = (tl.iter().copied().cloned())
                    .map(|mut e| {
                        crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
                            (v.varlevelsup == d).then(|| k.exprs[v.varattno as usize - 1].clone())
                        });
                        e
                    })
                    .collect();
                UnionLeaf {
                    rte: k.rte,
                    exprs,
                    member: None,
                }
            };
            Some(kids.into_iter().map(compose).collect())
        }
        // pull_up_simple_subquery of the leaf over one subquery: that
        // subquery's own pull-up first (its table; a WHERE then keeps the
        // leaf a subquery member), else it stays, a subquery member
        // (`SELECT * FROM (... OFFSET 0) x`)
        // ponytail: a FROM-less subquery keeps the leaf a member (stock:
        // its RESULT entry is the member)
        RteKind::Subquery(inner) => {
            if is_simple(cat, inner) && inner.jointree.fromlist.is_empty() {
                return None;
            }
            let compose = |k: UnionLeaf| {
                let exprs = (tl.iter().copied().cloned())
                    .map(|mut e| {
                        crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
                            (v.varlevelsup == d).then(|| k.exprs[v.varattno as usize - 1].clone())
                        });
                        e
                    })
                    .collect();
                UnionLeaf {
                    rte: k.rte,
                    exprs,
                    member: None,
                }
            };
            if is_simple(cat, inner) {
                let kids = pulled_leaf(cat, inner)?;
                if !kids.iter().all(|k| {
                    matches!(k.rte.kind, RteKind::Relation { .. }) && !reads_outer(&k.exprs)
                }) {
                    return None;
                }
                return Some(kids.into_iter().map(compose).collect());
            }
            let exprs = (tl.into_iter().cloned())
                .map(|mut e| {
                    super::inherit::set_own_varno(&mut e, 1);
                    e
                })
                .collect();
            // (its entry comes up a level, its expressions are the
            // leaf's already)
            let mut rte = rte.clone();
            if let RteKind::Subquery(q) = &mut rte.kind {
                adjust_query_levels(q, -1, 1);
            }
            Some(vec![UnionLeaf {
                rte,
                exprs,
                member: None,
            }])
        }
        _ => None,
    }
}

/// `exprs` read an outer level (a pulled-up leaf's LATERAL references).
fn reads_outer(exprs: &[Expr]) -> bool {
    exprs.iter().any(|e| {
        let mut found = false;
        walk_expr(e, 0, &mut |e, d| {
            found |= matches!(e, Expr::Var(v) if v.varlevelsup > d);
            !found
        });
        found
    })
}

/// `is_standard_join_alias_expression`: nulling `e` (at depth `d`) nulls
/// the Vars in it.
fn standard_alias(e: &Expr, d: u32) -> bool {
    match e {
        Expr::Var(v) => v.varlevelsup == d,
        Expr::Func(f) if f.funcformat == parser::ast::CoercionForm::ImplicitCast => {
            f.args.first().is_some_and(|a| standard_alias(a, d))
        }
        Expr::Relabel(r) => standard_alias(&r.arg, d),
        Expr::CoerceViaIO(c) => standard_alias(&c.arg, d),
        Expr::ArrayCoerce(a) => standard_alias(&a.arg, d),
        Expr::Coalesce(c) => c.args.iter().all(|a| standard_alias(a, d)),
        _ => false,
    }
}

/// After pull-up: a join column (coerced or FULL JOIN merged USING
/// column) read above the outer join nulling its join, that pull-up made
/// more than Vars under strict coercions, is a PlaceHolderVar of the join.
// matches src/backend/optimizer/util/var.c add_nullingrels_if_needed
pub(super) fn alias_placeholders(q: &mut Query) {
    // (join, its path, its lowest nulling outer join's path)
    fn nulled(n: &JoinNode, path: Path, nulling: Option<Path>, out: &mut Vec<(usize, Path, Path)>) {
        let JoinNode::Join(j) = n else { return };
        if let Some(nl) = &nulling {
            out.push((j.rtindex, path.clone(), nl.clone()));
        }
        for (side, arg) in [(false, &j.larg), (true, &j.rarg)] {
            let mut p = path.clone();
            p.steps.push(side);
            let here = match j.jointype {
                JoinType::Left => side,
                JoinType::Right => !side,
                JoinType::Full => true,
                _ => false,
            };
            nulled(
                arg,
                p,
                if here {
                    Some(path.clone())
                } else {
                    nulling.clone()
                },
                out,
            );
        }
    }
    let mut joins = Vec::new();
    for (i, n) in q.jointree.fromlist.iter().enumerate() {
        let p = Path {
            top: i,
            steps: Vec::new(),
        };
        nulled(n, p, None, &mut joins);
    }
    let mut ids = BTreeSet::new();
    for (jrti, jpath, nulling) in joins {
        let mut scope = BTreeSet::new();
        rels_of(node_at(q, &jpath), &mut scope);
        let mut side = nulling.clone();
        side.steps.push(jpath.steps[nulling.steps.len()]);
        let mut same = BTreeSet::new();
        rels_of(node_at(q, &side), &mut same);
        let have = q.placeholders.iter().filter(|p| p.rti == jrti).count() as i16;
        let mut made: Vec<PlaceHolder> = Vec::new();
        let inside = std::mem::replace(node_at(q, &nulling), JoinNode::Rel(usize::MAX));
        let origins = alias_origins(q);
        without_inner_phvs(q, &same, |q| {
            crate::nodes::read::map_query_exprs(q, 0, &mut |e, d| {
                if alias_of(&origins, e, d) != Some(jrti) || standard_alias(e, d) {
                    return true;
                }
                let mut x = e.clone();
                adjust_levels(&mut x, -(d as i32), d);
                let attno = match made.iter().find(|p| p.expr == x) {
                    Some(p) => p.attno,
                    None => {
                        let attno = PHV_ATTNO + have + made.len() as i16;
                        made.push(PlaceHolder {
                            rti: jrti,
                            attno,
                            expr: x.clone(),
                            eval_at: scope.clone(),
                        });
                        attno
                    }
                };
                let v = crate::analyze::var(jrti, attno, x.typ(), x.typmod(), x.collation());
                *e = level_copy(&v, d);
                false
            })
        });
        *node_at(q, &nulling) = inside;
        for p in &made {
            ids.insert((p.rti, p.attno));
            ids.extend(super::wholerow::var_ids(&[&p.expr]));
        }
        q.placeholders.extend(made);
    }
    super::wholerow::remark(q, &ids);
}
