//! The planner, trivially: one fixed plan shape per query (the optimizer
//! directory upstream, `planner.c`/`createplan.c`/`setrefs.c`).
//!
//! FROM items become a left-deep tree of nested loops in FROM order; a WHERE
//! conjunct that names one relation (not on the nullable side of an outer
//! join) is pushed into that scan; the rest filters the top. Then a
//! projection (`Result`) computing the target list, `Sort`, `Limit`.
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
    let mut plan = Plan::Result {
        tlist: q.target_list.iter().map(|t| t.expr.clone()).collect(),
        qual: top_quals,
        child: child.map(Box::new),
    };

    if !q.sort_clause.is_empty() {
        let mut keys = Vec::new();
        for sc in &q.sort_clause {
            let col = q
                .target_list
                .iter()
                .position(|t| t.ressortgroupref == sc.tle_sort_group_ref)
                .unwrap();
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
            keys.push(SortKey {
                col,
                cmp_proc: cmp.amproc,
                reverse: strategy == 5,
                nulls_first: sc.nulls_first,
            });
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

impl Planner<'_> {
    fn collect_needed(&mut self) {
        let mut exprs: Vec<&Expr> = self.q.target_list.iter().map(|t| &t.expr).collect();
        exprs.extend(&self.q.jointree.quals);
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
            RteKind::Join { .. } => unreachable!("join RTE in a scan position"),
        })
    }
}
