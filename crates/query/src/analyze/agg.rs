//! Aggregates: src/backend/parser/parse_agg.c. Only the current query
//! level (no sublinks yet, so no outer-level aggregates or variables), no
//! grouping sets, ordered-set aggregates or window functions.

use super::{Cx, ExprKind, ParseState};
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast;

impl ParseState<'_> {
    /// `transformAggregateCall` for a normal aggregate: `agg` is what
    /// `parse_func` made (arguments coerced), here come its ORDER BY and
    /// DISTINCT and the placement checks.
    pub(super) fn transform_aggregate_call(
        &mut self,
        mut agg: Aggref,
        fc: &ast::FuncCall,
    ) -> Result<Expr> {
        let mut tlist = std::mem::take(&mut agg.args);
        let torder = self.transform_sort_clause(&fc.agg_order, &mut tlist, true)?;
        let mut tdistinct = Vec::new();
        if fc.agg_distinct {
            // transformDistinctClause(is_agg)
            for sc in &torder {
                let te = tlist
                    .iter()
                    .find(|t| t.ressortgroupref == sc.tle_sort_group_ref)
                    .unwrap();
                if te.resjunk {
                    return Err(self.pos(
                        error!(
                            sqlstate::INVALID_COLUMN_REFERENCE,
                            "in an aggregate with DISTINCT, ORDER BY expressions must appear in argument list"
                        ),
                        te.expr.location(),
                    ));
                }
                tdistinct.push(sc.clone());
            }
            for i in 0..tlist.len() {
                if !tlist[i].resjunk {
                    let loc = tlist[i].expr.location();
                    self.add_target_to_group_list(i, &mut tdistinct, &mut tlist, loc)?;
                }
            }
            if tdistinct.is_empty() {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "an aggregate with DISTINCT must have at least one argument"
                ));
            }
            for sc in &tdistinct {
                if sc.sortop == 0 {
                    let e = &tlist
                        .iter()
                        .find(|t| t.ressortgroupref == sc.tle_sort_group_ref)
                        .unwrap()
                        .expr;
                    return Err(self.pos(
                        error!(
                            sqlstate::UNDEFINED_FUNCTION,
                            "could not identify an ordering operator for type %s",
                            self.cx.format_type(e.typ())
                        )
                        .detail(
                            "Aggregates with DISTINCT must be able to sort their inputs.",
                            vec![],
                        ),
                        e.location(),
                    ));
                }
            }
        }
        agg.aggargtypes = tlist
            .iter()
            .filter(|t| !t.resjunk)
            .map(|t| t.expr.typ())
            .collect();
        agg.args = tlist;
        agg.aggorder = torder;
        agg.aggdistinct = tdistinct;
        self.check_agglevels_and_constraints(&agg)?;
        Ok(Expr::Aggref(Box::new(agg)))
    }

    /// `check_agglevels_and_constraints`: no nested aggregates, and only
    /// where the expression kind allows them.
    fn check_agglevels_and_constraints(&mut self, agg: &Aggref) -> Result<()> {
        let loc = agg.location.0;
        fn first_srf(e: &Expr) -> Option<&Expr> {
            if matches!(e, Expr::Func(f) if f.funcretset) {
                return Some(e);
            }
            e.children().into_iter().find_map(first_srf)
        }
        if let Some(srf) = agg
            .args
            .iter()
            .map(|t| &t.expr)
            .chain(&agg.aggfilter)
            .find_map(first_srf)
        {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "aggregate function calls cannot contain set-returning function calls"
                )
                .hint(
                    "You might be able to move the set-returning function into a LATERAL FROM item.",
                    vec![],
                ),
                srf.location(),
            ));
        }
        if let Some(inner) = agg
            .args
            .iter()
            .map(|t| &t.expr)
            .chain(&agg.aggfilter)
            .find_map(Expr::first_agg)
        {
            return Err(self.pos(
                error!(
                    sqlstate::GROUPING_ERROR,
                    "aggregate function calls cannot be nested"
                ),
                inner.location.0,
            ));
        }
        self.has_aggs = true;
        let e = match self.expr_kind {
            ExprKind::Other | ExprKind::SelectTarget | ExprKind::Having | ExprKind::OrderBy => {
                return Ok(());
            }
            ExprKind::JoinOn => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in JOIN conditions"
            ),
            ExprKind::ColumnDefault => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in DEFAULT expressions"
            ),
            k => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in %s",
                k.name()
            ),
        };
        Err(self.pos(e, loc))
    }
}

/// `parseCheckAggregates`: in a grouped query, every column reference
/// outside an aggregate must be grouped (or functionally dependent on the
/// GROUP BY columns through a primary key).
pub(super) fn parse_check_aggregates(cx: &Cx, q: &Query) -> Result<()> {
    let groups: Vec<&Expr> = q
        .group_clause
        .iter()
        .filter_map(|g| {
            q.target_list
                .iter()
                .find(|t| t.ressortgroupref == g.tle_sort_group_ref)
        })
        .map(|t| &t.expr)
        .collect();
    let mut c = Check {
        cx,
        q,
        non_var: groups.iter().any(|g| !matches!(g, Expr::Var(_))),
        groups,
        func_grouped: Vec::new(),
    };
    for t in &q.target_list {
        c.check(&t.expr)?;
    }
    if let Some(h) = &q.having_qual {
        c.check(h)?;
    }
    Ok(())
}

struct Check<'a> {
    cx: &'a Cx<'a>,
    q: &'a Query,
    groups: Vec<&'a Expr>,
    /// Some GROUP BY item isn't a plain column.
    non_var: bool,
    /// Range table entries proven functionally dependent on the grouping.
    func_grouped: Vec<usize>,
}

impl Check<'_> {
    /// `substitute_grouped_columns_mutator`, checking only (the planner
    /// matches grouped expressions again).
    fn check(&mut self, e: &Expr) -> Result<()> {
        match e {
            Expr::Aggref(_) => return Ok(()),
            _ if self.non_var && self.groups.contains(&e) => return Ok(()),
            Expr::Const(_) => return Ok(()),
            Expr::Var(v) => return self.check_var(v),
            _ => {}
        }
        for c in e.children() {
            self.check(c)?;
        }
        Ok(())
    }

    fn check_var(&mut self, v: &Var) -> Result<()> {
        let grouped =
            |g: &&Expr| matches!(g, Expr::Var(g) if g.varno == v.varno && g.varattno == v.varattno);
        if (!self.non_var && self.groups.iter().any(grouped))
            || self.func_grouped.contains(&v.varno)
        {
            return Ok(());
        }
        let rte = self.q.rte(v.varno);
        if let RteKind::Relation { relid, .. } = rte.kind
            && self.functional_grouping(relid, v.varno)
        {
            self.func_grouped.push(v.varno);
            return Ok(());
        }
        let attname = match v.varattno {
            a if a > 0 => rte.eref.colnames[a as usize - 1].as_str(),
            -1 => "ctid",
            -2 => "xmin",
            -3 => "cmin",
            -4 => "xmax",
            -5 => "cmax",
            _ => "tableoid",
        };
        Err(self.cx.pos(
            error!(
                sqlstate::GROUPING_ERROR,
                "column \"%s.%s\" must appear in the GROUP BY clause or be used in an aggregate function",
                &rte.eref.aliasname,
                attname
            ),
            v.location.0,
        ))
    }

    /// `check_functional_grouping` (pg_constraint.c): the relation's
    /// primary key columns are all plain GROUP BY columns.
    fn functional_grouping(&self, relid: storage::Oid, varno: usize) -> bool {
        // get_primary_key_attnos(deferrableOk = false)
        let Some(pk) = self
            .cx
            .cat
            .constraints_of(relid)
            .find(|c| c.contype == b'p')
        else {
            return false;
        };
        if pk.condeferrable {
            return false;
        }
        let keys = pk.conkey.as_deref().unwrap_or_default();
        !keys.is_empty()
            && keys.iter().all(|k| {
                self.groups
                    .iter()
                    .any(|g| matches!(g, Expr::Var(g) if g.varno == varno && g.varattno == *k))
            })
    }
}
