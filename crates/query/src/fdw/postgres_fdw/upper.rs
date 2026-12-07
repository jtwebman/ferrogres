//! ORDER BY and LIMIT pushdown into a scan or join doing the whole query
//! level (postgres_fdw.c `add_foreign_ordered_paths`,
//! `add_foreign_final_paths`, `estimate_path_cost_size` with pathkeys
//! and LIMIT; deparse.c `appendOrderByClause`, `appendLimitClause`).

use super::deparse::{self, Ctx, Expr2Sql};
use crate::fdw::FinalRel;
use crate::nodes::ForeignScan;
use crate::plan::cost::clamp_row_est;

/// `DEFAULT_FDW_SORT_MULTIPLIER`.
const SORT_MULTIPLIER: f64 = 1.2;

/// The scan doing `f`'s ORDER BY and LIMIT too, and its costs; `None` if
/// it can't.
// matches contrib/postgres_fdw/postgres_fdw.c add_foreign_final_paths
pub(super) fn push_final(f: &FinalRel) -> Option<(ForeignScan, (f64, f64, f64))> {
    let scan = f.scan;
    let p = &scan.private;
    let subqs = super::join::decode_subqs(p.get(8).map_or("", String::as_str));
    let o = super::rel_options(f.cat, f.relid);
    let cx = Ctx {
        cat: f.cat,
        xact: None,
        relid: f.relid,
        exts: &o.extensions,
        qualify: 0,
        rels: f.rels,
        subqs: &subqs,
        upper: f.group_sorted.is_some(),
    };
    // is_foreign_pathkey: the sort expressions and operators can run remotely
    for s in &f.sort {
        if !deparse::is_foreign_expr(&cx, s.expr) || s.sortop >= 10000 {
            return None;
        }
    }
    let limit = match f.limit {
        // ifpinfo->local_conds; WITH TIES isn't shipped
        Some(_) if f.local || f.ties => return None,
        Some((off, count)) => {
            if !(off.into_iter().chain(count)).all(|e| deparse::is_foreign_expr(&cx, e)) {
                return None;
            }
            Some((off, count))
        }
        None => None,
    };
    let mut params = scan.exprs.clone();
    let sql = &p[0];
    let lock_len: usize = p.get(7).and_then(|l| l.parse().ok()).unwrap_or(0);
    let (body, lock) = sql.split_at(sql.len() - lock_len);
    let mut marks: Vec<(usize, usize)> = (p.get(4).map(String::as_str).unwrap_or(""))
        .split(',')
        .filter_map(|m| {
            let (o, n) = m.split_once(':')?;
            Some((o.parse().ok()?, n.parse().ok()?))
        })
        .collect();
    let mut d = Expr2Sql {
        cx: &cx,
        buf: body.to_string(),
        params: Some(&mut params),
        marks: Vec::new(),
    };
    // appendOrderByClause
    for (k, s) in f.sort.iter().enumerate() {
        d.buf.push_str(if k == 0 { " ORDER BY " } else { ", " });
        d.expr(s.expr);
        d.order_suffix(s.sortop, s.expr.typ(), s.nulls_first);
    }
    // appendLimitClause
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
    let new_sql = d.buf;
    marks.extend(d.marks);
    // estimate_path_cost_size: the costs before the transfer, sorted
    let cp = f.cp;
    let (startup, total, rows) = f.cost;
    let per_row = o.fdw_tuple_cost + cp.cpu_tuple_cost;
    let mut bare_startup = startup - o.fdw_startup_cost;
    let mut run = total - o.fdw_startup_cost - per_row * rows - bare_startup;
    // a grouping's cached costs and rows retrieved (group.rs)
    let mut retrieved = rows;
    if f.group_sorted.is_some()
        && let Some(c) = p.get(9)
        && let [s, t, r] = c
            .split(':')
            .filter_map(|x| x.parse().ok())
            .collect::<Vec<f64>>()[..]
    {
        (bare_startup, run, retrieved) = (s, t - s, r);
    }
    match f.group_sorted {
        _ if f.sort.is_empty() => {}
        // adjust_foreign_grouping_path_cost
        Some(false) => {
            let limit_tuples = f.limit_est.1 + f.limit_est.0.max(0.0);
            let bound = (limit.is_some() && f.limit_est.1 > 0.0).then_some(limit_tuples);
            let e = cp.sort(
                crate::plan::cost::Est {
                    startup: 0.0,
                    total: bare_startup + run,
                    rows: retrieved,
                    width: f.width,
                },
                bound,
            );
            (bare_startup, run) = (e.startup, e.total - e.startup);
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
        let (offset_est, count_est) = f.limit_est;
        let input_rows = rows;
        if offset_est != 0.0 {
            let mut off_rows = if offset_est > 0.0 {
                offset_est
            } else {
                clamp_row_est(input_rows * 0.10)
            };
            off_rows = off_rows.min(out_rows);
            if out_rows > 0.0 {
                bare_startup += (bare_total - bare_startup) * off_rows / out_rows;
            }
            out_rows = clamp_row_est(out_rows - off_rows);
        }
        if count_est != 0.0 {
            let mut count_rows = if count_est > 0.0 {
                count_est
            } else {
                clamp_row_est(input_rows * 0.10)
            };
            count_rows = count_rows.min(out_rows);
            if input_rows > 0.0 {
                bare_total = bare_startup + (bare_total - bare_startup) * count_rows / input_rows;
            }
            out_rows = count_rows;
        }
        retrieved = out_rows;
    }
    let new_startup = bare_startup + o.fdw_startup_cost;
    let mut new_total = bare_total + o.fdw_startup_cost + per_row * retrieved;
    // (prefer the remote LIMIT: the local one doesn't count the rows
    // fetched in vain)
    let limit_tuples = f.limit_est.1 + f.limit_est.0.max(0.0);
    if limit.is_some() && f.limit_est.1 > 0.0 && limit_tuples < rows && rows > 0.0 {
        new_total -= (new_total - new_startup) * 0.05 * (rows - limit_tuples) / rows;
    }
    let mut private = p.clone();
    private[0] = new_sql;
    if private.len() > 4 {
        private[4] = (marks.iter())
            .map(|(o, n)| format!("{o}:{n}"))
            .collect::<Vec<_>>()
            .join(",");
    }
    Some((
        ForeignScan {
            private,
            exprs: params,
            operation: None,
            remote: scan.remote.clone(),
            cost: Some((new_startup, new_total, out_rows)),
            sorted: scan.sorted || !f.sort.is_empty(),
            async_capable: false,
        },
        (new_startup, new_total, out_rows),
    ))
}
