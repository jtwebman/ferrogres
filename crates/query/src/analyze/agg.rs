//! Aggregates and window function calls: src/backend/parser/parse_agg.c,
//! outer-level aggregates included; no grouping sets or ordered-set
//! aggregates. The WINDOW clause / OVER definitions themselves are
//! `clause::transform_window_definitions` (parse_clause.c).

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
        self.check_agglevels_and_constraints(&mut agg)?;
        Ok(Expr::Aggref(Box::new(agg)))
    }

    /// `check_agglevels_and_constraints`: the aggregate's query level
    /// (`check_agg_arguments`: the lowest level its arguments reference),
    /// no nested aggregates, and only where that level's expression kind
    /// allows them.
    fn check_agglevels_and_constraints(&mut self, agg: &mut Aggref) -> Result<()> {
        let loc = agg.location.0;
        let mut min_var: Option<u32> = None;
        let mut min_agg: Option<u32> = None;
        // The first set-returning or window function call at this level
        // (`check_agg_arguments_walker` stops at whichever comes first).
        let mut srf: Option<(bool, i32)> = None;
        let exprs: Vec<&Expr> = agg
            .args
            .iter()
            .map(|t| &t.expr)
            .chain(&agg.aggfilter)
            .collect();
        for e in &exprs {
            walk_expr(e, 0, &mut |n, depth| {
                match n {
                    Expr::Var(v) if v.varlevelsup >= depth => {
                        let l = v.varlevelsup - depth;
                        min_var = Some(min_var.map_or(l, |m| m.min(l)));
                    }
                    Expr::Aggref(a) if a.agglevelsup >= depth => {
                        let l = a.agglevelsup - depth;
                        min_agg = Some(min_agg.map_or(l, |m| m.min(l)));
                    }
                    Expr::Func(f) if f.funcretset && depth == 0 && srf.is_none() => {
                        srf = Some((true, n.location()))
                    }
                    Expr::Op(o) if o.opretset && depth == 0 && srf.is_none() => {
                        srf = Some((true, n.location()))
                    }
                    Expr::WindowFunc(w) if depth == 0 && srf.is_none() => {
                        srf = Some((false, w.location.0))
                    }
                    _ => {}
                }
                true
            });
        }
        if let Some((false, l)) = srf {
            return Err(self.pos(
                error!(
                    sqlstate::GROUPING_ERROR,
                    "aggregate function calls cannot contain window function calls"
                ),
                l,
            ));
        }
        if let Some((_, l)) = srf {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "aggregate function calls cannot contain set-returning function calls"
                )
                .hint(
                    "You might be able to move the set-returning function into a LATERAL FROM item.",
                    vec![],
                ),
                l,
            ));
        }
        let level = match (min_var, min_agg) {
            (None, None) => 0,
            (Some(v), None) => v,
            (None, Some(a)) => a,
            (Some(v), Some(a)) => v.min(a),
        };
        if min_agg == Some(level) {
            // locate_agg_of_level
            let mut at = -1;
            for e in &exprs {
                walk_expr(e, 0, &mut |n, depth| {
                    if at < 0
                        && let Expr::Aggref(a) = n
                        && a.agglevelsup == level + depth
                    {
                        at = a.location.0;
                    }
                    at < 0
                });
            }
            return Err(self.pos(
                error!(
                    sqlstate::GROUPING_ERROR,
                    "aggregate function calls cannot be nested"
                ),
                at,
            ));
        }
        let mut cte: Option<(u32, String)> = None;
        for e in &exprs {
            cte_levels(e, 0, &mut cte);
        }
        if let Some((l, name)) = cte
            && l < level
        {
            return Err(self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "outer-level aggregate cannot use a nested CTE"
                )
                .detail(
                    "CTE \"%s\" is below the aggregate's semantic level.",
                    errors::args![name],
                ),
                loc,
            ));
        }
        agg.agglevelsup = level;
        let ps = self.up(level);
        ps.has_aggs.set(true);
        let e = match ps.expr_kind {
            ExprKind::Other
            | ExprKind::SelectTarget
            | ExprKind::Having
            | ExprKind::OrderBy
            | ExprKind::DistinctOn
            | ExprKind::WindowPartition
            | ExprKind::WindowOrder => {
                return Ok(());
            }
            ExprKind::WindowFrameRange => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in window RANGE"
            ),
            ExprKind::WindowFrameRows => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in window ROWS"
            ),
            ExprKind::WindowFrameGroups => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in window GROUPS"
            ),
            ExprKind::JoinOn => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in JOIN conditions"
            ),
            ExprKind::FromSubselect => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in FROM clause of their own query level"
            ),
            ExprKind::ColumnDefault => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in DEFAULT expressions"
            ),
            ExprKind::IndexExpression => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in index expressions"
            ),
            ExprKind::PartitionBound => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in partition bound"
            ),
            ExprKind::PartitionExpression => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in partition key expressions"
            ),
            ExprKind::IndexPredicate => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in index predicates"
            ),
            ExprKind::CheckConstraint => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in check constraints"
            ),
            ExprKind::TriggerWhen => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in trigger WHEN conditions"
            ),
            ExprKind::MergeWhen => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in MERGE WHEN conditions"
            ),
            ExprKind::AlterColTransform => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in transform expressions"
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

impl ParseState<'_> {
    /// `transformWindowFuncCall`: placement checks, then the window it
    /// uses (a WINDOW clause entry by name, an equal earlier
    /// specification, or a new one) as `winref`.
    pub(super) fn transform_window_func_call(
        &mut self,
        mut w: WindowFunc,
        windef: &ast::WindowDef,
    ) -> Result<Expr> {
        if self.has_window_funcs
            && let Some(l) = w.args.iter().find_map(locate_windowfunc)
        {
            return Err(self.pos(
                error!(
                    sqlstate::WINDOWING_ERROR,
                    "window function calls cannot be nested"
                ),
                l,
            ));
        }
        let msg = match self.expr_kind {
            ExprKind::Other | ExprKind::SelectTarget | ExprKind::OrderBy | ExprKind::DistinctOn => {
                None
            }
            ExprKind::JoinOn => Some("window functions are not allowed in JOIN conditions"),
            ExprKind::FromFunction => Some("window functions are not allowed in functions in FROM"),
            ExprKind::WindowPartition
            | ExprKind::WindowOrder
            | ExprKind::WindowFrameRange
            | ExprKind::WindowFrameRows
            | ExprKind::WindowFrameGroups => {
                Some("window functions are not allowed in window definitions")
            }
            ExprKind::ColumnDefault => {
                Some("window functions are not allowed in DEFAULT expressions")
            }
            ExprKind::IndexExpression => {
                Some("window functions are not allowed in index expressions")
            }
            ExprKind::PartitionBound => Some("window functions are not allowed in partition bound"),
            ExprKind::PartitionExpression => {
                Some("window functions are not allowed in partition key expressions")
            }
            ExprKind::IndexPredicate => {
                Some("window functions are not allowed in index predicates")
            }
            ExprKind::CheckConstraint => {
                Some("window functions are not allowed in check constraints")
            }
            ExprKind::TriggerWhen => {
                Some("window functions are not allowed in trigger WHEN conditions")
            }
            ExprKind::MergeWhen => {
                Some("window functions are not allowed in MERGE WHEN conditions")
            }
            ExprKind::AlterColTransform => {
                Some("window functions are not allowed in transform expressions")
            }
            k => {
                return Err(self.pos(
                    error!(
                        sqlstate::WINDOWING_ERROR,
                        "window functions are not allowed in %s",
                        k.name()
                    ),
                    w.location.0,
                ));
            }
        };
        if let Some(m) = msg {
            let e = errors::PgError::new(
                errors::Severity::Error,
                sqlstate::WINDOWING_ERROR,
                m,
                vec![],
            );
            return Err(self.pos(e, w.location.0));
        }
        if let Some(name) = &windef.name {
            // OVER w: a WINDOW clause entry.
            let Some(i) = self
                .windowdefs
                .iter()
                .position(|d| d.name.as_ref() == Some(name))
            else {
                return Err(self.pos(
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "window \"%s\" does not exist", name
                    ),
                    windef.location,
                ));
            };
            w.winref = i as u32 + 1;
        } else {
            // A duplicate of an earlier specification (same refname, or
            // neither has one) is shared.
            let key = |d: &ast::WindowDef| {
                loc_free(&(
                    &d.partition_clause,
                    &d.order_clause,
                    d.frame_options,
                    &d.start_offset,
                    &d.end_offset,
                ))
            };
            let k = key(windef);
            let found = self
                .windowdefs
                .iter()
                .position(|d| d.refname == windef.refname && key(d) == k);
            w.winref = match found {
                Some(i) => i as u32 + 1,
                None => {
                    self.windowdefs.push(windef.clone());
                    self.windowdefs.len() as u32
                }
            };
        }
        self.has_window_funcs = true;
        Ok(Expr::WindowFunc(Box::new(w)))
    }
}

/// A raw parse tree as text without its locations, so trees compare the
/// way upstream's `equal()` does (location fields ignored).
// ponytail: Debug text; a location-blind PartialEq on the AST would be
// faster if this shows up in profiles.
fn loc_free(t: &impl std::fmt::Debug) -> String {
    let s = format!("{t:?}");
    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    while let Some(i) = rest.find(": ") {
        let name_start = rest[..i]
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map_or(0, |j| j + 1);
        let name = &rest[name_start..i];
        out.push_str(&rest[..i + 2]);
        rest = &rest[i + 2..];
        if matches!(
            name,
            "location" | "list_start" | "list_end" | "rexpr_list_start" | "rexpr_list_end"
        ) {
            rest = rest.trim_start_matches(|c: char| c == '-' || c.is_ascii_digit());
        }
    }
    out.push_str(rest);
    out
}

/// `locate_windowfunc`: where the first window function call of this
/// level is (not inside subqueries).
pub(super) fn locate_windowfunc(e: &Expr) -> Option<i32> {
    if let Expr::WindowFunc(w) = e {
        return Some(w.location.0);
    }
    e.children().into_iter().find_map(locate_windowfunc)
}

/// The lowest level (relative to `e`) of a WITH query referenced inside
/// `e`'s sublinks, and its name (`check_agg_arguments`' min_ctelevel).
fn cte_levels(e: &Expr, depth: u32, out: &mut Option<(u32, String)>) {
    fn query(q: &Query, depth: u32, out: &mut Option<(u32, String)>) {
        for rte in &q.rtable {
            match &rte.kind {
                RteKind::Cte { levelsup, .. } if *levelsup >= depth => {
                    let l = levelsup - depth;
                    if out.as_ref().is_none_or(|(m, _)| l < *m) {
                        *out = Some((l, rte.eref.aliasname.clone()));
                    }
                }
                RteKind::Subquery(sq) => query(sq, depth + 1, out),
                _ => {}
            }
        }
        for c in &q.cte_list {
            query(&c.query, depth + 1, out);
        }
        for e in q.exprs() {
            cte_levels(e, depth, out);
        }
    }
    if let Expr::SubLink(s) = e {
        query(&s.subselect, depth + 1, out);
    }
    for c in e.children() {
        cte_levels(c, depth, out);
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
        c.check(&t.expr, 0)?;
    }
    if let Some(h) = &q.having_qual {
        c.check(h, 0)?;
    }
    // Per spec, aggregates can't appear in a recursive term.
    if q.has_aggs
        && q.rtable.iter().any(|r| {
            matches!(
                r.kind,
                RteKind::Cte {
                    self_reference: true,
                    ..
                }
            )
        })
    {
        let loc = q
            .exprs()
            .into_iter()
            .find_map(Expr::first_agg)
            .map_or(-1, |a| a.location.0);
        return Err(cx.pos(
            error!(
                sqlstate::INVALID_RECURSION,
                "aggregate functions are not allowed in a recursive query's recursive term"
            ),
            loc,
        ));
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
    /// `e` is `depth` query levels below the grouped query.
    fn check(&mut self, e: &Expr, depth: u32) -> Result<()> {
        match e {
            Expr::Aggref(a) if a.agglevelsup >= depth => return Ok(()),
            _ if self.non_var && self.is_group(e, depth) => return Ok(()),
            Expr::Const(_) | Expr::Param(_) => return Ok(()),
            Expr::Var(v) if v.varlevelsup == depth => return self.check_var(v, depth),
            Expr::Var(_) => return Ok(()),
            Expr::SubLink(s) => self.check_query(&s.subselect, depth + 1)?,
            _ => {}
        }
        for c in e.children() {
            self.check(c, depth)?;
        }
        Ok(())
    }

    /// The expressions of a query nested `depth` levels down.
    fn check_query(&mut self, q: &Query, depth: u32) -> Result<()> {
        for e in q.exprs() {
            self.check(e, depth)?;
        }
        for rte in &q.rtable {
            if let RteKind::Subquery(sq) = &rte.kind {
                self.check_query(sq, depth + 1)?;
            }
        }
        for c in &q.cte_list {
            self.check_query(&c.query, depth + 1)?;
        }
        Ok(())
    }

    /// `e` (at `depth`) is a GROUP BY expression.
    fn is_group(&self, e: &Expr, depth: u32) -> bool {
        if depth == 0 {
            return self.groups.contains(&e);
        }
        self.groups.iter().any(|g| {
            let mut g = (*g).clone();
            adjust_levels(&mut g, depth as i32, 0);
            &g == e
        })
    }

    fn check_var(&mut self, v: &Var, depth: u32) -> Result<()> {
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
        let e = if depth == 0 {
            error!(
                sqlstate::GROUPING_ERROR,
                "column \"%s.%s\" must appear in the GROUP BY clause or be used in an aggregate function",
                &rte.eref.aliasname,
                attname
            )
        } else {
            error!(
                sqlstate::GROUPING_ERROR,
                "subquery uses ungrouped column \"%s.%s\" from outer query",
                &rte.eref.aliasname,
                attname
            )
        };
        Err(self.cx.pos(e, v.location.0))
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
