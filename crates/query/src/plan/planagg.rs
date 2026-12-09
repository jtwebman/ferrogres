//! MIN/MAX aggregates through an index: src/backend/optimizer/plan/planagg.c.
//!
//! When every aggregate of a query over one table is a MIN or MAX, each
//! becomes an InitPlan `(SELECT target FROM ... WHERE target IS NOT NULL
//! AND quals ORDER BY target LIMIT 1)` and a one-row `Result` reads them
//! (`MinMaxAggPath`). It only pays when the subquery's order comes from an
//! index (no Sort), so otherwise nothing changes.

use super::*;
use parser::ast::NullTestType;

/// What `preprocess_minmax_aggregates` found: each distinct aggregate with
/// the InitPlan (an EXPR [`SubPlan`]) computing it.
pub(super) type MinMax = Vec<(Aggref, Expr)>;

/// The prefix of the InitPlans' names (EXPLAIN tells a `Result` made here
/// by it: "Replaces: MinMaxAggregate").
pub(crate) const PLAN_NAME: &str = "minmax";

const BT_EQUAL: i16 = 3;
const BT_GREATER: i16 = 5;

/// `preprocess_minmax_aggregates`, on the preprocessed query `q` (before
/// inheritance expansion).
pub(super) fn preprocess_minmax_aggregates(g: &mut Glob, q: &Query) -> Result<Option<MinMax>> {
    if g.env.is_none()
        || q.command_type != CmdType::Select
        || !q.has_aggs
        || !q.group_clause.is_empty()
        || q.grouping_sets.len() > 1
        || q.has_window_funcs
        || !q.cte_list.is_empty()
        || q.set_operations.is_some()
        || !q.row_marks.is_empty()
    {
        return Ok(None);
    }
    // exactly one table, or a UNION ALL appendrel (of tables)
    let [JoinNode::Rel(rti)] = q.jointree.fromlist.as_slice() else {
        return Ok(None);
    };
    let rte = q.rte(*rti);
    let ok = match &rte.kind {
        RteKind::Relation { .. } => true,
        RteKind::Subquery(sq) => {
            // ponytail: not with subquery members
            !rte.security_barrier
                && super::pullup::union_all_leaves(g.cat, sq).is_some_and(|ls| {
                    (ls.iter()).all(|l| matches!(l.rte.kind, RteKind::Relation { .. }))
                })
        }
        _ => false,
    };
    if !ok {
        return Ok(None);
    }
    // ponytail: stock also copes with initplans in the quals; here any
    // subplan left in the query keeps the plain aggregate.
    let mut sub = false;
    for e in q
        .target_list
        .iter()
        .map(|t| &t.expr)
        .chain(&q.having_qual)
        .chain(&q.jointree.quals)
    {
        walk_expr(e, 0, &mut |n, _| {
            sub |= matches!(n, Expr::SubPlan(_) | Expr::SubLink(_));
            !sub
        });
    }
    if sub {
        return Ok(None);
    }
    let Some(aggs) = can_minmax_aggs(g.cat, q) else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for (agg, sortop) in aggs {
        let Some((fam, typ, strategy)) = crate::analyze::ordering_op_properties(g.cat, sortop)
        else {
            return Ok(None);
        };
        let reverse = strategy == BT_GREATER;
        let Some(eqop) = g.cat.amop(fam, typ, typ, BT_EQUAL) else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "could not find equality operator for ordering operator %u", sortop
            ));
        };
        let eqop = eqop.amopopr;
        let mut sp = None;
        for nulls_first in [reverse, !reverse] {
            sp = build_minmax_path(g, q, &agg, eqop, sortop, nulls_first)?;
            if sp.is_some() {
                break;
            }
        }
        // no indexable path for this aggregate: no point doing just some
        let Some(sp) = sp else { return Ok(None) };
        out.push((agg, sp));
    }
    Ok(Some(out))
}

/// `can_minmax_aggs`: the distinct aggregates of `q` with their sort
/// operators, if all are MIN/MAX-like.
fn can_minmax_aggs(cat: &CatalogSnapshot, q: &Query) -> Option<Vec<(Aggref, Oid)>> {
    let mut aggs: Vec<Aggref> = Vec::new();
    for e in q.target_list.iter().map(|t| &t.expr).chain(&q.having_qual) {
        walk_expr(e, 0, &mut |n, _| {
            if let Expr::Aggref(a) = n {
                if !aggs.contains(a) {
                    aggs.push((**a).clone());
                }
                return false;
            }
            true
        });
    }
    let mut out = Vec::new();
    for a in aggs {
        if a.agglevelsup != 0
            || a.args.len() != 1
            || !a.aggorder.is_empty()
            || a.aggfilter.is_some()
        {
            return None;
        }
        let sortop = fetch_agg_sort_op(cat, a.aggfnoid);
        let target = &a.args[0].expr;
        if sortop == 0
            || cost::func_volatility(cat, target, b's')
            || cat.typ(target.typ()).is_some_and(|t| t.typtype == b'c')
            || target.typ() == 2249
        // RECORD
        {
            return None;
        }
        out.push((a, sortop));
    }
    Some(out)
}

/// `fetch_agg_sort_op`: the aggregate's `aggsortop`, if its one input
/// type is its result type.
fn fetch_agg_sort_op(cat: &CatalogSnapshot, aggfnoid: Oid) -> Oid {
    let Some(ag) = cat.aggregate(aggfnoid) else {
        return 0;
    };
    match cat.proc(aggfnoid) {
        Some(p) if p.proargtypes.len() == 1 && p.proargtypes[0] == p.prorettype => ag.aggsortop,
        _ => 0,
    }
}

/// `build_minmax_path`: plan `(SELECT target FROM ... WHERE target IS NOT
/// NULL AND quals ORDER BY target LIMIT 1)` as a level below; the InitPlan
/// if its order needs no Sort.
fn build_minmax_path(
    g: &mut Glob,
    q: &Query,
    agg: &Aggref,
    eqop: Oid,
    sortop: Oid,
    nulls_first: bool,
) -> Result<Option<Expr>> {
    let plan_name = g.choose_plan_name(PLAN_NAME, true);
    let target = agg.args[0].expr.clone();
    let mut sq = q.clone();
    sq.target_list = vec![TargetEntry {
        expr: target.clone(),
        resno: 1,
        resname: Some("agg_target".into()),
        ressortgroupref: 1,
        resorigtbl: 0,
        resorigcol: 0,
        resjunk: false,
    }];
    sq.having_qual = None;
    sq.distinct_clause.clear();
    sq.has_distinct_on = false;
    sq.has_aggs = false;
    sq.grouping_sets.clear();
    let ntest = Expr::NullTest(NullTest {
        arg: Box::new(target.clone()),
        nulltesttype: NullTestType::IsNotNull,
        argisrow: false,
        location: Loc(-1),
    });
    let mut quals = Vec::new();
    if let Some(w) = sq.jointree.quals.take() {
        conjuncts(w, &mut quals);
    }
    // restriction_is_always_true: a non-null constant needs no test
    let non_null = matches!(cost::strip(&target), Expr::Const(c) if c.value.is_some());
    if !quals.contains(&ntest) && !non_null {
        quals.insert(0, ntest);
    }
    sq.jointree.quals = match quals.len() {
        1 => quals.pop(),
        _ => Some(Expr::Bool(BoolExpr {
            boolop: BoolExprType::And,
            args: quals,
            location: Loc(-1),
        })),
    };
    // ordering by a constant is no ordering (a redundant pathkey upstream)
    sq.sort_clause = if matches!(cost::strip(&target), Expr::Const(_)) {
        Vec::new()
    } else {
        vec![SortGroupClause {
            tle_sort_group_ref: 1,
            eqop,
            sortop,
            nulls_first,
        }]
    };
    sq.limit_offset = None;
    sq.limit_with_ties = false;
    sq.limit_count = Some(Expr::Const(Const {
        consttype: types::typoid::INT8,
        consttypmod: -1,
        constcollid: 0,
        constlen: 8,
        value: Some(types::Datum::from_i64(1)),
        location: Loc(-1),
    }));
    let ctes_start = g.ctes.len();
    // (an alternative to the query's own plan)
    g.next_alternative = Some(g.plan_name().map(str::to_string));
    let (plan, pp, level) = plan_child(g, &sq)?;
    // get_cheapest_fractional_path_for_pathkeys: only a presorted path
    let presorted = match &plan {
        Plan::Limit { child, .. } => !matches!(**child, Plan::Sort { .. }),
        _ => false,
    };
    if !presorted || !pp.is_empty() {
        return Ok(None);
    }
    g.nsubplans += 1;
    let id = g.new_param();
    let disabled = advice_disabled(g, &plan, level);
    Ok(Some(Expr::SubPlan(Box::new(SubPlan {
        sub_link_type: SubLinkType::Expr,
        testexpr: None,
        param_ids: vec![id],
        out_col: 0,
        plan: std::sync::Arc::new(plan),
        par_params: Vec::new(),
        args: Vec::new(),
        ctes: ctes_start..g.ctes.len(),
        first_col_type: target.typ(),
        plan_name,
        plan_id: g.nsubplans,
        level,
        typ: agg.aggtype,
        typmod: target.typmod(),
        collid: agg.aggcollid,
        use_hash_table: false,
        unknown_eq_false: false,
        cost: Default::default(),
        alt: None,
        disabled,
    }))))
}

/// The aggregates of `e` replaced by their InitPlans.
pub(super) fn replace_aggs(e: &Expr, mm: &MinMax) -> Expr {
    if let Expr::Aggref(a) = e
        && let Some((_, sp)) = mm.iter().find(|(x, _)| x == &**a)
    {
        return sp.clone();
    }
    let mut out = e.clone();
    for c in out.children_mut() {
        *c = replace_aggs(c, mm);
    }
    out
}
