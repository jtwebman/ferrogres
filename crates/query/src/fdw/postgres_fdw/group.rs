//! Aggregate pushdown: the grouping of a scan or join done by the remote
//! server (postgres_fdw.c `add_foreign_grouping_paths`,
//! `foreign_grouping_ok`, `estimate_path_cost_size` of an upper
//! relation; deparse.c `deparseSelectStmtForRel` of one,
//! `appendGroupByClause`).

use super::deparse::{self, Ctx, Expr2Sql};
use crate::fdw::{GroupPlan, GroupRel};
use crate::nodes::{Expr, ForeignScan};
use crate::plan::cost::clamp_row_est;

/// `pull_var_clause(PVC_INCLUDE_AGGREGATES)`: the aggregates (and
/// GROUPING()s) and the Vars outside them.
fn aggs_and_vars<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    match e {
        Expr::Aggref(a) if a.agglevelsup == 0 => out.push(e),
        Expr::GroupingFunc(_) => out.push(e),
        Expr::Var(v) if v.varlevelsup == 0 => out.push(e),
        _ => e.children().into_iter().for_each(|c| aggs_and_vars(c, out)),
    }
}

/// `add_to_flat_tlist` of one expression.
fn add_flat(tlist: &mut Vec<(Expr, u32)>, e: &Expr) {
    if !tlist.iter().any(|(t, _)| t == e) {
        tlist.push((e.clone(), 0));
    }
}

/// The grouping done remotely, if it can be: its scan, target list,
/// local HAVING conditions and costs.
// matches contrib/postgres_fdw/postgres_fdw.c add_foreign_grouping_paths
pub(super) fn push_group(g: &GroupRel) -> Option<GroupPlan> {
    // (local_conds of the input: applied before the grouping)
    if g.local {
        return None;
    }
    let scan = g.scan;
    let p = &scan.private;
    let subqs = super::join::decode_subqs(p.get(8).map_or("", String::as_str));
    let o = super::rel_options(g.cat, g.relid);
    let join = g.rels.len() > 1;
    let cx = Ctx {
        cat: g.cat,
        xact: None,
        relid: g.relid,
        exts: &o.extensions,
        qualify: 0,
        rels: if join { g.rels } else { &[] },
        subqs: &subqs,
        upper: true,
    };
    let ok = |e: &Expr| deparse::is_foreign_expr(&cx, e);
    let param = |e: &Expr| deparse::is_foreign_param(&cx, e);
    // foreign_grouping_ok: the target list sent, with each GROUP BY
    // item's ref
    let mut tlist: Vec<(Expr, u32)> = Vec::new();
    for &(e, sgref) in &g.target {
        if sgref > 0 {
            if !ok(e) || param(e) {
                return None;
            }
            tlist.push((e.clone(), sgref));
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
    let (remote, local): (Vec<Expr>, Vec<Expr>) = g.having.iter().cloned().partition(|c| ok(c));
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
    let mut params = scan.exprs.clone();
    let mut d = Expr2Sql {
        cx: &cx,
        buf: String::from("SELECT "),
        params: Some(&mut params),
        marks: Vec::new(),
    };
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
    let old_marks = (p.get(4).map(String::as_str).unwrap_or(""))
        .split(',')
        .filter_map(|m| {
            let (o, n) = m.split_once(':')?;
            Some((o.parse::<usize>().ok()? + at - from_at, n.parse().ok()?))
        });
    d.marks.extend(old_marks);
    // appendGroupByClause: every GROUP BY item, by its column number
    for (k, r) in g.group.iter().enumerate() {
        d.buf.push_str(if k == 0 { " GROUP BY " } else { ", " });
        let n = tlist.iter().position(|(_, s)| s == r)? + 1;
        d.buf.push_str(&n.to_string());
    }
    if !remote.is_empty() {
        d.buf.push_str(" HAVING ");
        d.conditions(&remote);
    }
    let new_sql = d.buf;
    let marks = d.marks;
    // estimate_path_cost_size of the grouping relation
    let cp = g.cp;
    let (startup, total, input_rows) = g.cost;
    let per_row = o.fdw_tuple_cost + cp.cpu_tuple_cost;
    let in_startup = startup - o.fdw_startup_cost;
    let in_total = total - o.fdw_startup_cost - per_row * input_rows;
    let groups = g.groups;
    let sel = |l: &[Expr]| g.est.selectivity(&l.iter().collect::<Vec<_>>(), g.lvl);
    let (retrieved, rows) = if g.having.is_empty() {
        (groups, groups)
    } else {
        let retrieved = clamp_row_est(groups * sel(&remote));
        (retrieved, clamp_row_est(retrieved * sel(&local)))
    };
    let mut rel_startup = in_startup
        + g.input_target.startup
        + g.trans.startup
        + g.trans.per_tuple * input_rows
        + g.fin.startup
        + cp.cpu_operator_cost * g.ngroup_cols as f64 * input_rows;
    let mut run = (in_total - in_startup)
        + g.input_target.per_tuple * input_rows
        + g.fin.per_tuple * groups
        + cp.cpu_tuple_cost * groups;
    if !g.having.is_empty() {
        let qc = |l: &[Expr]| cp.qual_cost(g.cat, l, &|_| Default::default());
        let (rc, lc) = (qc(&remote), qc(&local));
        rel_startup += rc.startup + lc.startup;
        run += rc.per_tuple * groups + lc.per_tuple * retrieved;
    }
    rel_startup += g.target_cost.startup;
    run += g.target_cost.per_tuple * rows;
    let rel_total = rel_startup + run;
    let new_startup = rel_startup + o.fdw_startup_cost;
    let new_total = rel_total + o.fdw_startup_cost + per_row * retrieved;
    let name = if join {
        p.get(5).cloned().unwrap_or_default()
    } else {
        g.rels.first().map_or(0, |r| r.0).to_string()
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
        (marks.iter())
            .map(|(o, n)| format!("{o}:{n}"))
            .collect::<Vec<_>>()
            .join(","),
        format!("Aggregate on ({name})"),
        types.join(","),
        "0".into(),
        p.get(8).cloned().unwrap_or_default(),
        // (the grouping's costs before the transfer, and the rows
        // retrieved, for an ORDER BY or LIMIT pushed on top)
        format!("{rel_startup}:{rel_total}:{retrieved}"),
    ];
    Some(GroupPlan {
        scan: ForeignScan {
            private,
            exprs: params,
            operation: None,
            remote: Vec::new(),
            cost: None,
            sorted: false,
            async_capable: false,
        },
        tlist: tlist.into_iter().map(|(e, _)| e).collect(),
        local,
        cost: (new_startup, new_total, rows),
    })
}
