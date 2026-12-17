//! Sublinks in WHERE as joins (prepjointree.c `pull_up_sublinks`,
//! subselect.c `convert_ANY_sublink_to_join` /
//! `convert_EXISTS_sublink_to_join` / `simplify_EXISTS_query`, and
//! prepjointree.c `pull_up_simple_subquery` for the IN subqueries they
//! make): a top-level WHERE conjunct `EXISTS (...)` or `x IN (...)`
//! (`= ANY`) becomes a semi join of the FROM list and the subquery, `NOT
//! EXISTS (...)` an anti join. The joins stack on top of the FROM list in
//! the order the conjuncts come; the join search reorders them.
//!
//! `NOT IN` becomes an anti join when neither side can be NULL; `x IN
//! (VALUES ...)` of constants becomes `x = ANY (array)`.
//!
//! ponytail: only the WHERE and ON quals of a SELECT, UPDATE, DELETE or
//! MERGE (the pulled-up subqueries' own quals aren't searched again), and a subquery is flattened only if it is the IN's own and
//! simple; a correlated IN subquery that isn't simple stays a subplan.

use super::cost::func_volatility;
use super::{conjuncts, rels_of};
use crate::nodes::read::map_query_vars;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use parser::ast::{BoolExprType, JoinType};
use std::collections::BTreeSet;
use storage::Oid;

const BTREE_AM_OID: Oid = 403;

/// `pull_up_sublinks` on `q`'s WHERE and JOIN/ON quals.
pub(super) fn pull_up_sublinks(cat: &CatalogSnapshot, q: &mut Query) {
    if q.command_type == CmdType::Insert
        || q.set_operations.is_some()
        || q.jointree.fromlist.is_empty()
    {
        return;
    }
    let mut fromlist = std::mem::take(&mut q.jointree.fromlist);
    let (mut available, mut nulled) = (BTreeSet::new(), BTreeSet::new());
    for n in &mut fromlist {
        jointree_recurse(cat, q, n);
        rels_of(n, &mut available);
        join_rtis(n, &mut available);
        super::nullable(n, &mut nulled);
    }
    let w = q.jointree.quals.take();
    let (joins, kept) = convert_quals(cat, q, w, &available, &nulled);
    if !joins.is_empty() {
        let mut top = from_node(fromlist);
        stack(&mut top, joins);
        fromlist = vec![top];
    }
    q.jointree.fromlist = fromlist;
    q.jointree.quals = kept;
    // pull_up_subqueries, in join tree order
    let mut rtis = Vec::new();
    for n in &q.jointree.fromlist {
        semi_rtis(q, n, &mut rtis);
    }
    for rti in rtis {
        pull_up_simple_subquery(cat, q, rti);
    }
}

/// `pull_up_sublinks_jointree_recurse` of a join's ON quals: an inner
/// join's new joins go above it, an outer join's into its nullable side
/// (reading only that side).
fn jointree_recurse(cat: &CatalogSnapshot, q: &mut Query, n: &mut JoinNode) {
    let JoinNode::Join(j) = n else { return };
    jointree_recurse(cat, q, &mut j.larg);
    jointree_recurse(cat, q, &mut j.rarg);
    let mut nulled = BTreeSet::new();
    super::nullable(&j.larg, &mut nulled);
    super::nullable(&j.rarg, &mut nulled);
    let side = |n: &JoinNode| {
        let mut r = BTreeSet::new();
        rels_of(n, &mut r);
        join_rtis(n, &mut r);
        r
    };
    let available = match j.jointype {
        JoinType::Inner => &side(&j.larg) | &side(&j.rarg),
        JoinType::Left => side(&j.rarg),
        JoinType::Right => side(&j.larg),
        _ => return,
    };
    let (joins, kept) = convert_quals(cat, q, j.quals.take(), &available, &nulled);
    j.quals = kept;
    match j.jointype {
        JoinType::Inner => stack(n, joins),
        JoinType::Left => stack(&mut j.rarg, joins),
        _ => stack(&mut j.larg, joins),
    }
}

/// `j->larg = *jtlink; *jtlink = j`: each join on top of the last.
fn stack(link: &mut JoinNode, joins: Vec<JoinTree>) {
    for mut j in joins {
        j.larg = std::mem::replace(link, JoinNode::Rel(0));
        *link = JoinNode::Join(Box::new(j));
    }
}

/// `pull_up_sublinks_qual_recurse` (top-level AND only): the joins the
/// convertible sublinks of `quals` become, and the rest of `quals`.
/// `nulled`: the relations outer joins below the quals null.
fn convert_quals(
    cat: &CatalogSnapshot,
    q: &mut Query,
    quals: Option<Expr>,
    available: &BTreeSet<usize>,
    nulled: &BTreeSet<usize>,
) -> (Vec<JoinTree>, Option<Expr>) {
    let (mut joins, kept) = convert_quals_to(cat, q, quals, &[(available, nulled)]);
    (joins.pop().unwrap_or_default(), kept)
}

/// [`convert_quals`] with the joins going to the first of `targets`
/// (each a jtlink's available relations and nulled ones) whose relations
/// the sublink reads; each join's pulled-up quals are processed the same
/// way, their joins going below it or into its right side.
fn convert_quals_to(
    cat: &CatalogSnapshot,
    q: &mut Query,
    quals: Option<Expr>,
    targets: &[(&BTreeSet<usize>, &BTreeSet<usize>)],
) -> (Vec<Vec<JoinTree>>, Option<Expr>) {
    let mut joins: Vec<Vec<JoinTree>> = targets.iter().map(|_| Vec::new()).collect();
    let Some(w) = quals else {
        return (joins, None);
    };
    // (no sublink conjunct and already flat: the quals stay as they are)
    let sub = |c: &Expr| match c {
        Expr::SubLink(_) => true,
        Expr::Bool(b) => b.boolop == BoolExprType::Not && matches!(b.args[0], Expr::SubLink(_)),
        _ => false,
    };
    let is_and = |c: &Expr| matches!(c, Expr::Bool(b) if b.boolop == BoolExprType::And);
    let flat = match &w {
        Expr::Bool(b) if b.boolop == BoolExprType::And => {
            b.location == Loc(-1)
                && b.args.len() > 1
                && b.args.iter().all(|a| !is_and(a) && !sub(a))
        }
        c => !sub(c),
    };
    if flat {
        return (joins, Some(w));
    }
    let mut cs = Vec::new();
    conjuncts(w, &mut cs);
    let mut kept = Vec::new();
    for mut c in cs {
        if let Expr::SubLink(s) = &c
            && s.sub_link_type == SubLinkType::Any
            && let Some(saop) = values_to_any(cat, s)
        {
            c = saop;
        }
        let mut made = None;
        for (k, &(available, nulled)) in targets.iter().enumerate() {
            made = match &c {
                Expr::SubLink(s) if s.sub_link_type == SubLinkType::Exists => {
                    convert_exists(cat, q, s, false, available)
                }
                Expr::SubLink(s) if s.sub_link_type == SubLinkType::Any => {
                    convert_any(cat, q, s, false, available, nulled)
                }
                Expr::Bool(b) if b.boolop == BoolExprType::Not => match &b.args[0] {
                    Expr::SubLink(s) if s.sub_link_type == SubLinkType::Exists => {
                        convert_exists(cat, q, s, true, available)
                    }
                    Expr::SubLink(s) if s.sub_link_type == SubLinkType::Any => {
                        convert_any(cat, q, s, true, available, nulled)
                    }
                    _ => None,
                },
                _ => None,
            }
            .map(|j| (k, j));
            if made.is_some() {
                break;
            }
        }
        let Some((k, mut j)) = made else {
            kept.push(c);
            continue;
        };
        // (the pulled-up join tree's ON quals, then its quals: their
        // joins go below this one or into its right side)
        jointree_recurse(cat, q, &mut j.rarg);
        let (mut child, mut cnulled) = (BTreeSet::new(), BTreeSet::new());
        rels_of(&j.rarg, &mut child);
        join_rtis(&j.rarg, &mut child);
        super::nullable(&j.rarg, &mut cnulled);
        let (available, nulled) = targets[k];
        let (mut inner, rest) = convert_quals_to(
            cat,
            q,
            j.quals.take(),
            &[(available, nulled), (&child, &cnulled)],
        );
        j.quals = rest;
        stack(&mut j.rarg, inner.pop().unwrap_or_default());
        joins[k].extend(inner.pop().unwrap_or_default());
        joins[k].push(j);
    }
    (joins, (!kept.is_empty()).then(|| and_of(kept)))
}

/// The IN subqueries (semi or anti joins' right sides that are subquery
/// entries) under `n`, in join tree order.
fn semi_rtis(q: &Query, n: &JoinNode, out: &mut Vec<usize>) {
    let JoinNode::Join(j) = n else { return };
    semi_rtis(q, &j.larg, out);
    if matches!(j.jointype, JoinType::Semi | JoinType::Anti)
        && let JoinNode::Rel(r) = j.rarg
        && matches!(q.rte(r).kind, RteKind::Subquery(_))
    {
        out.push(r);
    }
    semi_rtis(q, &j.rarg, out);
}

/// The join range table entries under `n`.
fn join_rtis(n: &JoinNode, out: &mut BTreeSet<usize>) {
    if let JoinNode::Join(j) = n {
        if j.rtindex > 0 {
            out.insert(j.rtindex);
        }
        join_rtis(&j.larg, out);
        join_rtis(&j.rarg, out);
    }
}

pub(super) fn and_of(mut v: Vec<Expr>) -> Expr {
    if v.len() == 1 {
        return v.pop().unwrap();
    }
    Expr::Bool(BoolExpr {
        boolop: BoolExprType::And,
        args: v,
        location: Loc(-1),
    })
}

/// A FROM list as one join tree node (inner joins of its items).
pub(super) fn from_node(list: Vec<JoinNode>) -> JoinNode {
    let mut it = list.into_iter();
    let first = it.next().expect("a nonempty FROM list");
    it.fold(first, |l, r| {
        JoinNode::Join(Box::new(JoinTree {
            jointype: JoinType::Inner,
            larg: l,
            rarg: r,
            quals: None,
            rtindex: 0,
            info: Default::default(),
        }))
    })
}

/// The rtindexes of `q`'s level the Vars of level `level` (relative to
/// `e`) in `e` read.
pub(super) fn level_varnos(e: &Expr, level: u32) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    walk_expr(e, 0, &mut |e, d| {
        if let Expr::Var(v) = e
            && v.varlevelsup == d + level
        {
            out.insert(v.varno);
        }
        true
    });
    out
}

/// [`level_varnos`] over a query.
pub(super) fn query_level_varnos(q: &Query, level: u32) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    walk_query(q, 0, &mut |e, d| {
        if let Expr::Var(v) = e
            && v.varlevelsup == d + level
        {
            out.insert(v.varno);
        }
        true
    });
    out
}

/// `simplify_EXISTS_query`: drop what can't change whether rows come
/// back; false if the target list can't be dropped.
pub(super) fn simplify_exists(q: &mut Query) -> bool {
    if q.command_type != CmdType::Select
        || q.set_operations.is_some()
        || q.has_aggs
        || !q.grouping_sets.is_empty()
        || q.has_window_funcs
        || q.target_list.iter().any(|t| super::has_srf(&t.expr))
        || q.having_qual.is_some()
        || q.limit_offset.is_some()
        || !q.locked.is_empty()
        || !q.row_marks.is_empty()
    {
        return false;
    }
    if let Some(l) = &q.limit_count {
        // a constant positive (or NULL) LIMIT doesn't matter
        match super::cost::const_count(l) {
            Some(Some(n)) if n <= 0.0 => return false,
            Some(_) => q.limit_count = None,
            None => return false,
        }
    }
    q.target_list.clear();
    q.group_clause.clear();
    q.window_clause.clear();
    q.distinct_clause.clear();
    q.sort_clause.clear();
    q.has_distinct_on = false;
    // the GROUP entry goes (a RESULT-like entry outside the join tree
    // keeps the range table's numbering)
    if let Some((rti, _)) = q.group_rte() {
        q.rtable[rti - 1].kind =
            RteKind::Subquery(Box::new(crate::analyze::empty_query(CmdType::Select)));
    }
    true
}

/// matches subselect.c convert_EXISTS_to_ANY: a correlated EXISTS
/// subquery (simplified) whose WHERE equates outer expressions to inner
/// ones by hashable operators, as an uncorrelated ANY sublink returning
/// the inner sides (its test reads them as `Sublink` Params by resno).
pub(super) fn exists_to_any(cat: &CatalogSnapshot, sub: &Query) -> Option<SubLink> {
    let mut sub = sub.clone();
    let w = sub.jointree.quals.take()?;
    if !query_level_varnos(&sub, 1).is_empty() || func_volatility(cat, &w, b'v') {
        return None;
    }
    let hash_ok = |o: &OpExpr| {
        o.kind == OpKind::Op
            && o.args.len() == 2
            && (cat.oper(o.opno)).is_some_and(|op| {
                op.oprcanhash && cat.proc(op.oprcode).is_some_and(|p| p.proisstrict)
            })
            && (!super::joinpath::POLYMORPHIC_EQ.contains(&o.opno)
                || super::type_hashable(cat, o.args[0].typ()))
    };
    let mut cs = Vec::new();
    conjuncts(w, &mut cs);
    let (mut tests, mut rest): (Vec<OpExpr>, Vec<Expr>) = (Vec::new(), Vec::new());
    for c in cs {
        match c {
            Expr::Op(o) if hash_ok(&o) && !level_varnos(&o.args[0], 1).is_empty() => tests.push(o),
            Expr::Op(mut o) if hash_ok(&o) && !level_varnos(&o.args[1], 1).is_empty() => {
                let com = cat.oper(o.opno).map_or(0, |op| op.oprcom);
                o.opno = com;
                o.opfuncid = cat.oper(com).map_or(0, |op| op.oprcode);
                o.args.swap(0, 1);
                if com == 0 || !hash_ok(&o) {
                    return None;
                }
                tests.push(o);
            }
            c => rest.push(c),
        }
    }
    let upper = |e: &Expr, min: u32| {
        let mut found = false;
        walk_expr(e, 0, &mut |e, d| {
            found |= matches!(e, Expr::Var(v) if v.varlevelsup >= d + min)
                || matches!(e, Expr::Aggref(_) | Expr::SubLink(_) | Expr::SubPlan(_));
            !found
        });
        found
    };
    if tests.is_empty()
        || rest.iter().any(|e| !level_varnos(e, 1).is_empty())
        || tests.iter().any(|o| upper(&o.args[1], 1))
        // (the outer sides read only the outer level: ponytail, not a
        // level above it either)
        || tests.iter().any(|o| !level_varnos(&o.args[0], 0).is_empty() || upper(&o.args[0], 2))
    {
        return None;
    }
    sub.jointree.quals = match rest.len() {
        0 => None,
        1 => rest.pop(),
        _ => Some(Expr::Bool(BoolExpr {
            boolop: BoolExprType::And,
            args: rest,
            location: Loc(-1),
        })),
    };
    let mut test = Vec::new();
    for (i, mut o) in tests.into_iter().enumerate() {
        let r = o.args.pop().expect("binary");
        let mut l = o.args.pop().expect("binary");
        adjust_levels(&mut l, -1, 0);
        let resno = i as i16 + 1;
        o.args = vec![
            l,
            Expr::Param(Param {
                paramkind: ParamKind::Sublink,
                paramid: resno as usize,
                paramtype: r.typ(),
                paramtypmod: r.typmod(),
                paramcollid: r.collation(),
                location: Loc(-1),
            }),
        ];
        sub.target_list.push(TargetEntry {
            expr: r,
            resno,
            resname: None,
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        });
        test.push(Expr::Op(o));
    }
    let testexpr = match test.len() {
        1 => test.pop(),
        _ => Some(Expr::Bool(BoolExpr {
            boolop: BoolExprType::And,
            args: test,
            location: Loc(-1),
        })),
    };
    Some(SubLink {
        sub_link_type: SubLinkType::Any,
        testexpr,
        subselect: Box::new(sub),
        sub_link_id: 0,
        out_col: 0,
        volatile_test: false,
        typ: types::typoid::BOOL,
        typmod: -1,
        collid: 0,
        location: Loc(-1),
    })
}

/// Moves `sub`'s range table to the end of `q`'s: its Vars renumbered
/// (`OffsetVarNodes`) and its outer references one level closer
/// (`IncrementVarSublevelsUp(-1, 1)`). The offset.
pub(super) fn merge_level(q: &mut Query, sub: &mut Query) -> usize {
    let off = q.rtable.len();
    map_query_vars(sub, 0, &mut |v, d| {
        (v.varlevelsup == d).then(|| {
            Expr::Var(Var {
                varno: v.varno + off,
                varnullingrels: v.varnullingrels.offset(off),
                ..v.clone()
            })
        })
    });
    super::wholerow::offset_rows(sub, 0, off);
    // (the join columns' markers, which [`super::pullup`] reads)
    crate::nodes::read::map_query_exprs(sub, 0, &mut |e, d| {
        match e {
            Expr::Coalesce(c) if c.syn.0 > 0 && c.syn.2 == d => c.syn.0 += off,
            Expr::Func(f) if f.syn.0 > 0 && f.syn.2 == d => f.syn.0 += off,
            _ => {}
        }
        true
    });
    for n in &mut sub.jointree.fromlist {
        offset_node(n, off);
    }
    adjust_query_levels(sub, -1, 1);
    q.rtable.append(&mut sub.rtable);
    for p in &mut sub.placeholders {
        p.rti += off;
        p.eval_at = p.eval_at.iter().map(|r| r + off).collect();
    }
    q.placeholders.append(&mut sub.placeholders);
    off
}

fn offset_node(n: &mut JoinNode, off: usize) {
    match n {
        JoinNode::Rel(r) => *r += off,
        JoinNode::Join(j) => {
            if j.rtindex > 0 {
                j.rtindex += off;
            }
            offset_node(&mut j.larg, off);
            offset_node(&mut j.rarg, off);
        }
    }
}

/// `add_antijoin_rte`: a join entry with no columns for the anti join.
fn add_antijoin_rte(q: &mut Query) -> usize {
    q.rtable.push(RangeTblEntry::new(
        RteKind::Join {
            jointype: JoinType::Anti,
            aliasvars: Vec::new(),
        },
        None,
        Alias {
            aliasname: "*ANTI*".into(),
            colnames: Default::default(),
        },
    ));
    q.rtable.len()
}

/// `convert_EXISTS_sublink_to_join` (`under_not`: NOT EXISTS, an anti
/// join); `larg` is left for the caller.
fn convert_exists(
    cat: &CatalogSnapshot,
    q: &mut Query,
    s: &SubLink,
    under_not: bool,
    available: &BTreeSet<usize>,
) -> Option<JoinTree> {
    let mut sub = (*s.subselect).clone();
    if !sub.cte_list.is_empty() || !simplify_exists(&mut sub) {
        return None;
    }
    let w = sub.jointree.quals.take()?;
    // the rest must not read this level; the WHERE must
    if !query_level_varnos(&sub, 1).is_empty() {
        return None;
    }
    let upper = level_varnos(&w, 1);
    if upper.is_empty() || !upper.is_subset(available) || func_volatility(cat, &w, b'v') {
        return None;
    }
    // ponytail: no RESULT entry for an empty FROM (replace_empty_jointree)
    if sub.jointree.fromlist.is_empty() {
        return None;
    }
    sub.jointree.quals = Some(w);
    merge_level(q, &mut sub);
    let quals = sub.jointree.quals.take();
    let rtindex = if under_not { add_antijoin_rte(q) } else { 0 };
    Some(JoinTree {
        jointype: if under_not {
            JoinType::Anti
        } else {
            JoinType::Semi
        },
        larg: JoinNode::Rel(0),
        rarg: from_node(std::mem::take(&mut sub.jointree.fromlist)),
        quals,
        rtindex,
        info: Default::default(),
    })
}

/// `convert_ANY_sublink_to_join` (`under_not`: NOT IN, an anti join,
/// only if nothing on either side can be NULL): the subquery becomes a
/// range table entry; the join and that entry's rtindex.
fn convert_any(
    cat: &CatalogSnapshot,
    q: &mut Query,
    s: &SubLink,
    under_not: bool,
    available: &BTreeSet<usize>,
    nulled: &BTreeSet<usize>,
) -> Option<JoinTree> {
    let sub = &s.subselect;
    if under_not && (!testexpr_not_nullable(cat, q, s, nulled) || !outputs_not_nullable(cat, sub)) {
        return None;
    }
    if !query_level_varnos(sub, 1).is_subset(available) {
        return None;
    }
    let test = s.testexpr.as_ref()?;
    let upper = level_varnos(test, 0);
    if upper.is_empty()
        || !upper.is_subset(available)
        || s.volatile_test
        || func_volatility(cat, test, b'v')
    {
        return None;
    }
    let outs: Vec<&TargetEntry> = sub.target_list.iter().filter(|t| !t.resjunk).collect();
    let rti = q.rtable.len() + 1;
    let mut quals = test.clone();
    sublink_params_to_vars(&mut quals, &|id| {
        let t = outs.iter().find(|t| t.resno as usize == id)?;
        Some(crate::analyze::var(
            rti,
            t.resno,
            t.expr.typ(),
            t.expr.typmod(),
            t.expr.collation(),
        ))
    });
    let colnames = outs
        .iter()
        .map(|t| t.resname.clone().unwrap_or_default())
        .collect::<Vec<_>>()
        .into();
    q.rtable.push(RangeTblEntry::new(
        RteKind::Subquery(sub.clone()),
        None,
        Alias {
            aliasname: "unnamed_subquery".into(),
            colnames,
        },
    ));
    let rtindex = if under_not { add_antijoin_rte(q) } else { 0 };
    Some(JoinTree {
        jointype: if under_not {
            JoinType::Anti
        } else {
            JoinType::Semi
        },
        larg: JoinNode::Rel(0),
        rarg: JoinNode::Rel(rti),
        quals: Some(quals),
        rtindex,
        info: Default::default(),
    })
}

/// `sublink_testexpr_is_not_nullable`: the NOT IN's comparisons are
/// operators of a btree or hash family (`op_is_safe_index_member`) between
/// non-nullable outer expressions and the bare subquery outputs.
fn testexpr_not_nullable(
    cat: &CatalogSnapshot,
    q: &Query,
    s: &SubLink,
    nulled: &BTreeSet<usize>,
) -> bool {
    let safe = |opno: Oid| {
        cat.amops_of(opno)
            .any(|a| a.amopmethod == BTREE_AM_OID || a.amopmethod == super::HASH_AM_OID)
    };
    let mut pairs: Vec<(&Expr, &Expr)> = Vec::new();
    let op = |e: &Expr| matches!(e, Expr::Op(o) if o.args.len() == 2 && safe(o.opno));
    let Some(test) = s.testexpr.as_ref() else {
        return false;
    };
    match test {
        Expr::Op(o) if op(test) => pairs.push((&o.args[0], &o.args[1])),
        Expr::Bool(b) if b.boolop != BoolExprType::Not => {
            for a in &b.args {
                let Expr::Op(o) = a else { return false };
                if !op(a) {
                    return false;
                }
                pairs.push((&o.args[0], &o.args[1]));
            }
        }
        Expr::RowCompare(rc) if rc.opnos.iter().all(|&o| safe(o)) => {
            pairs.extend(rc.largs.iter().zip(&rc.rargs));
        }
        _ => return false,
    }
    // every inner operand a possibly-relabeled sublink Param
    let bare = |mut e: &Expr| {
        while let Expr::Relabel(r) = e {
            e = &r.arg;
        }
        matches!(e, Expr::Param(p) if p.paramkind == ParamKind::Sublink)
    };
    pairs
        .iter()
        .all(|(l, r)| bare(r) && nonnullable(cat, q, nulled, &flatten_aliases(q, l)))
}

/// `query_outputs_are_not_nullable`: every output column of `sub` is
/// provably non-NULL (NOT NULL columns not nulled by outer joins, or Vars
/// a strict WHERE / inner ON qual rejects NULLs of).
fn outputs_not_nullable(cat: &CatalogSnapshot, sub: &Query) -> bool {
    if sub.set_operations.is_some() || !sub.grouping_sets.is_empty() {
        return false;
    }
    let mut nulled = BTreeSet::new();
    (sub.jointree.fromlist.iter()).for_each(|n| super::nullable(n, &mut nulled));
    let mut safe_vars: Option<Vec<(usize, i16)>> = None;
    for t in sub.target_list.iter().filter(|t| !t.resjunk) {
        let mut e = &t.expr;
        while let Expr::Relabel(r) = e {
            e = &r.arg;
        }
        let e = flatten_aliases(sub, e);
        if nonnullable(cat, sub, &nulled, &e) {
            continue;
        }
        let Expr::Var(v) = &e else { return false };
        if v.varlevelsup != 0 {
            return false;
        }
        let vars = safe_vars.get_or_insert_with(|| {
            let mut quals = Vec::new();
            safe_quals(&sub.jointree.fromlist, &mut quals);
            quals.extend(sub.jointree.quals.iter().cloned());
            (quals.iter())
                .flat_map(|q| {
                    super::outerjoin::nonnullable_of(cat, sub, Some(&flatten_aliases(sub, q)))
                })
                .collect()
        });
        if !vars.contains(&(v.varno, v.varattno)) {
            return false;
        }
    }
    true
}

/// `find_subquery_safe_quals`: the ON quals of joins not below the
/// nullable side of an outer join.
fn safe_quals(list: &[JoinNode], out: &mut Vec<Expr>) {
    for n in list {
        let JoinNode::Join(j) = n else { continue };
        match j.jointype {
            JoinType::Inner => {
                safe_quals(std::slice::from_ref(&j.larg), out);
                safe_quals(std::slice::from_ref(&j.rarg), out);
                out.extend(j.quals.iter().cloned());
            }
            JoinType::Left | JoinType::Semi | JoinType::Anti => {
                safe_quals(std::slice::from_ref(&j.larg), out)
            }
            JoinType::Right => safe_quals(std::slice::from_ref(&j.rarg), out),
            _ => {}
        }
    }
}

/// `flatten_join_alias_vars` and `flatten_group_exprs` of `e`.
fn flatten_aliases(q: &Query, e: &Expr) -> Expr {
    let mut e = e.clone();
    crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
        if v.varlevelsup != d || v.varattno <= 0 {
            return None;
        }
        let k = v.varattno as usize - 1;
        let x = match &q.rte(v.varno).kind {
            RteKind::Group { exprs } => exprs.get(k)?,
            RteKind::Join { aliasvars, .. } => aliasvars.get(k)?,
            _ => return None,
        };
        Some(crate::nodes::read::level_copy(&flatten_aliases(q, x), d))
    });
    e
}

/// `expr_is_nonnullable`: a NOT NULL column (`var_is_nonnullable`: of a
/// relation without inheritance children, not nulled by an outer join of
/// `q`'s, in `nulled`) or an expression of such that can't be NULL.
fn nonnullable(cat: &CatalogSnapshot, q: &Query, nulled: &BTreeSet<usize>, e: &Expr) -> bool {
    let nn = |e: &Expr| nonnullable(cat, q, nulled, e);
    match e {
        Expr::Var(v) => {
            if v.varlevelsup != 0
                || nulled.contains(&v.varno)
                || v.varreturningtype != ReturningType::Default
                || v.varattno == 0
            {
                return false;
            }
            if v.varattno < 0 {
                return true;
            }
            let RteKind::Relation {
                relid,
                relkind,
                inh,
            } = q.rte(v.varno).kind
            else {
                return false;
            };
            if inh && relkind != b'p' && cat.rel(relid).is_some_and(|r| r.relhassubclass) {
                return false;
            }
            cat.attribute(relid, v.varattno).is_some_and(|a| {
                cat.att_not_null_valid(a) && !(relkind == b'p' && a.attgenerated == b'v')
            })
        }
        Expr::Const(k) => k.value.is_some(),
        Expr::Coalesce(c) => c.args.iter().any(nn),
        Expr::MinMax(m) => m.args.iter().any(nn),
        Expr::Case(c) => nn(&c.defresult) && c.args.iter().all(|w| nn(&w.result)),
        Expr::Array(_) | Expr::NullTest(_) | Expr::BooleanTest(_) => true,
        Expr::Relabel(r) => nn(&r.arg),
        _ => false,
    }
}

/// `convert_VALUES_to_ANY`: `x op ANY (VALUES (c1), (c2), ...)` of two or
/// more rows that are constants (after folding) is `x op ANY ('{c1,c2}')`.
fn values_to_any(cat: &CatalogSnapshot, s: &SubLink) -> Option<Expr> {
    let v = &s.subselect;
    // (a test folded to a constant already: stock folds after this, so
    // the array it makes folds to that constant)
    if let Some(k @ Expr::Const(_)) = &s.testexpr
        && v.target_list.len() == 1
        && v.limit_count.is_none()
        && v.limit_offset.is_none()
        && let [rte] = &v.rtable[..]
        && let RteKind::Values { lists, .. } = &rte.kind
        && lists.len() >= 2
        && !lists
            .iter()
            .flatten()
            .any(|e| func_volatility(cat, e, b'v'))
    {
        return Some(k.clone());
    }
    let Some(Expr::Op(o)) = s.testexpr.as_ref() else {
        return None;
    };
    if o.args.len() != 2
        || v.target_list.len() > 1
        || v.limit_count.is_some()
        || v.limit_offset.is_some()
        || !v.sort_clause.is_empty()
        || v.rtable.len() != 1
    {
        return None;
    }
    let RteKind::Values { lists, .. } = &v.rtable[0].kind else {
        return None;
    };
    if lists.len() < 2
        || lists
            .iter()
            .flatten()
            .any(|e| func_volatility(cat, e, b'v'))
    {
        return None;
    }
    let rightop = &o.args[1];
    let mut exprs = Vec::new();
    for l in lists {
        let mut value = rightop.clone();
        sublink_params_to_vars(&mut value, &|id| (id == 1).then(|| l[0].clone()));
        super::fold_consts(cat, &mut value);
        if !matches!(value, Expr::Const(_)) {
            return None;
        }
        exprs.push(value);
    }
    // make_SAOP_expr
    let ct = rightop.typ();
    let at = cat.typ(ct).map_or(0, |t| t.typarray);
    if at == 0 {
        return None;
    }
    let mut arr = Expr::Array(ArrayExpr {
        array_typeid: at,
        array_collid: v.target_list.first()?.expr.collation(),
        element_typeid: ct,
        elements: exprs,
        multidims: false,
        location: Loc(-1),
        list_start: Loc(-1),
        list_end: Loc(-1),
    });
    super::fold_consts(cat, &mut arr);
    Some(Expr::ScalarArrayOp(ScalarArrayOpExpr {
        opno: o.opno,
        opfuncid: o.opfuncid,
        use_or: true,
        inputcollid: o.inputcollid,
        args: vec![o.args[0].clone(), arr],
        location: Loc(-1),
    }))
}

/// `convert_testexpr`: the sublink's output Params become `f`'s Vars.
fn sublink_params_to_vars(e: &mut Expr, f: &dyn Fn(usize) -> Option<Expr>) {
    if let Expr::Param(p) = e
        && p.paramkind == ParamKind::Sublink
        && let Some(v) = f(p.paramid)
    {
        *e = v;
        return;
    }
    // a sublink inside (`f1 IN (...)` in the tested expression) has
    // Params of its own
    if matches!(e, Expr::SubLink(_)) {
        return;
    }
    for c in e.children_mut() {
        sublink_params_to_vars(c, f);
    }
}

/// `is_simple_subquery` (no security barrier or LATERAL restrictions to
/// check here: not under an outer join).
pub(super) fn is_simple(cat: &CatalogSnapshot, sub: &Query) -> bool {
    sub.command_type == CmdType::Select
        && sub.set_operations.is_none()
        && !sub.has_aggs
        && !sub.has_window_funcs
        && !sub.target_list.iter().any(|t| super::has_srf(&t.expr))
        && sub.group_clause.is_empty()
        && sub.grouping_sets.is_empty()
        && sub.having_qual.is_none()
        && sub.sort_clause.is_empty()
        && sub.distinct_clause.is_empty()
        && sub.limit_offset.is_none()
        && sub.limit_count.is_none()
        && sub.locked.is_empty()
        && sub.row_marks.is_empty()
        && sub.cte_list.is_empty()
        && !sub
            .target_list
            .iter()
            .any(|t| func_volatility(cat, &t.expr, b'v'))
}

/// `pull_up_simple_subquery` of the IN subquery at `rti` (the right side
/// of a semi join made above), if simple: its relations join the level,
/// its WHERE goes before the join's quals, its outputs replace the
/// join quals' Vars of it. Like stock, the dead entry stays in the range
/// table (emptied).
fn pull_up_simple_subquery(cat: &CatalogSnapshot, q: &mut Query, rti: usize) {
    let RteKind::Subquery(sub) = &q.rtable[rti - 1].kind else {
        return;
    };
    // ponytail: no RESULT entry for an empty FROM
    if !is_simple(cat, sub) || sub.jointree.fromlist.is_empty() {
        return;
    }
    let lateral = !query_level_varnos(sub, 1).is_empty();
    // (its own SubLinks first, as pull_up_simple_subquery's pull_up_sublinks)
    let mut sub = (**sub).clone();
    pull_up_sublinks(cat, &mut sub);
    if !is_simple(cat, &sub) {
        return;
    }
    // is_simple_subquery's LATERAL restrictions, the semi join being the
    // lowest outer join: no outer references outside it, nor in or below
    // an outer join of the subquery
    if lateral {
        let mut safe = BTreeSet::new();
        if let Some(j) = q
            .jointree
            .fromlist
            .iter_mut()
            .find_map(|n| find_semi(n, rti))
        {
            rels_of(&j.larg, &mut safe);
            rels_of(&j.rarg, &mut safe);
            join_rtis(&j.larg, &mut safe);
            join_rtis(&j.rarg, &mut safe);
        }
        if sub.jointree.fromlist.iter().any(|n| outer_refs(n, &safe))
            || refs_outside(&sub.jointree.quals, &safe)
            || sub
                .target_list
                .iter()
                .any(|t| !level_varnos(&t.expr, 1).is_subset(&safe))
        {
            return;
        }
    }
    if let RteKind::Subquery(dead) = &mut q.rtable[rti - 1].kind {
        dead.rtable.clear();
        dead.jointree = FromExpr::default();
        dead.target_list.clear();
    }
    merge_level(q, &mut sub);
    let tlist = std::mem::take(&mut sub.target_list);
    let mut quals = Vec::new();
    if let Some(w) = sub.jointree.quals.take() {
        conjuncts(w, &mut quals);
    }
    // (a volatile variable-free conjunct stays on its FROM list:
    // distribute_qual_to_rels' qualscope)
    let (vol, rest): (Vec<Expr>, Vec<Expr>) =
        (quals.into_iter()).partition(|e| super::pullup::volatile_const(cat, e));
    let mut quals = rest;
    let mut items = std::mem::take(&mut sub.jointree.fromlist);
    let mut rarg = match items.len() {
        1 if !vol.is_empty() => super::pullup::one_item_from(q, items.pop().unwrap(), rti),
        _ => from_node(items),
    };
    if let JoinNode::Join(r) = &mut rarg
        && !vol.is_empty()
    {
        r.quals = Some(and_of(vol));
    }
    let Some(j) = q
        .jointree
        .fromlist
        .iter_mut()
        .find_map(|n| find_semi(n, rti))
    else {
        return;
    };
    j.rarg = rarg;
    if let Some(t) = j.quals.take() {
        let mut t = t;
        crate::nodes::read::map_vars(&mut t, 0, &mut |v, d| {
            (v.varno == rti && v.varlevelsup == d).then(|| {
                let te = tlist.iter().find(|t| t.resno == v.varattno)?;
                Some(crate::nodes::read::level_copy(&te.expr, d))
            })?
        });
        conjuncts(t, &mut quals);
    }
    j.quals = (!quals.is_empty()).then(|| and_of(quals));
}

/// Whether `n`'s join quals read relations of the level above outside
/// `safe` (none below an outer join): prepjointree.c
/// `jointree_contains_lateral_outer_refs`.
fn outer_refs(n: &JoinNode, safe: &BTreeSet<usize>) -> bool {
    let JoinNode::Join(j) = n else { return false };
    let none = BTreeSet::new();
    let safe = if j.jointype == JoinType::Inner {
        safe
    } else {
        &none
    };
    outer_refs(&j.larg, safe) || outer_refs(&j.rarg, safe) || refs_outside(&j.quals, safe)
}

fn refs_outside(e: &Option<Expr>, safe: &BTreeSet<usize>) -> bool {
    e.as_ref()
        .is_some_and(|e| !level_varnos(e, 1).is_subset(safe))
}

/// The semi join whose right side is `rti`.
fn find_semi(n: &mut JoinNode, rti: usize) -> Option<&mut JoinTree> {
    let JoinNode::Join(j) = n else { return None };
    if matches!(j.jointype, JoinType::Semi | JoinType::Anti) && j.rarg == JoinNode::Rel(rti) {
        return Some(j);
    }
    find_semi(&mut j.larg, rti).or_else(|| find_semi(&mut j.rarg, rti))
}
