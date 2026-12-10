//! Outer joins made inner or anti joins (prepjointree.c
//! `reduce_outer_joins`): a LEFT / RIGHT / FULL join whose nullable side
//! an upper qual rejects NULLs of (`find_nonnullable_rels`) can't produce
//! null-extended rows that survive, so it is an inner (or, for FULL, a
//! one-sided) join; a LEFT join whose nullable side an upper `x IS NULL`
//! forces to NULL (`find_forced_null_vars`), where `x` can't be NULL in a
//! joined row (a strict join qual reads it, or it is NOT NULL), returns
//! only the unmatched rows: an anti join, and the `IS NULL` goes
//! (`remove_redundant_nullability_quals`).
//!
//! ponytail: a RIGHT join reduced to an anti join isn't (stock swaps RIGHT
//! joins to LEFT first).

use super::rels_of;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use parser::ast::{BoolExprType, BoolTestType, JoinType, NullTestType};
use std::collections::BTreeSet;

type VarId = (usize, i16);

/// `find_nonnullable_vars` (top-level semantics): the level-0 Vars a
/// qual can't be true (or, for `top`, not false-or-null) for when NULL.
fn nonnullable(cat: &CatalogSnapshot, q: &Query, e: &Expr, top: bool, out: &mut Vec<VarId>) {
    let strict = |f: u32| cat.proc(f).is_some_and(|p| p.proisstrict);
    let all = |args: &[Expr], out: &mut Vec<VarId>| {
        for a in args {
            nonnullable(cat, q, a, false, out);
        }
    };
    match e {
        // matches clauses.c find_nonnullable_rels_walker: a PlaceHolderVar
        // is as strict as its expression, and like a Var of its relation
        // when its syntactic scope is one relation
        Expr::Var(v) if v.varlevelsup == 0 && v.varattno >= PHV_ATTNO => {
            if let Some(ph) =
                (q.placeholders.iter()).find(|p| p.rti == v.varno && p.attno == v.varattno)
            {
                nonnullable(cat, q, &ph.expr, top, out);
                match ph.eval_at.len() {
                    0 => out.push((v.varno, v.varattno)),
                    1 => out.extend(ph.eval_at.first().map(|&r| (r, v.varattno))),
                    _ => {}
                }
            }
        }
        Expr::Var(v) if v.varlevelsup == 0 => out.push((v.varno, v.varattno)),
        // an ANY / ROWCOMPARE SubPlan's test expression (its sublink's
        // lefthand side)
        Expr::SubPlan(sp)
            if top && matches!(sp.sub_link_type, SubLinkType::Any | SubLinkType::RowCompare) =>
        {
            if let Some(t) = &sp.testexpr {
                nonnullable(cat, q, t, top, out)
            }
        }
        Expr::Func(f) if strict(f.funcid) => all(&f.args, out),
        Expr::Op(o) if o.kind == OpKind::Op && strict(o.opfuncid) => all(&o.args, out),
        // matches clauses.c is_strict_saop: a non-empty constant array
        Expr::ScalarArrayOp(s)
            if strict(s.opfuncid)
                && matches!(&s.args[1], Expr::Const(c) if c.value.is_some())
                && super::cost::estimate_array_length(&s.args[1]) > 0.0 =>
        {
            all(&s.args, out)
        }
        Expr::Bool(b) => match b.boolop {
            BoolExprType::And if top => {
                for a in &b.args {
                    nonnullable(cat, q, a, true, out);
                }
            }
            BoolExprType::And | BoolExprType::Or => {
                let mut acc: Option<Vec<VarId>> = None;
                for a in &b.args {
                    let mut sub = Vec::new();
                    nonnullable(cat, q, a, top, &mut sub);
                    acc = Some(match acc {
                        None => sub,
                        Some(prev) => prev.into_iter().filter(|v| sub.contains(v)).collect(),
                    });
                }
                out.extend(acc.unwrap_or_default());
            }
            BoolExprType::Not => all(&b.args, out),
        },
        Expr::Relabel(r) => nonnullable(cat, q, &r.arg, top, out),
        Expr::CoerceViaIO(r) => nonnullable(cat, q, &r.arg, top, out),
        Expr::ConvertRowtype(r) => nonnullable(cat, q, &r.arg, top, out),
        Expr::ArrayCoerce(r) => nonnullable(cat, q, &r.arg, top, out),
        Expr::Collate(r) => nonnullable(cat, q, &r.arg, top, out),
        Expr::NullTest(n) if top && n.nulltesttype == NullTestType::IsNotNull && !n.argisrow => {
            nonnullable(cat, q, &n.arg, false, out)
        }
        Expr::BooleanTest(b)
            if top
                && matches!(
                    b.booltesttype,
                    BoolTestType::IsTrue | BoolTestType::IsFalse | BoolTestType::IsNotUnknown
                ) =>
        {
            nonnullable(cat, q, &b.arg, false, out)
        }
        _ => {}
    }
}

/// A virtual generated column's Var: its expression (stock expands it
/// first, under a PlaceHolderVar) proves nothing here.
/// ponytail: even a strict expression's.
fn is_virtual(cat: &CatalogSnapshot, q: &Query, v: &VarId) -> bool {
    matches!(&q.rte(v.0).kind, RteKind::Relation { relid, .. }
        if cat.attribute(*relid, v.1).is_some_and(|a| a.attgenerated == b'v'))
}

pub(super) fn nonnullable_of(cat: &CatalogSnapshot, q: &Query, e: Option<&Expr>) -> Vec<VarId> {
    let mut out = Vec::new();
    if let Some(e) = e {
        nonnullable(cat, q, e, true, &mut out);
    }
    out.retain(|v| !is_virtual(cat, q, v));
    out
}

/// `find_nonnullable_rels` (top-level semantics) of an implicit-AND
/// list of quals: the level-0 relations they can't be true for when all
/// of a relation's columns are NULL.
pub(super) fn nonnullable_rels(
    cat: &CatalogSnapshot,
    q: &Query,
    quals: &[Expr],
) -> BTreeSet<usize> {
    (quals.iter())
        .flat_map(|e| nonnullable_of(cat, q, Some(e)))
        .map(|v| v.0)
        .collect()
}

/// `find_forced_null_var`: the Var a top-level `x IS NULL` tests.
fn forced_null_var(e: &Expr) -> Option<VarId> {
    let arg = match e {
        Expr::NullTest(n) if n.nulltesttype == NullTestType::IsNull && !n.argisrow => &n.arg,
        Expr::BooleanTest(b) if b.booltesttype == BoolTestType::IsUnknown => &b.arg,
        _ => return None,
    };
    match &**arg {
        Expr::Var(v) if v.varlevelsup == 0 && v.varattno < PHV_ATTNO => Some((v.varno, v.varattno)),
        _ => None,
    }
}

/// `find_forced_null_vars`.
fn forced_null_vars(cat: &CatalogSnapshot, q: &Query, e: Option<&Expr>, out: &mut Vec<VarId>) {
    match e {
        Some(Expr::Bool(b)) if b.boolop == BoolExprType::And => {
            (b.args.iter()).for_each(|a| forced_null_vars(cat, q, Some(a), out))
        }
        Some(e) => out.extend(forced_null_var(e).filter(|v| !is_virtual(cat, q, v))),
        None => {}
    }
}

/// `reduce_outer_joins` on `q`'s join tree.
pub(super) fn reduce_outer_joins(cat: &CatalogSnapshot, q: &mut Query) {
    fn has_outer(n: &JoinNode) -> bool {
        matches!(n, JoinNode::Join(j) if !matches!(j.jointype, JoinType::Inner | JoinType::Semi | JoinType::Anti)
            || has_outer(&j.larg) || has_outer(&j.rarg))
    }
    if !q.jointree.fromlist.iter().any(has_outer) {
        return;
    }
    let w = q.jointree.quals.as_ref();
    let nonnull: BTreeSet<usize> = nonnullable_of(cat, q, w).iter().map(|v| v.0).collect();
    let mut forced = Vec::new();
    forced_null_vars(cat, q, w, &mut forced);
    let mut anti = BTreeSet::new();
    let mut fromlist = std::mem::take(&mut q.jointree.fromlist);
    let mut before = Vec::new();
    fromlist.iter().for_each(|n| jointypes(n, &mut before));
    for n in &mut fromlist {
        pass2(cat, q, n, &nonnull, &forced, &mut anti);
    }
    // the reduced joins null nothing now (a FULL join made one-sided
    // still nulls its other side)
    let mut after = Vec::new();
    fromlist.iter().for_each(|n| jointypes(n, &mut after));
    let reduced: Vec<_> = (before.into_iter().zip(after))
        .filter(|(b, a)| b.1 != a.1 && a.1 != JoinType::Anti)
        .map(|(b, a)| (b.0, a.2))
        .collect();
    if !anti.is_empty() {
        for n in &mut fromlist {
            strip_redundant(n);
        }
        q.jointree.quals = strip_quals(q.jointree.quals.take(), &anti);
    }
    q.jointree.fromlist = fromlist;
    for (rti, still) in reduced {
        crate::nodes::nullingrels::remove_nulling(q, &BTreeSet::from([rti]), &still);
    }
    // matches initsplan.c restriction_is_always_true: `x IS NOT NULL` of a
    // NOT NULL column no outer join nulls any more
    fn on_quals(cat: &CatalogSnapshot, q: &Query, n: &mut JoinNode) {
        let JoinNode::Join(j) = n else { return };
        on_quals(cat, q, &mut j.larg);
        on_quals(cat, q, &mut j.rarg);
        let mut nulled = BTreeSet::new();
        super::nullable(&j.larg, &mut nulled);
        super::nullable(&j.rarg, &mut nulled);
        j.quals = drop_true_nulltests(cat, q, &nulled, j.quals.take());
    }
    let mut fromlist = std::mem::take(&mut q.jointree.fromlist);
    let mut nulled = BTreeSet::new();
    for n in &mut fromlist {
        on_quals(cat, q, n);
        super::nullable(n, &mut nulled);
    }
    let w = q.jointree.quals.take();
    q.jointree.quals = drop_true_nulltests(cat, q, &nulled, w);
    q.jointree.fromlist = fromlist;
}

/// Each join's rtindex, type, and the relations of its nullable side
/// (FULL: none).
fn jointypes(n: &JoinNode, out: &mut Vec<(usize, JoinType, BTreeSet<usize>)>) {
    if let JoinNode::Join(j) = n {
        jointypes(&j.larg, out);
        jointypes(&j.rarg, out);
        let mut side = BTreeSet::new();
        match j.jointype {
            JoinType::Left => rels_of(&j.rarg, &mut side),
            JoinType::Right => rels_of(&j.larg, &mut side),
            _ => {}
        }
        out.push((j.rtindex, j.jointype, side));
    }
}

/// A NOT NULL column (or a system column) of a table without inheritance
/// children, not nulled by an outer join (`nulled`).
fn notnull_col(cat: &CatalogSnapshot, q: &Query, nulled: &BTreeSet<usize>, v: &VarId) -> bool {
    !nulled.contains(&v.0)
        && (v.1 < 0
            || matches!(&q.rte(v.0).kind, RteKind::Relation { relid, inh, relkind }
                if !(*inh && *relkind != b'p'
                    && cat.rel(*relid).is_some_and(|c| c.relhassubclass))
                    && cat.attribute(*relid, v.1).is_some_and(|a| cat.att_not_null_valid(a))))
}

fn drop_true_nulltests(
    cat: &CatalogSnapshot,
    q: &Query,
    nulled: &BTreeSet<usize>,
    quals: Option<Expr>,
) -> Option<Expr> {
    let mut cs = Vec::new();
    super::conjuncts(quals?, &mut cs);
    cs.retain(|c| {
        !matches!(c, Expr::NullTest(n)
            if n.nulltesttype == NullTestType::IsNotNull && !n.argisrow
                && matches!(&*n.arg, Expr::Var(v) if v.varlevelsup == 0 && v.varattno != 0
                    && notnull_col(cat, q, nulled, &(v.varno, v.varattno))))
    });
    (!cs.is_empty()).then(|| super::sublinks::and_of(cs))
}

/// matches prepjointree.c `remove_redundant_nullability_quals`: an
/// `x IS NULL` above an anti join on a Var of its nullable side is true
/// (and, kept, would filter that side's scan); returns the nullable
/// relations of the anti joins in `n`.
fn strip_redundant(n: &mut JoinNode) -> BTreeSet<usize> {
    let JoinNode::Join(j) = n else {
        return BTreeSet::new();
    };
    let mut below = strip_redundant(&mut j.larg);
    below.extend(strip_redundant(&mut j.rarg));
    if !below.is_empty() {
        j.quals = strip_quals(j.quals.take(), &below);
    }
    if j.jointype == JoinType::Anti {
        rels_of(&j.rarg, &mut below);
    }
    below
}

/// `strip_redundant_nullability_quals`.
fn strip_quals(quals: Option<Expr>, anti: &BTreeSet<usize>) -> Option<Expr> {
    let mut cs = Vec::new();
    super::conjuncts(quals?, &mut cs);
    cs.retain(|c| !forced_null_var(c).is_some_and(|v| anti.contains(&v.0)));
    match cs.len() {
        0 => None,
        1 => cs.pop(),
        _ => Some(Expr::Bool(BoolExpr {
            boolop: BoolExprType::And,
            args: cs,
            location: Loc(-1),
        })),
    }
}

/// `reduce_outer_joins_pass2`; `anti` collects the nullable relations of
/// the joins made anti joins.
fn pass2(
    cat: &CatalogSnapshot,
    q: &Query,
    n: &mut JoinNode,
    nonnull: &BTreeSet<usize>,
    forced: &[VarId],
    anti: &mut BTreeSet<usize>,
) {
    let JoinNode::Join(j) = n else { return };
    let (mut l, mut r) = (BTreeSet::new(), BTreeSet::new());
    rels_of(&j.larg, &mut l);
    rels_of(&j.rarg, &mut r);
    let (nl, nr) = (!nonnull.is_disjoint(&l), !nonnull.is_disjoint(&r));
    let mut jt = match j.jointype {
        JoinType::Left if nr => JoinType::Inner,
        JoinType::Right if nl => JoinType::Inner,
        JoinType::Full if nl && nr => JoinType::Inner,
        JoinType::Full if nl => JoinType::Left,
        JoinType::Full if nr => JoinType::Right,
        jt => jt,
    };
    if jt == JoinType::Left && !forced.is_empty() {
        let nnv = nonnullable_of(cat, q, j.quals.as_ref());
        let mut nested = BTreeSet::new();
        super::nullable(&j.rarg, &mut nested);
        // has_notnull_forced_var: a NOT NULL column (or a system column)
        // of a table on the nullable side
        if forced
            .iter()
            .any(|v| r.contains(&v.0) && (nnv.contains(v) || notnull_col(cat, q, &nested, v)))
        {
            jt = JoinType::Anti;
            anti.extend(r.iter().copied());
        }
    }
    j.jointype = jt;
    let local = || -> (BTreeSet<usize>, Vec<VarId>) {
        if jt == JoinType::Full {
            return (BTreeSet::new(), Vec::new());
        }
        let mut nn: BTreeSet<usize> = (nonnullable_of(cat, q, j.quals.as_ref()).iter())
            .map(|v| v.0)
            .collect();
        let mut fv = Vec::new();
        forced_null_vars(cat, q, j.quals.as_ref(), &mut fv);
        if jt == JoinType::Inner {
            nn.extend(nonnull.iter().copied());
            fv.extend_from_slice(forced);
        }
        (nn, fv)
    };
    let (lnn, lfv) = local();
    let (left_nn, left_fv) = match jt {
        JoinType::Inner => (lnn.clone(), lfv.clone()),
        JoinType::Full => (BTreeSet::new(), Vec::new()),
        // LEFT or ANTI (a RIGHT join's left side is its nullable side)
        JoinType::Right => (lnn.clone(), lfv.clone()),
        _ => (nonnull.clone(), forced.to_vec()),
    };
    let (right_nn, right_fv) = match jt {
        JoinType::Full => (BTreeSet::new(), Vec::new()),
        JoinType::Right => (nonnull.clone(), forced.to_vec()),
        _ => (lnn, lfv),
    };
    pass2(cat, q, &mut j.larg, &left_nn, &left_fv, anti);
    pass2(cat, q, &mut j.rarg, &right_nn, &right_fv, anti);
}
