//! Quals on the outputs of a subquery with window functions
//! (src/backend/optimizer/path/allpaths.c): one reading only columns in
//! every window's PARTITION BY goes into the subquery's WHERE (it keeps or
//! drops whole partitions); one comparing a monotonic window function
//! with a constant becomes that WindowAgg's run condition
//! (`find_window_run_conditions`, the prosupport functions'
//! `SupportRequestWFuncMonotonic` answers).

use super::*;
use parser::ast::{
    FRAMEOPTION_END_UNBOUNDED_FOLLOWING, FRAMEOPTION_EXCLUDE_CURRENT_ROW,
    FRAMEOPTION_EXCLUDE_GROUP, FRAMEOPTION_EXCLUDE_TIES, FRAMEOPTION_RANGE,
    FRAMEOPTION_START_UNBOUNDED_PRECEDING,
};

/// `WindowFuncRunCondition`: `wfunc op arg` (or `arg op wfunc`).
#[derive(Clone, Debug)]
pub(super) struct RunCond {
    pub opno: Oid,
    pub inputcollid: Oid,
    pub wfunc_left: bool,
    pub arg: Expr,
}

/// What `qual_is_pushdown_safe` says of a qual.
#[derive(PartialEq)]
pub(super) enum Pushdown {
    Safe,
    /// Only usable as a window run condition.
    RunCond,
    Unsafe,
}

const MONOTONIC_INCREASING: u8 = 1;
const MONOTONIC_DECREASING: u8 = 2;
const MONOTONIC_BOTH: u8 = 3;
/// `F_COUNT_`: count(*).
const F_COUNT_STAR: Oid = 2803;
const BT_LT: i16 = 1;
const BT_LE: i16 = 2;
const BT_EQ: i16 = 3;
const BT_GE: i16 = 4;
const BT_GT: i16 = 5;

/// `subquery_column_grouping_eqop` for windows (`targetIsInAllPartitionLists`):
/// the equality operator of `t` in every window's PARTITION BY, or 0.
pub(super) fn partition_eqop(sub: &Query, t: &TargetEntry) -> Oid {
    if t.ressortgroupref == 0 || sub.window_clause.is_empty() {
        return 0;
    }
    let mut eqop = 0;
    for wc in &sub.window_clause {
        match (wc.partition_clause.iter()).find(|sc| sc.tle_sort_group_ref == t.ressortgroupref) {
            Some(sc) => eqop = sc.eqop,
            None => return 0,
        }
    }
    eqop
}

/// `op_is_safe_index_member`: `opno` is in a btree or hash opfamily.
fn safe_index_member(cat: &CatalogSnapshot, opno: Oid) -> bool {
    cat.amops_of(opno)
        .any(|a| a.amopmethod == BTREE_AM_OID || a.amopmethod == HASH_AM_OID)
}

/// `equality_ops_are_compatible`: both in one btree or hash opfamily.
pub(super) fn equality_compatible(cat: &CatalogSnapshot, a: Oid, b: Oid) -> bool {
    a == b
        || cat.amops_of(a).any(|x| {
            (x.amopmethod == BTREE_AM_OID || x.amopmethod == HASH_AM_OID)
                && cat.amops_of(b).any(|y| y.amopfamily == x.amopfamily)
        })
}

pub(super) fn nondeterministic(cat: &CatalogSnapshot, coll: Oid) -> bool {
    coll != 0 && cat.collation(coll).is_some_and(|c| !c.collisdeterministic)
}

/// `expression_has_grouping_conflict` (clauses.c): whether `e` could tell
/// apart values the grouping (`eqop_of` of a Var, 0 if it isn't grouped)
/// treats as equal. A simple CASE over a Var compares it in each WHEN.
pub(super) fn grouping_conflict(
    cat: &CatalogSnapshot,
    e: &Expr,
    eqop_of: &dyn Fn(&Var) -> Oid,
) -> bool {
    walk(cat, e, eqop_of, None)
}

// matches src/backend/optimizer/util/clauses.c grouping_conflict_walker
fn walk(
    cat: &CatalogSnapshot,
    e: &Expr,
    eqop_of: &dyn Fn(&Var) -> Oid,
    case_var: Option<&Var>,
) -> bool {
    // grouping_check_operand
    let operand = |arg: &Expr, opno: Oid, collid: Oid| -> bool {
        let v = match cost::strip(arg) {
            Expr::Var(v) => Some(v),
            Expr::CaseTest(_) => case_var,
            _ => None,
        };
        match v {
            Some(v) => {
                let eq = eqop_of(v);
                eq != 0
                    && (!equality_compatible(cat, opno, eq)
                        || (nondeterministic(cat, v.varcollid) && collid != v.varcollid))
            }
            None => walk(cat, arg, eqop_of, case_var),
        }
    };
    match e {
        Expr::Var(v) => eqop_of(v) != 0 && nondeterministic(cat, v.varcollid),
        Expr::CaseTest(_) => {
            case_var.is_some_and(|v| eqop_of(v) != 0 && nondeterministic(cat, v.varcollid))
        }
        Expr::Op(o) if o.kind == OpKind::Op && safe_index_member(cat, o.opno) => {
            o.args.iter().any(|a| operand(a, o.opno, o.inputcollid))
        }
        Expr::ScalarArrayOp(o) if safe_index_member(cat, o.opno) => {
            o.args.iter().any(|a| operand(a, o.opno, o.inputcollid))
        }
        Expr::RowCompare(r) => (r.largs.iter().zip(&r.rargs))
            .zip(r.opnos.iter().zip(&r.inputcollids))
            .any(|((l, rr), (&op, &coll))| operand(l, op, coll) || operand(rr, op, coll)),
        Expr::ArrayCoerce(a) => {
            walk(cat, &a.arg, eqop_of, case_var) || walk(cat, &a.elemexpr, eqop_of, None)
        }
        // (the CaseTestExpr in coercion is the JSON result)
        Expr::JsonConstructor(j) => {
            (j.args.iter().chain(&j.func)).any(|e| walk(cat, e, eqop_of, case_var))
                || j.coercion
                    .as_ref()
                    .is_some_and(|e| walk(cat, e, eqop_of, None))
        }
        Expr::Case(c) if c.arg.is_some() => {
            let arg = cost::strip(c.arg.as_deref().expect("simple CASE"));
            let cv = match arg {
                Expr::Var(v) => Some(v),
                _ if walk(cat, arg, eqop_of, case_var) => return true,
                _ => None,
            };
            c.args.iter().any(|w| walk(cat, &w.expr, eqop_of, cv))
                || c.args
                    .iter()
                    .any(|w| walk(cat, &w.result, eqop_of, case_var))
                || walk(cat, &c.defresult, eqop_of, case_var)
        }
        _ => e
            .children()
            .into_iter()
            .any(|c| walk(cat, c, eqop_of, case_var)),
    }
}

/// `check_and_push_window_quals`: if `c` (over subquery `sub`'s outputs)
/// can be a run condition, add it to `out` (with the window function's
/// output column). Whether `c` must still be checked above.
pub(super) fn check_and_push_window_quals(
    cat: &CatalogSnapshot,
    sub: &Query,
    c: &Expr,
    out: &mut Vec<(usize, RunCond)>,
) -> bool {
    let Expr::Op(o) = c else { return true };
    // only strict operators: a pass-through WindowAgg's NULLs fail them
    if o.kind != OpKind::Op
        || o.args.len() != 2
        || !cat.proc(o.opfuncid).is_some_and(|p| p.proisstrict)
    {
        return true;
    }
    for (i, wfunc_left) in [(0, true), (1, false)] {
        if let Expr::Var(v) = &o.args[i]
            && v.varattno > 0
            && let Some(t) = sub.target_list.get(v.varattno as usize - 1)
            && let Some(keep) = find_window_run_conditions(cat, sub, t, o, wfunc_left, out)
        {
            return keep;
        }
    }
    true
}

/// `find_window_run_conditions`: `o` with the window function of `t` on
/// one side and a pseudo-constant on the other as a run condition, if the
/// function is monotonic the right way. Whether `o` must be kept too.
fn find_window_run_conditions(
    cat: &CatalogSnapshot,
    sub: &Query,
    t: &TargetEntry,
    o: &OpExpr,
    wfunc_left: bool,
    out: &mut Vec<(usize, RunCond)>,
) -> Option<bool> {
    let Expr::WindowFunc(w) = cost::strip(&t.expr) else {
        return None;
    };
    // contain_subplans (a SubLink counts)
    if has_subplan(&t.expr) || has_sublink(&t.expr) {
        return None;
    }
    let support = cat.proc(w.winfnoid)?.prosupport;
    if support == 0 {
        return None;
    }
    let other = &o.args[if wfunc_left { 1 } else { 0 }];
    if !cost::is_pseudo_constant(cat, other) {
        return None;
    }
    let wc = sub.window_clause.iter().find(|x| x.winref == w.winref)?;
    let mono = monotonic(cat, support, w, wc);
    if mono == 0 {
        return None;
    }
    // get_op_index_interpretation: the first btree reading of the operator
    let a = cat
        .amops_of(o.opno)
        .find(|a| a.amopmethod == BTREE_AM_OID)?;
    let (runop, keep) = match a.amopstrategy {
        BT_LT | BT_LE
            if (wfunc_left && mono & MONOTONIC_INCREASING != 0)
                || (!wfunc_left && mono & MONOTONIC_DECREASING != 0) =>
        {
            (o.opno, false)
        }
        BT_GT | BT_GE
            if (wfunc_left && mono & MONOTONIC_DECREASING != 0)
                || (!wfunc_left && mono & MONOTONIC_INCREASING != 0) =>
        {
            (o.opno, false)
        }
        BT_EQ if mono & MONOTONIC_BOTH == MONOTONIC_BOTH => (o.opno, false),
        BT_EQ => {
            // keep the rows up to the value: <= for increasing, >= else
            let strategy = if (mono & MONOTONIC_INCREASING != 0) == wfunc_left {
                BT_LE
            } else {
                BT_GE
            };
            let op = cat.amop(a.amopfamily, a.amoplefttype, a.amoprighttype, strategy)?;
            (op.amopopr, true)
        }
        _ => return None,
    };
    out.push((
        t.resno as usize,
        RunCond {
            opno: runop,
            inputcollid: o.inputcollid,
            wfunc_left,
            arg: other.clone(),
        },
    ));
    Some(keep)
}

/// `SupportRequestWFuncMonotonic` of window function `w` (support function
/// `support`) over window `wc`: windowfuncs.c's `window_*_support` and
/// int8.c `int8inc_support`.
fn monotonic(cat: &CatalogSnapshot, support: Oid, w: &WindowFunc, wc: &WindowClause) -> u8 {
    let Some(p) = cat.proc(support) else { return 0 };
    match p.prosrc.as_str() {
        // row_number, rank, dense_rank, percent_rank, cume_dist, ntile
        s if s.starts_with("window_") && s.ends_with("_support") => MONOTONIC_INCREASING,
        "int8inc_support" => {
            let opts = wc.frame_options;
            let exclusion = FRAMEOPTION_EXCLUDE_CURRENT_ROW
                | FRAMEOPTION_EXCLUDE_GROUP
                | FRAMEOPTION_EXCLUDE_TIES;
            // excluding the current row only takes one off count(*)
            if opts & exclusion != 0
                && (opts & FRAMEOPTION_EXCLUDE_CURRENT_ROW == 0
                    || w.winfnoid != F_COUNT_STAR
                    || w.aggfilter.is_some())
            {
                return 0;
            }
            if wc.order_clause.is_empty() && opts & FRAMEOPTION_RANGE != 0 {
                return MONOTONIC_BOTH;
            }
            let mut m = 0;
            if opts & FRAMEOPTION_START_UNBOUNDED_PRECEDING != 0 {
                m |= MONOTONIC_INCREASING;
            }
            if opts & FRAMEOPTION_END_UNBOUNDED_FOLLOWING != 0 {
                m |= MONOTONIC_DECREASING;
            }
            m
        }
        _ => 0,
    }
}
