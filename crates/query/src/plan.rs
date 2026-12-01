//! The planner, trivially: one fixed plan shape per query (the optimizer
//! directory upstream, `planner.c`/`createplan.c`/`setrefs.c`).
//!
//! FROM items become a left-deep tree of nested loops in FROM order; a WHERE
//! conjunct that names one relation (not on the nullable side of an outer
//! join) is pushed into that scan; the rest filters the top. Then a
//! projection (`Result`) computing the target list, `Sort`, `Limit`.
//!
//! A grouped query (aggregates, GROUP BY or HAVING) puts an `Agg` under
//! that projection: a `Result` computing the group keys and the columns
//! above need, sorted on the keys if there are any, then `Agg`; the
//! projection reads the keys and aggregates from it (setrefs.c's job) and
//! filters by HAVING.
//!
//! ponytail: grouping is always sorted. Stock often hashes (HashAgg) and
//! then returns groups in hash order; that choice needs the cost model, so
//! without ORDER BY our group order can differ from stock's.
//!
//! ponytail: no costs, no join order search, no hash/merge joins, no
//! indexes, no constant folding. Upstream's cost model goes here (EXPLAIN
//! needs it); keep `Plan` free of executor state so costs can be added as
//! fields.

use crate::analyze::BTREE_AM_OID;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::{BoolExprType, JoinType};
use std::collections::{BTreeSet, HashMap};

const BTORDER_PROC: i16 = 1;

struct Planner<'a> {
    cat: &'a CatalogSnapshot,
    q: &'a Query,
    /// Attnums used per relation rtindex.
    needed: HashMap<usize, BTreeSet<i16>>,
    /// WHERE conjuncts pushed into each base relation's scan.
    pushed: HashMap<usize, Vec<Expr>>,
}

/// Split an AND tree into its conjuncts (`make_ands_implicit`).
fn conjuncts(e: Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::Bool(b) if b.boolop == BoolExprType::And => {
            for a in b.args {
                conjuncts(a, out);
            }
        }
        e => out.push(e),
    }
}

/// The base relations under a join tree node.
fn rels_of(n: &JoinNode, out: &mut BTreeSet<usize>) {
    match n {
        JoinNode::Rel(r) => {
            out.insert(*r);
        }
        JoinNode::Join(j) => {
            rels_of(&j.larg, out);
            rels_of(&j.rarg, out);
        }
    }
}

/// Relations on the nullable side of some outer join.
fn nullable(n: &JoinNode, out: &mut BTreeSet<usize>) {
    if let JoinNode::Join(j) = n {
        nullable(&j.larg, out);
        nullable(&j.rarg, out);
        if matches!(j.jointype, JoinType::Right | JoinType::Full) {
            rels_of(&j.larg, out);
        }
        if matches!(j.jointype, JoinType::Left | JoinType::Full) {
            rels_of(&j.rarg, out);
        }
    }
}

/// Plan an analyzed query.
pub fn plan(cat: &CatalogSnapshot, q: &Query) -> Result<Plan> {
    let mut p = Planner {
        cat,
        q,
        needed: HashMap::new(),
        pushed: HashMap::new(),
    };
    p.collect_needed();

    let mut top_quals = Vec::new();
    if let Some(w) = q.jointree.quals.clone() {
        let mut cs = Vec::new();
        conjuncts(w, &mut cs);
        let mut nulls = BTreeSet::new();
        for n in &q.jointree.fromlist {
            nullable(n, &mut nulls);
        }
        for c in cs {
            let rels: BTreeSet<usize> = c.vars().iter().map(|v| v.varno).collect();
            match rels.iter().next() {
                Some(&r) if rels.len() == 1 && !nulls.contains(&r) => {
                    p.pushed.entry(r).or_default().push(c)
                }
                _ => top_quals.push(c),
            }
        }
    }

    let mut child: Option<Plan> = None;
    for n in &q.jointree.fromlist {
        // A function reading earlier FROM items (LATERAL) runs per row of
        // the join so far.
        if let JoinNode::Rel(rti) = n
            && let RteKind::Function { functions, .. } = &q.rte(*rti).kind
            && functions
                .iter()
                .any(|f| f.funcexpr.vars().iter().any(|v| v.varno != *rti))
        {
            let RteKind::Function {
                functions,
                ordinality,
            } = q.rte(*rti).kind.clone()
            else {
                unreachable!()
            };
            child = Some(Plan::FunctionScan {
                scanrelid: *rti,
                functions,
                ordinality,
                qual: p.pushed.remove(rti).unwrap_or_default(),
                child: child.map(Box::new),
            });
            continue;
        }
        let sub = p.join_node(n)?;
        child = Some(match child {
            None => sub,
            Some(outer) => Plan::NestLoop {
                jointype: JoinType::Inner,
                outer: Box::new(outer),
                inner: Box::new(sub),
                joinqual: Vec::new(),
                qual: Vec::new(),
            },
        });
    }
    let plan = if q.has_aggs || !q.group_clause.is_empty() || q.having_qual.is_some() {
        p.agg(child, top_quals)?
    } else {
        Plan::Result {
            tlist: q.target_list.iter().map(|t| t.expr.clone()).collect(),
            qual: top_quals,
            child: child.map(Box::new),
        }
    };

    let mut plan = project_set(cat, plan)?;

    if !q.sort_clause.is_empty() {
        let mut keys = Vec::new();
        for sc in &q.sort_clause {
            keys.push(sort_key(cat, sc, sort_group_col(&q.target_list, sc))?);
        }
        plan = Plan::Sort {
            keys,
            child: Box::new(plan),
        };
    }
    if q.limit_offset.is_some() || q.limit_count.is_some() {
        plan = Plan::Limit {
            offset: q.limit_offset.clone(),
            count: q.limit_count.clone(),
            child: Box::new(plan),
        };
    }
    if q.command_type != CmdType::Select {
        let RteKind::Relation { relid, .. } = q.rte(q.result_relation).kind else {
            unreachable!()
        };
        plan = Plan::ModifyTable {
            operation: q.command_type,
            relid,
            rti: q.result_relation,
            attnums: q.target_list.iter().map(|t| t.resno).collect(),
            returning: q.returning_list.iter().map(|t| t.expr.clone()).collect(),
            child: Box::new(plan),
        };
    }
    Ok(plan)
}

/// Whether `e` calls a set-returning function.
fn has_srf(e: &Expr) -> bool {
    matches!(e, Expr::Func(f) if f.funcretset) || e.children().into_iter().any(has_srf)
}

/// The set-returning calls in `e` that have none in their arguments.
fn bottom_srfs<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    match e {
        Expr::Func(f) if f.funcretset && !f.args.iter().any(has_srf) => {
            if !out.contains(&e) {
                out.push(e);
            }
        }
        _ => e.children().into_iter().for_each(|c| bottom_srfs(c, out)),
    }
}

/// Replace the calls in `srfs` with Vars `(varno, i + 1)`.
fn replace_srfs(e: &mut Expr, srfs: &[Expr], varno: usize) {
    if let Some(i) = srfs.iter().position(|s| s == e) {
        *e = crate::analyze::var(varno, i as i16 + 1, e.typ(), e.typmod(), e.collation());
        return;
    }
    for c in e.children_mut() {
        replace_srfs(c, srfs, varno);
    }
}

/// Split set-returning functions out of a projection into `ProjectSet`s
/// under it, one level per nesting depth (`split_pathtarget_at_srfs`): the
/// first level runs the calls whose arguments have none, the next the
/// calls over those, and so on; the projection reads their results. The
/// projection's qual (WHERE or HAVING) filters the lowest level's input.
fn project_set(cat: &CatalogSnapshot, plan: Plan) -> Result<Plan> {
    let Plan::Result {
        mut tlist,
        qual,
        mut child,
    } = plan
    else {
        unreachable!()
    };
    if !tlist.iter().any(has_srf) {
        return Ok(Plan::Result { tlist, qual, child });
    }
    let mut qual = Some(qual);
    let mut varno = PROJSET_VARNO;
    loop {
        let mut found = Vec::new();
        for e in &tlist {
            bottom_srfs(e, &mut found);
        }
        if found.is_empty() {
            break;
        }
        let srfs: Vec<Expr> = found.into_iter().cloned().collect();
        if srfs.iter().any(|e| {
            e.typ() == catalog::pseudo::RECORD || cat.typ(e.typ()).is_some_and(|t| t.typrelid != 0)
        }) {
            return Err(crate::analyze::not_supported(
                "set-returning functions returning rows in the target list",
            ));
        }
        for e in tlist.iter_mut() {
            replace_srfs(e, &srfs, varno);
        }
        child = Some(Box::new(Plan::ProjectSet {
            srfs,
            varno,
            qual: qual.take().unwrap_or_default(),
            child,
        }));
        varno -= 1;
    }
    Ok(Plan::Result {
        tlist,
        qual: Vec::new(),
        child,
    })
}

/// The target list position of a sort or group clause's expression.
pub(crate) fn sort_group_col(tlist: &[TargetEntry], sc: &SortGroupClause) -> usize {
    tlist
        .iter()
        .position(|t| t.ressortgroupref == sc.tle_sort_group_ref)
        .unwrap()
}

/// Sort input column `col` by `sc`'s ordering operator, through its btree
/// comparison function.
pub(crate) fn sort_key(cat: &CatalogSnapshot, sc: &SortGroupClause, col: usize) -> Result<SortKey> {
    let (family, intype, strategy) = crate::analyze::ordering_op_properties(cat, sc.sortop)
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "operator %u is not a valid ordering operator", sc.sortop
            )
        })?;
    let cmp = cat
        .amproc(family, intype, intype, BTORDER_PROC)
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "missing support function %d(%u,%u) in opfamily %u",
                BTORDER_PROC,
                intype,
                intype,
                family
            )
        })?;
    debug_assert!(
        cat.opfamily(family)
            .is_some_and(|f| f.opfmethod == BTREE_AM_OID)
    );
    Ok(SortKey {
        col,
        cmp_proc: cmp.amproc,
        reverse: strategy == 5,
        nulls_first: sc.nulls_first,
    })
}

/// A column of an `Agg`'s output.
fn agg_var(attno: usize, like: &Expr) -> Expr {
    crate::analyze::var(
        AGG_VARNO,
        attno as i16,
        like.typ(),
        like.typmod(),
        like.collation(),
    )
}

/// `e` as the projection above an `Agg` computes it: grouped expressions
/// and aggregate calls become `Agg` output columns (each distinct
/// aggregate once, added to `aggs`). Other columns stay Vars (grouped by
/// functional dependency: the group's first row has them).
fn upper_expr(e: &Expr, groups: &[&Expr], aggs: &mut Vec<Aggref>) -> Expr {
    if let Some(i) = groups.iter().position(|g| *g == e) {
        return agg_var(i + 1, e);
    }
    if let Expr::Aggref(a) = e {
        let j = aggs.iter().position(|x| x == &**a).unwrap_or_else(|| {
            aggs.push((**a).clone());
            aggs.len() - 1
        });
        return agg_var(groups.len() + j + 1, e);
    }
    let mut out = e.clone();
    for c in out.children_mut() {
        *c = upper_expr(c, groups, aggs);
    }
    out
}

impl Planner<'_> {
    /// The plan of a grouped query up to its projection (see the module docs).
    fn agg(&self, child: Option<Plan>, top_quals: Vec<Expr>) -> Result<Plan> {
        let q = self.q;
        let groups: Vec<&Expr> = q
            .group_clause
            .iter()
            .map(|g| &q.target_list[sort_group_col(&q.target_list, g)].expr)
            .collect();
        let upper: Vec<&Expr> = q
            .target_list
            .iter()
            .map(|t| &t.expr)
            .chain(&q.having_qual)
            .collect();
        let mut vars: Vec<&Var> = Vec::new();
        for v in upper.iter().flat_map(|e| e.vars()) {
            if !vars
                .iter()
                .any(|x| x.varno == v.varno && x.varattno == v.varattno)
            {
                vars.push(v);
            }
        }
        if groups.iter().any(|g| has_srf(g)) {
            return Err(crate::analyze::not_supported(
                "set-returning functions in GROUP BY",
            ));
        }
        let mut input_tlist: Vec<Expr> = groups.iter().map(|&g| g.clone()).collect();
        input_tlist.extend(vars.iter().map(|&v| Expr::Var(v.clone())));
        let mut input = Plan::Result {
            tlist: input_tlist,
            qual: top_quals,
            child: child.map(Box::new),
        };
        let mut group = Vec::new();
        for (i, g) in q.group_clause.iter().enumerate() {
            if g.sortop == 0 {
                // ponytail: such types (equality but no btree ordering)
                // need hashed grouping.
                return Err(crate::analyze::not_supported(
                    "GROUP BY of a type that cannot be sorted",
                ));
            }
            group.push(sort_key(self.cat, g, i)?);
        }
        if !group.is_empty() {
            input = Plan::Sort {
                keys: group.clone(),
                child: Box::new(input),
            };
        }
        let mut aggs = Vec::new();
        let tlist: Vec<Expr> = q
            .target_list
            .iter()
            .map(|t| upper_expr(&t.expr, &groups, &mut aggs))
            .collect();
        let mut qual = Vec::new();
        if let Some(h) = &q.having_qual {
            conjuncts(upper_expr(h, &groups, &mut aggs), &mut qual);
        }
        let k = groups.len();
        let mut layout: Vec<(usize, i16)> = (1..=k).map(|i| (AGG_VARNO, i as i16)).collect();
        layout.extend(vars.iter().map(|v| (v.varno, v.varattno)));
        layout.extend((0..aggs.len()).map(|j| (AGG_VARNO, (k + j + 1) as i16)));
        Ok(Plan::Result {
            tlist,
            qual,
            child: Some(Box::new(Plan::Agg {
                group,
                aggs,
                layout,
                child: Box::new(input),
            })),
        })
    }

    fn collect_needed(&mut self) {
        let mut exprs: Vec<&Expr> = self.q.target_list.iter().map(|t| &t.expr).collect();
        exprs.extend(&self.q.jointree.quals);
        exprs.extend(&self.q.having_qual);
        fn join_quals<'a>(n: &'a JoinNode, out: &mut Vec<&'a Expr>) {
            if let JoinNode::Join(j) = n {
                out.extend(&j.quals);
                join_quals(&j.larg, out);
                join_quals(&j.rarg, out);
            }
        }
        for n in &self.q.jointree.fromlist {
            join_quals(n, &mut exprs);
        }
        for rte in &self.q.rtable {
            if let RteKind::Function { functions, .. } = &rte.kind {
                exprs.extend(functions.iter().map(|f| &f.funcexpr));
            }
        }
        for e in exprs {
            for v in e.vars() {
                self.needed.entry(v.varno).or_default().insert(v.varattno);
            }
        }
    }

    fn join_node(&mut self, n: &JoinNode) -> Result<Plan> {
        match n {
            JoinNode::Rel(rti) => self.scan(*rti),
            JoinNode::Join(j) => {
                let outer = self.join_node(&j.larg)?;
                let inner = self.join_node(&j.rarg)?;
                let mut joinqual = Vec::new();
                if let Some(q) = j.quals.clone() {
                    conjuncts(q, &mut joinqual);
                }
                Ok(Plan::NestLoop {
                    jointype: j.jointype,
                    outer: Box::new(outer),
                    inner: Box::new(inner),
                    joinqual,
                    qual: Vec::new(),
                })
            }
        }
    }

    fn scan(&mut self, rti: usize) -> Result<Plan> {
        let qual = self.pushed.remove(&rti).unwrap_or_default();
        Ok(match &self.q.rte(rti).kind {
            RteKind::Relation { relid, .. } => Plan::SeqScan {
                scanrelid: rti,
                relid: *relid,
                cols: self
                    .needed
                    .get(&rti)
                    .map_or(Vec::new(), |s| s.iter().copied().collect()),
                qual,
            },
            RteKind::Values { lists, .. } => Plan::ValuesScan {
                scanrelid: rti,
                lists: lists.clone(),
                qual,
            },
            RteKind::Subquery(sub) => Plan::SubqueryScan {
                scanrelid: rti,
                ncols: sub.target_list.iter().filter(|t| !t.resjunk).count(),
                child: Box::new(plan(self.cat, sub)?),
                qual,
            },
            RteKind::Function { functions, .. }
                if functions
                    .iter()
                    .any(|f| f.funcexpr.vars().iter().any(|v| v.varno != rti)) =>
            {
                // ponytail: only a FROM-list item can read the items before
                // it; inside JOIN ... ON that needs parameterized nested loops.
                return Err(crate::analyze::not_supported(
                    "LATERAL references to other FROM items inside a JOIN",
                ));
            }
            RteKind::Function {
                functions,
                ordinality,
            } => Plan::FunctionScan {
                scanrelid: rti,
                functions: functions.clone(),
                ordinality: *ordinality,
                qual,
                child: None,
            },
            RteKind::Join { .. } => unreachable!("join RTE in a scan position"),
        })
    }
}
