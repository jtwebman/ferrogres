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
        if agg.aggkind != b'n' {
            // An ordered-set aggregate: direct arguments, then one sorted
            // aggregated argument per WITHIN GROUP key.
            let mut args = std::mem::take(&mut agg.args);
            let tail = args.split_off(args.len() - fc.agg_order.len());
            agg.aggdirectargs = args.into_iter().map(|t| t.expr).collect();
            let mut tlist: Vec<TargetEntry> = Vec::new();
            let mut torder = Vec::new();
            for (i, (t, sb)) in tail.into_iter().zip(&fc.agg_order).enumerate() {
                tlist.push(TargetEntry {
                    resno: i as i16 + 1,
                    ..t
                });
                self.add_target_to_sort_list(i, &mut torder, &mut tlist, sb)?;
            }
            agg.aggargtypes = (agg.aggdirectargs.iter())
                .chain(tlist.iter().map(|t| &t.expr))
                .map(Expr::typ)
                .collect();
            agg.args = tlist;
            agg.aggorder = torder;
            self.check_agglevels_and_constraints(&mut agg)?;
            return Ok(Expr::Aggref(Box::new(agg)));
        }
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
        let exprs: Vec<&Expr> = agg
            .args
            .iter()
            .map(|t| &t.expr)
            .chain(&agg.aggfilter)
            .collect();
        agg.agglevelsup = self.check_agglevels(&agg.aggdirectargs, &exprs, agg.location.0, true)?;
        Ok(())
    }

    /// `transformGroupingFunc`.
    pub(super) fn transform_grouping_func(&mut self, g: &ast::GroupingFunc) -> Result<Expr> {
        if g.args.len() > 31 {
            return Err(self.pos(
                error!(
                    sqlstate::TOO_MANY_ARGUMENTS,
                    "GROUPING must have fewer than 32 arguments"
                ),
                g.location,
            ));
        }
        let kind = self.expr_kind;
        let args = g
            .args
            .iter()
            .map(|a| self.with_kind(kind, |ps| ps.transform_expr(a)))
            .collect::<Result<Vec<_>>>()?;
        let level =
            self.check_agglevels(&[], &args.iter().collect::<Vec<_>>(), g.location, false)?;
        Ok(Expr::GroupingFunc(Box::new(GroupingFunc {
            args,
            refs: Vec::new(),
            agglevelsup: level,
            location: Loc(g.location),
        })))
    }

    /// The common part of `check_agglevels_and_constraints` for an
    /// aggregate (`is_agg`) or GROUPING(): its query level.
    fn check_agglevels(
        &mut self,
        direct: &[Expr],
        exprs: &[&Expr],
        loc: i32,
        is_agg: bool,
    ) -> Result<u32> {
        let mut min_var: Option<u32> = None;
        let mut min_agg: Option<u32> = None;
        // The first set-returning or window function call at this level
        // (`check_agg_arguments_walker` stops at whichever comes first).
        let mut srf: Option<(bool, i32)> = None;
        for e in exprs {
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
                    Expr::GroupingFunc(a) if a.agglevelsup >= depth => {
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
            let at = exprs
                .iter()
                .map(|e| locate_agg_of_level(e, level))
                .find(|&l| l >= 0)
                .unwrap_or(-1);
            return Err(self.pos(
                error!(
                    sqlstate::GROUPING_ERROR,
                    "aggregate function calls cannot be nested"
                ),
                at,
            ));
        }
        let mut cte: Option<(u32, String)> = None;
        for e in exprs {
            cte_levels(e, 0, &mut cte);
        }
        let nested_cte = |name: String| {
            self.pos(
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "outer-level aggregate cannot use a nested CTE"
                )
                .detail(
                    "CTE \"%s\" is below the aggregate's semantic level.",
                    errors::args![name],
                ),
                loc,
            )
        };
        if let Some((l, name)) = cte
            && l < level
        {
            return Err(nested_cte(name));
        }
        if !direct.is_empty() {
            // Direct arguments may use Vars of the aggregate's level.
            // (lowest level, its location)
            let mut dvar: Option<(u32, i32)> = None;
            let mut dagg: Option<(u32, i32)> = None;
            for e in direct {
                walk_expr(e, 0, &mut |n, depth| {
                    match n {
                        Expr::Var(v) if v.varlevelsup >= depth => {
                            let l = v.varlevelsup - depth;
                            if dvar.is_none_or(|(m, _)| l < m) {
                                dvar = Some((l, v.location.0));
                            }
                        }
                        Expr::Aggref(a) if a.agglevelsup >= depth => {
                            let l = a.agglevelsup - depth;
                            if dagg.is_none_or(|(m, _)| l < m) {
                                dagg = Some((l, a.location.0));
                            }
                        }
                        _ => {}
                    }
                    true
                });
            }
            if let Some((l, at)) = dvar
                && l < level
            {
                return Err(self.pos(
                    error!(
                        sqlstate::GROUPING_ERROR,
                        "outer-level aggregate cannot contain a lower-level variable in its direct arguments"
                    ),
                    at,
                ));
            }
            if let Some((l, at)) = dagg
                && l <= level
            {
                return Err(self.pos(
                    error!(
                        sqlstate::GROUPING_ERROR,
                        "aggregate function calls cannot be nested"
                    ),
                    at,
                ));
            }
            let mut dcte: Option<(u32, String)> = None;
            for e in direct {
                cte_levels(e, 0, &mut dcte);
            }
            if let Some((l, name)) = dcte
                && l < level
            {
                return Err(nested_cte(name));
            }
        }
        let ps = self.up(level);
        ps.has_aggs.set(true);
        let mut e = match ps.expr_kind {
            ExprKind::Other
            | ExprKind::SelectTarget
            | ExprKind::Having
            | ExprKind::OrderBy
            | ExprKind::DistinctOn
            | ExprKind::WindowPartition
            | ExprKind::WindowOrder => {
                return Ok(level);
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
            ExprKind::StatsExpression => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in statistics expressions"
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
            ExprKind::GeneratedColumn => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in column generation expressions"
            ),
            ExprKind::CheckConstraint => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in check constraints"
            ),
            ExprKind::TriggerWhen => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in trigger WHEN conditions"
            ),
            ExprKind::Policy => error!(
                sqlstate::GROUPING_ERROR,
                "aggregate functions are not allowed in policy expressions"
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
        if !is_agg {
            e.message.id = grouping_msg(e.message.id);
        }
        Err(self.pos(e, loc))
    }
}

/// The GROUPING() form of an "aggregate functions are not allowed in ..."
/// message (parse_agg.c has both).
fn grouping_msg(m: &'static str) -> &'static str {
    match m {
        "aggregate functions are not allowed in window RANGE" => {
            "grouping operations are not allowed in window RANGE"
        }
        "aggregate functions are not allowed in window ROWS" => {
            "grouping operations are not allowed in window ROWS"
        }
        "aggregate functions are not allowed in window GROUPS" => {
            "grouping operations are not allowed in window GROUPS"
        }
        "aggregate functions are not allowed in JOIN conditions" => {
            "grouping operations are not allowed in JOIN conditions"
        }
        "aggregate functions are not allowed in FROM clause of their own query level" => {
            "grouping operations are not allowed in FROM clause of their own query level"
        }
        "aggregate functions are not allowed in DEFAULT expressions" => {
            "grouping operations are not allowed in DEFAULT expressions"
        }
        "aggregate functions are not allowed in index expressions" => {
            "grouping operations are not allowed in index expressions"
        }
        "aggregate functions are not allowed in statistics expressions" => {
            "grouping operations are not allowed in statistics expressions"
        }
        "aggregate functions are not allowed in index predicates" => {
            "grouping operations are not allowed in index predicates"
        }
        "aggregate functions are not allowed in check constraints" => {
            "grouping operations are not allowed in check constraints"
        }
        "aggregate functions are not allowed in policy expressions" => {
            "grouping operations are not allowed in policy expressions"
        }
        "aggregate functions are not allowed in partition bound" => {
            "grouping operations are not allowed in partition bound"
        }
        "aggregate functions are not allowed in partition key expressions" => {
            "grouping operations are not allowed in partition key expressions"
        }
        "aggregate functions are not allowed in trigger WHEN conditions" => {
            "grouping operations are not allowed in trigger WHEN conditions"
        }
        "aggregate functions are not allowed in MERGE WHEN conditions" => {
            "grouping operations are not allowed in MERGE WHEN conditions"
        }
        "aggregate functions are not allowed in column generation expressions" => {
            "grouping operations are not allowed in column generation expressions"
        }
        "aggregate functions are not allowed in transform expressions" => {
            "grouping operations are not allowed in transform expressions"
        }
        _ => "grouping operations are not allowed in %s",
    }
}

/// `locate_agg_of_level`: where the first aggregate or GROUPING() of
/// level `level` (relative to `e`) is.
fn locate_agg_of_level(e: &Expr, level: u32) -> i32 {
    let mut at = -1;
    walk_expr(e, 0, &mut |n, depth| {
        if at < 0 {
            match n {
                Expr::Aggref(a) if a.agglevelsup == level + depth => at = a.location.0,
                Expr::GroupingFunc(g) if g.agglevelsup == level + depth => at = g.location.0,
                _ => {}
            }
        }
        at < 0
    });
    at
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
            ExprKind::StatsExpression => {
                Some("window functions are not allowed in statistics expressions")
            }
            ExprKind::PartitionBound => Some("window functions are not allowed in partition bound"),
            ExprKind::PartitionExpression => {
                Some("window functions are not allowed in partition key expressions")
            }
            ExprKind::IndexPredicate => {
                Some("window functions are not allowed in index predicates")
            }
            ExprKind::GeneratedColumn => {
                Some("window functions are not allowed in column generation expressions")
            }
            ExprKind::CheckConstraint => {
                Some("window functions are not allowed in check constraints")
            }
            ExprKind::TriggerWhen => {
                Some("window functions are not allowed in trigger WHEN conditions")
            }
            ExprKind::Policy => Some("window functions are not allowed in policy expressions"),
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
pub(super) fn parse_check_aggregates(cx: &Cx, q: &mut Query) -> Result<()> {
    // The sortgrouprefs in every grouping set (all of them without sets).
    let mut common: Option<Vec<u32>> = None;
    if !q.grouping_sets.is_empty() {
        let Some(gsets) = expand_grouping_sets(&q.grouping_sets, q.group_distinct, Some(4096))
        else {
            let loc = if q.group_clause.is_empty() {
                q.grouping_sets[0].location.0
            } else {
                -1
            };
            return Err(cx.pos(
                error!(
                    sqlstate::STATEMENT_TOO_COMPLEX,
                    "too many grouping sets present (maximum 4096)"
                ),
                loc,
            ));
        };
        let mut c = gsets[0].clone();
        for s in &gsets[1..] {
            c.retain(|r| s.contains(r));
        }
        // One non-empty set is plain GROUP BY.
        if gsets.len() == 1 && !q.group_clause.is_empty() {
            q.grouping_sets.clear();
        }
        common = Some(c);
    }
    let group_tles: Vec<(u32, Expr)> = q
        .group_clause
        .iter()
        .filter_map(|g| {
            q.target_list
                .iter()
                .find(|t| t.ressortgroupref == g.tle_sort_group_ref)
        })
        .map(|t| (t.ressortgroupref, t.expr.clone()))
        .collect();
    let non_var = group_tles.iter().any(|g| !matches!(g.1, Expr::Var(_)));
    let mut tlist = std::mem::take(&mut q.target_list);
    let mut having = q.having_qual.take();
    let mut r = Ok(());
    for t in &mut tlist {
        if r.is_ok() {
            r = finalize_grouping(cx, &mut t.expr, 0, &group_tles, non_var);
        }
    }
    r?;
    // Outside aggregate arguments, grouped expressions become Vars of the
    // GROUP range table entry, added last.
    let grti = q.rtable.len() + 1;
    let deps;
    {
        let mut c = Check {
            cx,
            q,
            non_var,
            grti,
            groups: group_tles.iter().map(|g| &g.1).collect(),
            common: group_tles
                .iter()
                .filter(|g| common.as_ref().is_none_or(|c| c.contains(&g.0)))
                .map(|g| &g.1)
                .collect(),
            func_grouped: Vec::new(),
            in_direct: false,
            deps: Vec::new(),
        };
        for t in &mut tlist {
            c.check(&mut t.expr, 0)?;
        }
        if let Some(h) = &mut having {
            finalize_grouping(cx, h, 0, &group_tles, non_var)?;
            c.check(h, 0)?;
        }
        deps = std::mem::take(&mut c.deps);
    }
    q.constraint_deps.extend(deps);
    q.target_list = tlist;
    q.having_qual = having;
    if !group_tles.is_empty() {
        let colnames = (q.group_clause.iter())
            .filter_map(|g| {
                (q.target_list.iter()).find(|t| t.ressortgroupref == g.tle_sort_group_ref)
            })
            .map(|t| t.resname.clone().unwrap_or_else(|| "?column?".into()))
            .collect::<Vec<_>>()
            .into();
        q.rtable.push(RangeTblEntry {
            kind: RteKind::Group {
                exprs: group_tles.into_iter().map(|g| g.1).collect(),
            },
            alias: None,
            eref: Alias {
                aliasname: "*GROUP*".into(),
                colnames,
            },
            security_barrier: false,
            security_quals: Vec::new(),
            perm: None,
            tablesample: None,
        });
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

/// `finalize_grouping_exprs`: each GROUPING() of this level gets the
/// sortgrouprefs of its arguments, which must be grouping expressions.
fn finalize_grouping(
    cx: &Cx,
    e: &mut Expr,
    depth: u32,
    groups: &[(u32, Expr)],
    non_var: bool,
) -> Result<()> {
    match e {
        Expr::Aggref(a) if a.agglevelsup > depth => return Ok(()),
        Expr::GroupingFunc(g) if g.agglevelsup == depth => {
            let mut refs = Vec::new();
            for a in &g.args {
                let r = match a {
                    Expr::Var(v) => {
                        if v.varlevelsup == depth {
                            groups.iter().find_map(|(r, ge)| match ge {
                                Expr::Var(gv)
                                    if gv.varno == v.varno
                                        && gv.varattno == v.varattno
                                        && gv.varlevelsup == 0 =>
                                {
                                    Some(*r)
                                }
                                _ => None,
                            })
                        } else {
                            None
                        }
                    }
                    _ if non_var => groups.iter().find_map(|(r, ge)| {
                        let mut ge = ge.clone();
                        adjust_levels(&mut ge, depth as i32, 0);
                        (&ge == a).then_some(*r)
                    }),
                    _ => None,
                };
                let Some(r) = r else {
                    return Err(cx.pos(
                        error!(
                            sqlstate::GROUPING_ERROR,
                            "arguments to GROUPING must be grouping expressions of the associated query level"
                        ),
                        a.location(),
                    ));
                };
                refs.push(r);
            }
            g.refs = refs;
            return Ok(());
        }
        Expr::GroupingFunc(g) if g.agglevelsup > depth => return Ok(()),
        Expr::SubLink(s) => {
            fn query(
                cx: &Cx,
                q: &mut Query,
                depth: u32,
                groups: &[(u32, Expr)],
                non_var: bool,
            ) -> Result<()> {
                for e in q.exprs_mut() {
                    finalize_grouping(cx, e, depth, groups, non_var)?;
                }
                for rte in &mut q.rtable {
                    if let RteKind::Subquery(sq) = &mut rte.kind {
                        query(cx, sq, depth + 1, groups, non_var)?;
                    }
                }
                Ok(())
            }
            query(cx, &mut s.subselect, depth + 1, groups, non_var)?;
        }
        _ => {}
    }
    for c in e.children_mut() {
        finalize_grouping(cx, c, depth, groups, non_var)?;
    }
    Ok(())
}

/// `expand_grouping_sets` (parse_agg.c): the flat list of grouping sets
/// (sortgrouprefs), shortest first; `None` past `limit` sets.
pub(crate) fn expand_grouping_sets(
    sets: &[GroupingSet],
    distinct: bool,
    limit: Option<usize>,
) -> Option<Vec<Vec<u32>>> {
    fn node(gs: &GroupingSet) -> Vec<Vec<u32>> {
        use parser::ast::GroupingSetKind as K;
        match gs.kind {
            K::Empty => vec![Vec::new()],
            K::Simple => vec![gs.refs.clone()],
            K::Rollup => {
                let mut out = Vec::new();
                for n in (1..=gs.content.len()).rev() {
                    out.push(
                        gs.content[..n]
                            .iter()
                            .flat_map(|c| c.refs.clone())
                            .collect(),
                    );
                }
                out.push(Vec::new());
                out
            }
            K::Cube => {
                let n = gs.content.len();
                (0..1u32 << n)
                    .map(|i| {
                        (0..n)
                            .filter(|b| i & (1 << b) != 0)
                            .flat_map(|b| gs.content[b].refs.clone())
                            .collect()
                    })
                    .collect()
            }
            K::Sets => gs.content.iter().flat_map(node).collect(),
        }
    }
    fn union(mut a: Vec<u32>, b: &[u32]) -> Vec<u32> {
        for &x in b {
            if !a.contains(&x) {
                a.push(x);
            }
        }
        a
    }
    let mut numsets = 1f64;
    let mut expanded = Vec::new();
    for gs in sets {
        let r = node(gs);
        numsets *= r.len() as f64;
        if limit.is_some_and(|l| numsets > l as f64) {
            return None;
        }
        expanded.push(r);
    }
    let mut result: Vec<Vec<u32>> = expanded
        .first()?
        .iter()
        .map(|s| union(Vec::new(), s))
        .collect();
    for p in &expanded[1..] {
        let mut next = Vec::new();
        for q in &result {
            for s in p {
                next.push(union(q.clone(), s));
            }
        }
        result = next;
    }
    let by_len = |a: &Vec<u32>, b: &Vec<u32>| a.len() as i32 - b.len() as i32;
    if !distinct || result.len() < 2 {
        types::tsearch::pg_qsort(&mut result, &mut |a, b| by_len(a, b));
    } else {
        for s in &mut result {
            types::tsearch::pg_qsort(s, &mut |a, b| a.cmp(b) as i32);
        }
        types::tsearch::pg_qsort(&mut result, &mut |a, b| match by_len(a, b) {
            0 => a.cmp(b) as i32,
            d => d,
        });
        result.dedup();
    }
    Some(result)
}

struct Check<'a> {
    cx: &'a Cx<'a>,
    q: &'a Query,
    groups: Vec<&'a Expr>,
    /// The grouping expressions in every grouping set (for functional
    /// dependencies).
    common: Vec<&'a Expr>,
    /// Some GROUP BY item isn't a plain column.
    non_var: bool,
    /// The GROUP range table entry's index.
    grti: usize,
    /// Range table entries proven functionally dependent on the grouping.
    func_grouped: Vec<usize>,
    /// Inside an ordered-set aggregate's direct arguments.
    in_direct: bool,
    /// Primary keys relied on (`constraintDeps`).
    deps: Vec<storage::Oid>,
}

impl Check<'_> {
    /// `substitute_grouped_columns_mutator`: grouped expressions become
    /// Vars of the GROUP entry, ungrouped columns are errors.
    /// `e` is `depth` query levels below the grouped query.
    fn check(&mut self, e: &mut Expr, depth: u32) -> Result<()> {
        match e {
            Expr::Aggref(a) if a.agglevelsup == depth => {
                // Direct arguments are evaluated per group.
                let save = std::mem::replace(&mut self.in_direct, true);
                let r = a
                    .aggdirectargs
                    .iter_mut()
                    .try_for_each(|d| self.check(d, depth));
                self.in_direct = save;
                return r;
            }
            Expr::Aggref(a) if a.agglevelsup > depth => return Ok(()),
            Expr::GroupingFunc(g) if g.agglevelsup >= depth => return Ok(()),
            _ if self.non_var
                && let Some(i) = self.group_index(e, depth) =>
            {
                *e = self.group_var(i, depth);
                return Ok(());
            }
            Expr::Const(_) | Expr::Param(_) => return Ok(()),
            Expr::Var(v) if v.varlevelsup == depth => {
                if let Some(i) = self.check_var(v, depth)? {
                    *e = self.group_var(i, depth);
                }
                return Ok(());
            }
            Expr::Var(_) => return Ok(()),
            Expr::SubLink(s) => self.check_query(&mut s.subselect, depth + 1)?,
            _ => {}
        }
        for c in e.children_mut() {
            self.check(c, depth)?;
        }
        Ok(())
    }

    /// The expressions of a query nested `depth` levels down.
    fn check_query(&mut self, q: &mut Query, depth: u32) -> Result<()> {
        for e in q.exprs_mut() {
            self.check(e, depth)?;
        }
        for rte in &mut q.rtable {
            if let RteKind::Subquery(sq) = &mut rte.kind {
                self.check_query(sq, depth + 1)?;
            }
        }
        for c in &mut q.cte_list {
            self.check_query(&mut c.query, depth + 1)?;
        }
        Ok(())
    }

    /// Which GROUP BY expression `e` (at `depth`) is.
    fn group_index(&self, e: &Expr, depth: u32) -> Option<usize> {
        if depth == 0 {
            return self.groups.iter().position(|g| *g == e);
        }
        self.groups.iter().position(|g| {
            let mut g = (*g).clone();
            adjust_levels(&mut g, depth as i32, 0);
            &g == e
        })
    }

    /// `buildGroupedVar`.
    fn group_var(&self, i: usize, depth: u32) -> Expr {
        let g = self.groups[i];
        let mut v =
            crate::analyze::var(self.grti, i as i16 + 1, g.typ(), g.typmod(), g.collation());
        if let Expr::Var(v) = &mut v {
            v.varlevelsup = depth;
            // a column some grouping set leaves out is nulled by grouping
            if !self.q.grouping_sets.is_empty() && !self.common.iter().any(|c| std::ptr::eq(*c, g))
            {
                v.varnullingrels.insert(self.grti);
            }
        }
        v
    }

    /// An ungrouped local column is an error unless it is functionally
    /// dependent on the grouping; `Some(i)`: it is GROUP BY item `i`.
    fn check_var(&mut self, v: &Var, depth: u32) -> Result<Option<usize>> {
        let grouped = |g: &&Expr| matches!(g, Expr::Var(g) if g.varno == v.varno && g.varattno == v.varattno && g.varlevelsup == 0);
        if !self.non_var
            && let Some(i) = self.groups.iter().position(grouped)
        {
            return Ok(Some(i));
        }
        if self.func_grouped.contains(&v.varno) {
            return Ok(None);
        }
        let rte = self.q.rte(v.varno);
        if let RteKind::Relation { relid, .. } = rte.kind
            && let Some(pk) = self.functional_grouping(relid, v.varno)
        {
            self.deps.push(pk);
            self.func_grouped.push(v.varno);
            return Ok(None);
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
            let e = error!(
                sqlstate::GROUPING_ERROR,
                "column \"%s.%s\" must appear in the GROUP BY clause or be used in an aggregate function",
                &rte.eref.aliasname,
                attname
            );
            if self.in_direct {
                e.detail(
                    "Direct arguments of an ordered-set aggregate must use only grouped columns.",
                    vec![],
                )
            } else {
                e
            }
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
    fn functional_grouping(&self, relid: storage::Oid, varno: usize) -> Option<storage::Oid> {
        // get_primary_key_attnos(deferrableOk = false)
        let pk = self
            .cx
            .cat
            .constraints_of(relid)
            .find(|c| c.contype == b'p')?;
        if pk.condeferrable {
            return None;
        }
        let keys = pk.conkey.as_deref().unwrap_or_default();
        (!keys.is_empty()
            && keys.iter().all(|k| {
                self.common
                    .iter()
                    .any(|g| matches!(g, Expr::Var(g) if g.varno == varno && g.varattno == *k))
            }))
        .then_some(pk.oid)
    }
}
