//! Upper relation pushdown into a scan or join doing the whole query
//! level: the grouping (postgres_fdw.c `add_foreign_grouping_paths`,
//! `foreign_grouping_ok`; deparse.c `appendGroupByClause`) and the ORDER
//! BY and LIMIT (`add_foreign_ordered_paths`, `add_foreign_final_paths`;
//! `appendOrderByClause`, `appendLimitClause`), with
//! `estimate_path_cost_size` of each.
//!
//! The paths carry their finished plan ([`fdw::RelPlan`] as the
//! [`fdw::PathState`]).

use super::deparse::{self, Ctx, Expr2Sql};
use super::{RelOptions, SORT_MULTIPLIER, marks_text, parse_marks, rel_options};
use ext::fdw::{self, Expr, ForeignTable};
use ext::{Cx, Result};
use std::rc::Rc;

/// What both stages read from the relation below.
struct Input {
    o: RelOptions,
    /// A join's base relations (one table: none, its columns unqualified).
    rels: Vec<(usize, ForeignTable)>,
    subqs: Vec<deparse::Subq>,
}

fn input(cx: &dyn Cx, u: &fdw::UpperRel) -> Option<Input> {
    let (_, t) = u.relations.first()?;
    let p = &u.input.private;
    Some(Input {
        o: rel_options(cx, t),
        rels: match u.relations.len() {
            1 => Vec::new(),
            _ => (u.relations.iter())
                .map(|(r, t)| (*r, (*t).clone()))
                .collect(),
        },
        subqs: super::join::decode_subqs(p.get(8).map_or("", String::as_str)),
    })
}

fn with_plan(path: fdw::ForeignPath, plan: fdw::RelPlan) -> fdw::ForeignPath {
    fdw::ForeignPath {
        state: Some(fdw::PathState(Rc::new(plan))),
        ..path
    }
}

/// `pull_var_clause(PVC_INCLUDE_AGGREGATES)`: the aggregates (and
/// GROUPING()s) and the Vars outside them.
fn aggs_and_vars<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    match e {
        Expr::Aggref(a) if a.levelsup == 0 => out.push(e),
        Expr::Grouping => out.push(e),
        Expr::Var(v) if v.levelsup == 0 => out.push(e),
        _ => e.children().into_iter().for_each(|c| aggs_and_vars(c, out)),
    }
}

/// `add_to_flat_tlist` of one expression.
fn add_flat(tlist: &mut Vec<(Expr, u32)>, e: &Expr) {
    if !tlist.iter().any(|(t, _)| t == e) {
        tlist.push((e.clone(), 0));
    }
}

/// The grouping done remotely, if it can be.
// matches contrib/postgres_fdw/postgres_fdw.c add_foreign_grouping_paths
pub(super) fn push_group(cx: &dyn Cx, u: &fdw::UpperRel) -> Option<fdw::ForeignPath> {
    // (local_conds of the input: applied before the grouping)
    if u.input_local_quals {
        return None;
    }
    let inp = input(cx, u)?;
    let p = &u.input.private;
    let (rti, table) = u.relations.first()?;
    let join = !inp.rels.is_empty();
    let dcx = Ctx {
        rels: &inp.rels,
        subqs: &inp.subqs,
        upper: true,
        ..Ctx::new(cx, table, &inp.o.extensions)
    };
    let ok = |e: &Expr| deparse::is_foreign_expr(&dcx, e);
    let param = |e: &Expr| deparse::is_foreign_param(&dcx, e);
    // foreign_grouping_ok: the target list sent, with each GROUP BY
    // item's ref
    let mut tlist: Vec<(Expr, u32)> = Vec::new();
    for (e, sgref) in u.target {
        if *sgref > 0 {
            if !ok(e) || param(e) {
                return None;
            }
            tlist.push((e.clone(), *sgref));
        } else if ok(e) && !param(e) {
            add_flat(&mut tlist, e);
        } else {
            let mut found = Vec::new();
            aggs_and_vars(e, &mut found);
            if !found.iter().all(|x| ok(x)) {
                return None;
            }
            for a in found.into_iter().filter(|x| !matches!(x, Expr::Var(_))) {
                add_flat(&mut tlist, a);
            }
        }
    }
    let (remote, local): (Vec<Expr>, Vec<Expr>) = u.having.iter().cloned().partition(|c| ok(c));
    for c in &local {
        let mut found = Vec::new();
        aggs_and_vars(c, &mut found);
        for a in found.into_iter().filter(|x| !matches!(x, Expr::Var(_))) {
            if !ok(a) {
                return None;
            }
            add_flat(&mut tlist, a);
        }
    }
    // deparseSelectStmtForRel: the input's FROM and WHERE clauses
    let sql = p.first()?;
    let lock_len: usize = p.get(7).and_then(|l| l.parse().ok()).unwrap_or(0);
    let body = &sql[..sql.len() - lock_len];
    // (ponytail: the input's select list is plain columns, so its first
    // " FROM " starts the FROM clause)
    let from_at = body.find(" FROM ")?;
    let mut params = u.input_exprs.to_vec();
    let mut d = Expr2Sql::new(&dcx, String::from("SELECT "), Some(&mut params));
    for (k, (e, _)) in tlist.iter().enumerate() {
        if k > 0 {
            d.buf.push_str(", ");
        }
        d.expr(e);
    }
    if tlist.is_empty() {
        d.buf.push_str("NULL");
    }
    let at = d.buf.len();
    d.buf.push_str(&body[from_at..]);
    let old_marks = parse_marks(p.get(4).map_or("", String::as_str));
    d.marks
        .extend(old_marks.into_iter().map(|(o, n)| (o + at - from_at, n)));
    // appendGroupByClause: every GROUP BY item, by its column number
    for (k, r) in u.group.iter().enumerate() {
        d.buf.push_str(if k == 0 { " GROUP BY " } else { ", " });
        let n = tlist.iter().position(|(_, s)| s == r)? + 1;
        d.buf.push_str(&n.to_string());
    }
    if !remote.is_empty() {
        d.buf.push_str(" HAVING ");
        d.conditions(&remote);
    }
    let (new_sql, marks) = (d.buf, d.marks);
    // estimate_path_cost_size of the grouping relation
    let (o, cp, g) = (&inp.o, &u.costs, &u.group_est);
    let (startup, total) = (u.input.startup_cost, u.input.total_cost);
    let input_rows = u.input.rows.unwrap_or(0.0);
    let per_row = o.fdw_tuple_cost + cp.cpu_tuple_cost;
    let in_startup = startup - o.fdw_startup_cost;
    let in_total = total - o.fdw_startup_cost - per_row * input_rows;
    let groups = g.groups;
    let (retrieved, rows) = if u.having.is_empty() {
        (groups, groups)
    } else {
        let retrieved = fdw::clamp_row_est(groups * u.planner.selectivity(&remote));
        (
            retrieved,
            fdw::clamp_row_est(retrieved * u.planner.selectivity(&local)),
        )
    };
    let mut rel_startup = in_startup
        + g.input_target.startup
        + g.trans.startup
        + g.trans.per_tuple * input_rows
        + g.fin.startup
        + cp.cpu_operator_cost * g.keys as f64 * input_rows;
    let mut run = (in_total - in_startup)
        + g.input_target.per_tuple * input_rows
        + g.fin.per_tuple * groups
        + cp.cpu_tuple_cost * groups;
    if !u.having.is_empty() {
        let (rc, lc) = (u.planner.qual_cost(&remote), u.planner.qual_cost(&local));
        rel_startup += rc.startup + lc.startup;
        run += rc.per_tuple * groups + lc.per_tuple * retrieved;
    }
    rel_startup += g.target.startup;
    run += g.target.per_tuple * rows;
    let rel_total = rel_startup + run;
    let new_startup = rel_startup + o.fdw_startup_cost;
    let new_total = rel_total + o.fdw_startup_cost + per_row * retrieved;
    let name = match join {
        true => p.get(5).cloned().unwrap_or_default(),
        false => rti.to_string(),
    };
    let types: Vec<String> = (tlist.iter())
        .map(|(e, _)| format!("{}:{}", e.typ(), e.typmod()))
        .collect();
    let private = vec![
        new_sql,
        String::new(),
        p.get(2)
            .cloned()
            .unwrap_or_else(|| o.fetch_size.to_string()),
        String::new(),
        marks_text(&marks),
        format!("Aggregate on ({name})"),
        types.join(","),
        "0".into(),
        p.get(8).cloned().unwrap_or_default(),
        // (the grouping's costs before the transfer, and the rows
        // retrieved, for an ORDER BY or LIMIT pushed on top)
        format!("{rel_startup}:{rel_total}:{retrieved}"),
    ];
    let plan = fdw::RelPlan {
        local_quals: local,
        private,
        exprs: params,
        tlist: tlist.into_iter().map(|(e, _)| e).collect(),
    };
    let path = fdw::ForeignPath {
        startup_cost: new_startup,
        total_cost: new_total,
        rows: Some(rows),
        ..Default::default()
    };
    Some(with_plan(path, plan))
}

/// The scan doing the ORDER BY and LIMIT too, and its costs; none if it
/// can't.
// matches contrib/postgres_fdw/postgres_fdw.c add_foreign_final_paths
pub(super) fn push_final(cx: &dyn Cx, u: &fdw::UpperRel) -> Result<Vec<fdw::ForeignPath>> {
    let Some(inp) = input(cx, u) else {
        return Ok(Vec::new());
    };
    let table = u.relations[0].1;
    let p = &u.input.private;
    let dcx = Ctx {
        rels: &inp.rels,
        subqs: &inp.subqs,
        upper: u.group_sorted.is_some(),
        ..Ctx::new(cx, table, &inp.o.extensions)
    };
    // is_foreign_pathkey: the sort expressions and operators can run remotely
    let mut sort = Vec::new();
    for k in u.sort {
        match k.members.first() {
            Some(e)
                if deparse::is_foreign_expr(&dcx, e)
                    && dcx.shippable(k.sortop, deparse::PG_OPERATOR) =>
            {
                sort.push((e, k.sortop, k.nulls_first))
            }
            _ => return Ok(Vec::new()),
        }
    }
    let limit = match u.limit {
        // ifpinfo->local_conds
        Some(_) if u.input_local_quals => return Ok(Vec::new()),
        Some((off, count)) => {
            if !(off.into_iter().chain(count)).all(|e| deparse::is_foreign_expr(&dcx, e)) {
                return Ok(Vec::new());
            }
            Some((off, count))
        }
        None => None,
    };
    let Some(sql) = p.first() else {
        return Ok(Vec::new());
    };
    let mut params = u.input_exprs.to_vec();
    let lock_len: usize = p.get(7).and_then(|l| l.parse().ok()).unwrap_or(0);
    let (body, lock) = sql.split_at(sql.len() - lock_len);
    let mut marks = parse_marks(p.get(4).map_or("", String::as_str));
    // appendOrderByClause, appendLimitClause after `body`, then `lock`
    let tail = |body: &str, params: Option<&mut Vec<Expr>>| {
        let mut d = Expr2Sql::new(&dcx, body.to_string(), params);
        for (k, (e, sortop, nulls_first)) in sort.iter().enumerate() {
            d.buf.push_str(if k == 0 { " ORDER BY " } else { ", " });
            d.expr(e);
            d.order_suffix(*sortop, e.typ(), *nulls_first);
        }
        if let Some((off, count)) = limit {
            if let Some(c) = count {
                d.buf.push_str(" LIMIT ");
                d.expr(c);
            }
            if let Some(o) = off {
                d.buf.push_str(" OFFSET ");
                d.expr(o);
            }
        }
        d.buf.push_str(lock);
        (d.buf, d.marks)
    };
    let (new_sql, new_marks) = tail(body, Some(&mut params));
    marks.extend(new_marks);
    // (a base relation scan's EXPLAIN for use_remote_estimate, with
    // placeholders for the `$n`)
    let base_scan = inp.rels.is_empty() && u.group_sorted.is_none();
    let explain = (p.get(9).filter(|e| !e.is_empty() && base_scan))
        .map(|e| tail(&e[..e.len() - lock_len], None).0);
    let (o, cp) = (&inp.o, &u.costs);
    let (startup, total) = (u.input.startup_cost, u.input.total_cost);
    let rows = u.input.rows.unwrap_or(0.0);
    let width = u.input.width.unwrap_or(0);
    let per_row = o.fdw_tuple_cost + cp.cpu_tuple_cost;
    let limit_tuples = u.limit_est.1 + u.limit_est.0.max(0.0);
    let remote_est = match o.use_remote_estimate && base_scan && !u.input_local_quals {
        true => {
            let sql = explain.clone().unwrap_or_else(|| new_sql.clone());
            // ponytail: as the current user, not the input's view owner
            super::remote_estimate(cx, u.planner, table, 0, &sql)?
        }
        false => None,
    };
    let path = match remote_est {
        Some(r) => {
            let mut path = super::add_transfer(o, cp, r.rows, r.startup, r.total);
            path.rows = Some(fdw::clamp_row_est(r.rows));
            path.width = Some(r.width);
            path
        }
        None => {
            // estimate_path_cost_size: the costs before the transfer, sorted
            let mut bare_startup = startup - o.fdw_startup_cost;
            let mut run = total - o.fdw_startup_cost - per_row * rows - bare_startup;
            // a grouping's cached costs and rows retrieved (push_group)
            let mut retrieved = rows;
            if u.group_sorted.is_some()
                && let Some(c) = p.get(9)
                && let [s, t, r] = c
                    .split(':')
                    .filter_map(|x| x.parse().ok())
                    .collect::<Vec<f64>>()[..]
            {
                (bare_startup, run, retrieved) = (s, t - s, r);
            }
            match u.group_sorted {
                _ if sort.is_empty() => {}
                // adjust_foreign_grouping_path_cost
                Some(false) => {
                    let bound = (limit.is_some() && u.limit_est.1 > 0.0).then_some(limit_tuples);
                    let (s, t) = u
                        .planner
                        .sort_cost(bare_startup + run, retrieved, width, bound);
                    (bare_startup, run) = (s, t - s);
                }
                Some(true) => {
                    let m = 1.0 + (SORT_MULTIPLIER - 1.0) * 0.25;
                    bare_startup *= m;
                    run *= m;
                }
                None => {
                    bare_startup *= SORT_MULTIPLIER;
                    run *= SORT_MULTIPLIER;
                }
            }
            let mut bare_total = bare_startup + run;
            let mut out_rows = rows;
            if limit.is_some() {
                // adjust_limit_rows_costs
                let (offset_est, count_est) = u.limit_est;
                let input_rows = rows;
                if offset_est != 0.0 {
                    let mut off_rows = if offset_est > 0.0 {
                        offset_est
                    } else {
                        fdw::clamp_row_est(input_rows * 0.10)
                    };
                    off_rows = off_rows.min(out_rows);
                    if out_rows > 0.0 {
                        bare_startup += (bare_total - bare_startup) * off_rows / out_rows;
                    }
                    out_rows = fdw::clamp_row_est(out_rows - off_rows);
                }
                if count_est != 0.0 {
                    let mut count_rows = if count_est > 0.0 {
                        count_est
                    } else {
                        fdw::clamp_row_est(input_rows * 0.10)
                    };
                    count_rows = count_rows.min(out_rows);
                    if input_rows > 0.0 {
                        bare_total =
                            bare_startup + (bare_total - bare_startup) * count_rows / input_rows;
                    }
                    out_rows = count_rows;
                }
                retrieved = out_rows;
            }
            let new_startup = bare_startup + o.fdw_startup_cost;
            let mut new_total = bare_total + o.fdw_startup_cost + per_row * retrieved;
            // (prefer the remote LIMIT: the local one doesn't count the rows
            // fetched in vain)
            if limit.is_some() && u.limit_est.1 > 0.0 && limit_tuples < rows && rows > 0.0 {
                new_total -= (new_total - new_startup) * 0.05 * (rows - limit_tuples) / rows;
            }
            fdw::ForeignPath {
                startup_cost: new_startup,
                total_cost: new_total,
                rows: Some(out_rows),
                ..Default::default()
            }
        }
    };
    let mut private = p.clone();
    private[0] = new_sql;
    if let Some(e) = explain {
        private[9] = e;
    }
    if private.len() > 4 {
        private[4] = marks_text(&marks);
    }
    let plan = fdw::RelPlan {
        private,
        exprs: params,
        ..Default::default()
    };
    Ok(vec![with_plan(path, plan)])
}
