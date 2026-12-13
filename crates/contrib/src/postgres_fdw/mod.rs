//! contrib/postgres_fdw (matches contrib/postgres_fdw/postgres_fdw.c):
//! foreign tables on another PostgreSQL server through [`pgclient`], on
//! the extension API's [`fdw::Fdw`] and [`ext::hooks::XactHook`].
//!
//! Scans push down the conditions [`deparse::is_foreign_expr`] accepts
//! and read the rows through a cursor, `fetch_size` at a time; joins of
//! one server's tables, groupings, ORDER BY and LIMIT go to the remote
//! server too ([`join`], [`upper`]); INSERT/UPDATE/DELETE run as prepared
//! statements, or as one remote statement ([`modify`]).

mod connection;
mod deparse;
mod import;
mod join;
mod modify;
mod option;
mod stats;
mod upper;

use connection::PgConn;
use deparse::{Ctx, Expr2Sql};
use ext::fdw::{self, Expr, ForeignTable, PathKey};
use ext::hooks::{ExplainState, GucContext, GucDef, GucKind, GucUnit};
use ext::{Cx, Datum, Function, Library, Oid, Registry, Result, Rows, args, error, sqlstate};
use pgclient::Status;
use std::collections::VecDeque;
use std::rc::Rc;

pub const LIBRARY: Library = Library {
    name: "postgres_fdw",
    register,
};

static APPLICATION_NAME: GucDef = GucDef {
    name: "postgres_fdw.application_name",
    short_desc: "Sets the application name to be used on the remote server.",
    long_desc: None,
    context: GucContext::Userset,
    unit: GucUnit::None,
    flags: 0,
    kind: GucKind::Str {
        boot: None,
        check: None,
    },
};

fn register(r: &mut Registry) {
    r.add("postgres_fdw_handler", Function::Fdw(&PostgresFdw));
    r.add(
        "postgres_fdw_validator",
        Function::WithCx(option::validator),
    );
    r.add(
        "postgres_fdw_get_connections",
        Function::WithCxSet(|cx, _| get_connections(cx, false)),
    );
    r.add(
        "postgres_fdw_get_connections_1_2",
        Function::WithCxSet(|cx, _| get_connections(cx, true)),
    );
    r.add("postgres_fdw_disconnect", Function::WithCx(disconnect));
    r.add("postgres_fdw_disconnect_all", Function::WithCx(disconnect));
    r.add("postgres_fdw_connection", Function::WithCx(fdw_connection));
    r.guc(&APPLICATION_NAME);
    r.reserve_guc_prefix("postgres_fdw");
    r.xact_hook(&connection::XactCallback);
}

const DEFAULT_FDW_STARTUP_COST: f64 = 100.0;
const DEFAULT_FDW_TUPLE_COST: f64 = 0.2;
/// `DEFAULT_FDW_SORT_MULTIPLIER`.
const SORT_MULTIPLIER: f64 = 1.2;
const TID: Oid = 27;

/// The options of a foreign table's server and the table itself
/// (`apply_server_options`, `apply_table_options`).
#[derive(Clone, Debug)]
struct RelOptions {
    fdw_startup_cost: f64,
    fdw_tuple_cost: f64,
    fetch_size: usize,
    batch_size: usize,
    extensions: Vec<Oid>,
    async_capable: bool,
    use_remote_estimate: bool,
}

fn rel_options(cx: &dyn Cx, t: &ForeignTable) -> RelOptions {
    let mut o = RelOptions {
        fdw_startup_cost: DEFAULT_FDW_STARTUP_COST,
        fdw_tuple_cost: DEFAULT_FDW_TUPLE_COST,
        fetch_size: 100,
        batch_size: 1,
        extensions: Vec::new(),
        async_capable: false,
        use_remote_estimate: false,
    };
    let b = |k: &str, v: &str| option::def_bool(k, v).unwrap_or(false);
    for (k, v) in t.server.options.iter().chain(&t.options) {
        let real = |d: f64| option::parse_real(v).unwrap_or(d);
        match k.as_str() {
            "fdw_startup_cost" => o.fdw_startup_cost = real(o.fdw_startup_cost),
            "fdw_tuple_cost" => o.fdw_tuple_cost = real(o.fdw_tuple_cost),
            "fetch_size" => o.fetch_size = v.trim().parse().unwrap_or(o.fetch_size),
            "batch_size" => o.batch_size = v.trim().parse().unwrap_or(o.batch_size),
            "async_capable" => o.async_capable = b(k, v),
            "use_remote_estimate" => o.use_remote_estimate = b(k, v),
            "extensions" => o.extensions = option::extension_list(cx, v, false).unwrap_or_default(),
            _ => {}
        }
    }
    o
}

struct PostgresFdw;

/// The quals of a scan the remote server can check, and the others (by
/// index): an outer Var that isn't a parameter stays local.
fn classify(dcx: &Ctx, quals: &[Expr]) -> (Vec<usize>, Vec<usize>) {
    (0..quals.len()).partition(|&i| {
        let q = &quals[i];
        !q.vars().iter().any(|v| v.levelsup > 0) && deparse::is_foreign_expr(dcx, q)
    })
}

fn pick(quals: &[Expr], idx: &[usize]) -> Vec<Expr> {
    idx.iter().map(|&i| quals[i].clone()).collect()
}

/// A sorted path's ORDER BY from `keys` (`is_foreign_pathkey`): each
/// key's first member the remote server can sort by, with a built-in
/// sort operator; `None` if a key has none.
fn sort_order(dcx: &Ctx, keys: &[PathKey], hidden: &[usize]) -> Option<Vec<(Expr, Oid, bool)>> {
    (keys.iter())
        .map(|k| {
            let em = k.members.iter().find(|e| {
                e.vars().iter().all(|v| !hidden.contains(&v.rti))
                    && deparse::is_foreign_expr(dcx, e)
            })?;
            // (is_foreign_pathkey's opfamily test; ponytail: the sort
            // operator's own, which an extension holds with its family)
            (dcx.shippable(k.sortop, deparse::PG_OPERATOR))
                .then(|| (em.clone(), k.sortop, k.nulls_first))
        })
        .collect()
}

fn lock_clause(l: fdw::RowLock) -> &'static str {
    match l {
        fdw::RowLock::None => "",
        fdw::RowLock::Share => " FOR SHARE",
        fdw::RowLock::Update => " FOR UPDATE",
    }
}

fn csv<T: ToString>(v: &[T]) -> String {
    v.iter().map(T::to_string).collect::<Vec<_>>().join(",")
}

fn parse_csv(s: &str) -> Vec<i16> {
    s.split(',').filter_map(|a| a.parse().ok()).collect()
}

fn marks_text(marks: &[(usize, usize)]) -> String {
    (marks.iter())
        .map(|(o, n)| format!("{o}:{n}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn parse_marks(s: &str) -> Vec<(usize, usize)> {
    (s.split(','))
        .filter_map(|m| {
            let (o, n) = m.split_once(':')?;
            Some((o.parse().ok()?, n.parse().ok()?))
        })
        .collect()
}

/// A base relation scan's remote query (`deparseSelectSql`, the WHERE
/// clause, `appendOrderByClause`, `deparseLockingClause`).
struct BaseSql {
    sql: String,
    retrieved: Vec<i16>,
    /// The WHERE clause (for a direct modify).
    where_sql: String,
    marks: Vec<(usize, usize)>,
}

fn base_sql(
    dcx: &Ctx,
    attrs: &[i16],
    remote: &[Expr],
    order: &[(Expr, Oid, bool)],
    lock: &str,
    params: Option<&mut Vec<Expr>>,
) -> BaseSql {
    let mut buf = String::from("SELECT ");
    let retrieved = deparse::target_list(dcx, &mut buf, attrs, false);
    buf.push_str(" FROM ");
    buf.push_str(&deparse::relation(dcx.table));
    let mut d = Expr2Sql::new(dcx, buf, params);
    let from_end = d.buf.len();
    if !remote.is_empty() {
        d.buf.push_str(" WHERE ");
        d.conditions(remote);
    }
    let where_sql = d.buf[from_end..].to_string();
    // (a constant key, a UNION ALL member's, isn't sent: appendOrderByClause)
    let order = order
        .iter()
        .filter(|(e, ..)| !matches!(e, Expr::Const { .. }));
    for (k, (e, sortop, nulls_first)) in order.enumerate() {
        d.buf.push_str(if k == 0 { " ORDER BY " } else { ", " });
        d.expr(e);
        d.order_suffix(*sortop, e.typ(), *nulls_first);
    }
    d.buf.push_str(lock);
    BaseSql {
        sql: d.buf,
        retrieved,
        where_sql,
        marks: d.marks,
    }
}

/// The columns a base relation scan fetches: its reltarget's and those
/// the local conditions read (`attrs_used`).
fn scan_attrs(rel: &fdw::ForeignRel, local: &[Expr]) -> Vec<i16> {
    let mut attrs: Vec<i16> = rel.attrs.to_vec();
    for v in local.iter().flat_map(|q| q.vars()) {
        if v.levelsup == 0 && !attrs.contains(&v.attno) {
            attrs.push(v.attno);
        }
    }
    attrs
}

/// `postgresGetForeignPaths`' parameterized path for
/// [`fdw::PathCx::param_clauses`] (the scan's quals split into `base`'s
/// remote and local ones), costed by `estimate_path_cost_size` with
/// `param_join_conds`: only with `use_remote_estimate`, and only if some
/// join clause can go remote (stock collects the outer relations from
/// those).
fn param_path(
    cx: &dyn Cx,
    rel: &fdw::ForeignRel,
    p: &fdw::PathCx,
    o: &RelOptions,
    dcx: &Ctx,
    (remote, local): (&[Expr], &[Expr]),
) -> Result<Option<fdw::ForeignPath>> {
    if !o.use_remote_estimate {
        return Ok(None);
    }
    let (ri, li) = classify(dcx, p.param_clauses);
    if ri.is_empty() {
        return Ok(None);
    }
    let remote: Vec<Expr> = pick(p.param_clauses, &ri)
        .into_iter()
        .chain(remote.iter().cloned())
        .collect();
    let jlocal = pick(p.param_clauses, &li);
    let attrs = scan_attrs(rel, local);
    let sql = base_sql(dcx, &attrs, &remote, &[], lock_clause(rel.lock), None).sql;
    let Some(r) = remote_estimate(cx, p.planner, rel.table, rel.user, &sql)? else {
        return Ok(None);
    };
    let sel = p.planner.selectivity(local) * p.planner.selectivity(&jlocal);
    let (lc, jc) = (p.planner.qual_cost(local), p.planner.qual_cost(&jlocal));
    let mut path = add_transfer(
        o,
        &p.costs,
        r.rows,
        r.startup + lc.startup + jc.startup,
        r.total + (lc.per_tuple + jc.per_tuple) * r.rows,
    );
    path.rows = Some(fdw::clamp_row_est(r.rows * sel));
    path.width = Some(r.width);
    path.required_outer = p.required_outer.to_vec();
    Ok(Some(path))
}

/// `estimate_path_cost_size`'s last step: the connection overhead, the
/// transfer of `retrieved` rows and their local handling.
fn add_transfer(
    o: &RelOptions,
    cp: &fdw::CostParams,
    retrieved: f64,
    startup: f64,
    total: f64,
) -> fdw::ForeignPath {
    fdw::ForeignPath {
        startup_cost: startup + o.fdw_startup_cost,
        total_cost: total
            + o.fdw_startup_cost
            + o.fdw_tuple_cost * retrieved
            + cp.cpu_tuple_cost * retrieved,
        ..Default::default()
    }
}

/// A remote EXPLAIN's top plan node estimates.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RemoteEst {
    rows: f64,
    width: i32,
    startup: f64,
    total: f64,
}

/// `get_remote_estimate`: the remote server's EXPLAIN of `sql` (on the
/// connection of `t`'s server), once per statement planned. `None`
/// without a session (or after an error, which the planner raises).
// matches contrib/postgres_fdw/postgres_fdw.c get_remote_estimate
fn remote_estimate(
    cx: &dyn Cx,
    planner: &dyn fdw::Planner,
    t: &ForeignTable,
    user: Oid,
    sql: &str,
) -> Result<Option<RemoteEst>> {
    if connection::cache(cx).is_err() {
        return Ok(None);
    }
    let sql = format!("EXPLAIN {sql}");
    let ask = || -> Result<RemoteEst> {
        let conn = connection::connect_as(cx, user, t.server.oid, false)?;
        let res = connection::query_rows(&mut conn.borrow_mut(), &sql, cx)?;
        // the topmost plan node's numbers: the last "(" of the first line
        let line = (!res.rows.is_empty())
            .then(|| res.value(0, 0))
            .flatten()
            .unwrap_or_default();
        let parsed = line.rfind('(').and_then(|i| {
            let s = line[i..].strip_prefix("(cost=")?.strip_suffix(')')?;
            let (cost, rest) = s.split_once(" rows=")?;
            let (rows, width) = rest.split_once(" width=")?;
            let (startup, total) = cost.split_once("..")?;
            Some(RemoteEst {
                rows: rows.parse().ok()?,
                width: width.parse().ok()?,
                startup: startup.parse().ok()?,
                total: total.parse().ok()?,
            })
        });
        parsed.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "could not interpret EXPLAIN output: \"%s\"", line
            )
        })
    };
    let mut err = None;
    let v = planner.state(&format!("postgres_fdw:{sql}"), &mut || match ask() {
        Ok(r) => Rc::new(Some(r)),
        Err(e) => {
            err = Some(e);
            Rc::new(None::<RemoteEst>)
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    Ok(v.downcast_ref::<Option<RemoteEst>>().copied().flatten())
}

/// `process_query_params`: the parameters' text (the types' output, as
/// the remote's `$n::type` casts read them).
fn process_query_params(cx: &dyn Cx, params: &[(Oid, Option<Datum>)]) -> Vec<Option<String>> {
    (params.iter())
        .map(|(t, d)| d.as_ref().map(|d| deparse::output(cx, *t, d)))
        .collect()
}

impl fdw::Fdw for PostgresFdw {
    /// `postgresGetForeignRelSize` (the remote estimates: in
    /// [`Self::get_paths`]).
    fn get_rel_size(&self, _cx: &dyn Cx, rel: &fdw::ForeignRel) -> Result<fdw::RelSize> {
        let t = rel.table;
        if t.reltuples < 0.0 {
            // MAXALIGN(SizeofHeapTupleHeader)
            let width = rel.width.max(0) as f64 + 24.0;
            return Ok(fdw::RelSize {
                pages: 10.0,
                tuples: (10.0 * ext::storage::BLCKSZ as f64 / width).floor(),
            });
        }
        Ok(fdw::RelSize {
            tuples: t.reltuples,
            pages: t.relpages as f64,
        })
    }

    /// `postgresGetForeignPaths`, `estimate_path_cost_size` of a base
    /// relation, and `add_paths_with_pathkeys_for_rel`'s sorted paths.
    fn get_paths(
        &self,
        cx: &dyn Cx,
        rel: &fdw::ForeignRel,
        p: &fdw::PathCx,
    ) -> Result<Vec<fdw::ForeignPath>> {
        let t = rel.table;
        let o = rel_options(cx, t);
        let dcx = Ctx::new(cx, t, &o.extensions);
        let (ri, li) = classify(&dcx, rel.quals);
        let (remote, local) = (pick(rel.quals, &ri), pick(rel.quals, &li));
        let local_sel = p.planner.selectivity(&local);
        let local_cost = p.planner.qual_cost(&local);
        if !p.param_clauses.is_empty() {
            return param_path(cx, rel, p, &o, &dcx, (&remote, &local))
                .map(|p| p.into_iter().collect());
        }
        let state = fdw::PathState(join::base(rel, &o, remote.clone(), local.clone(), p));
        let lists = std::iter::once(&[][..]).chain(p.useful_pathkeys.iter().map(Vec::as_slice));
        let mut out = Vec::new();
        for keys in lists {
            let Some(order) = sort_order(&dcx, keys, &[]) else {
                continue;
            };
            let remote_est = match o.use_remote_estimate {
                true => {
                    let attrs = scan_attrs(rel, &local);
                    let lock = lock_clause(rel.lock);
                    let sql = base_sql(&dcx, &attrs, &remote, &order, lock, None).sql;
                    remote_estimate(cx, p.planner, t, rel.user, &sql)?
                }
                false => None,
            };
            let mut path = match remote_est {
                Some(r) => {
                    let mut path = add_transfer(
                        &o,
                        &p.costs,
                        r.rows,
                        r.startup + local_cost.startup,
                        r.total + local_cost.per_tuple * r.rows,
                    );
                    path.rows = Some(fdw::clamp_row_est(r.rows * local_sel));
                    path.width = Some(r.width);
                    path
                }
                None => {
                    let retrieved =
                        fdw::clamp_row_est(p.rows / local_sel).min(p.size.tuples.max(1.0));
                    let mut startup = p.restrict_cost.startup;
                    let mut run = p.costs.seq_page_cost * p.size.pages
                        + (p.costs.cpu_tuple_cost + p.restrict_cost.per_tuple) * p.size.tuples;
                    if !keys.is_empty() {
                        startup *= SORT_MULTIPLIER;
                        run *= SORT_MULTIPLIER;
                    }
                    add_transfer(&o, &p.costs, retrieved, startup, startup + run)
                }
            };
            path.pathkeys = keys.to_vec();
            path.state = Some(state.clone());
            out.push(path);
        }
        Ok(out)
    }

    /// `postgresGetForeignPlan` of a base relation: the conditions that
    /// can run remotely go into the remote query (sorted as `path` is).
    fn get_plan(
        &self,
        cx: &dyn Cx,
        rel: &fdw::ForeignRel,
        path: Option<&fdw::ForeignPath>,
        quals: &[Expr],
    ) -> Result<fdw::ForeignPlan> {
        let t = rel.table;
        let o = rel_options(cx, t);
        let dcx = Ctx::new(cx, t, &o.extensions);
        let (ri, li) = classify(&dcx, quals);
        let (remote, local) = (pick(quals, &ri), pick(quals, &li));
        let keys = path.map(|p| p.pathkeys.as_slice()).unwrap_or_default();
        let order = sort_order(&dcx, keys, &[]).unwrap_or_default();
        let attrs = scan_attrs(rel, &local);
        let lock = lock_clause(rel.lock);
        let mut params = Vec::new();
        let s = base_sql(&dcx, &attrs, &remote, &order, lock, Some(&mut params));
        // (use_remote_estimate's EXPLAIN: placeholders for the `$n`)
        let explain = match params.is_empty() {
            true => String::new(),
            false => base_sql(&dcx, &attrs, &remote, &order, lock, None).sql,
        };
        // (SQL, retrieved attnums, fetch_size, WHERE clause, `$n` marks, a
        // join's relations and output types, the locking clause's length, a
        // join's subqueries, the SQL with placeholders for the `$n` if any)
        let private = vec![
            s.sql,
            csv(&s.retrieved),
            o.fetch_size.to_string(),
            s.where_sql,
            marks_text(&s.marks),
            String::new(),
            String::new(),
            lock.len().to_string(),
            String::new(),
            explain,
        ];
        Ok(fdw::ForeignPlan {
            local_quals: li,
            private,
            exprs: params,
        })
    }

    /// `postgresBeginForeignScan`.
    fn begin_scan(&self, cx: &dyn Cx, scan: &fdw::ScanDesc) -> Result<Box<dyn fdw::ForeignScan>> {
        let t = scan.table;
        let conn = connection::connect_as(cx, scan.user, t.server.oid, false)?;
        let cursor = connection::cursor_number(cx)?;
        let p = scan.private;
        let at = |i: usize| p.get(i).map_or("", String::as_str);
        // a join's: its output columns' types
        let types = Some(at(6)).filter(|t| !t.is_empty()).map(|t| {
            (t.split(',').filter(|s| !s.is_empty()))
                .map(|c| {
                    let (t, m) = c.split_once(':').unwrap_or((c, "-1"));
                    (t.parse().unwrap_or(0), m.parse().unwrap_or(-1))
                })
                .collect()
        });
        Ok(Box::new(Scan {
            types,
            names: scan.columns.to_vec(),
            marks: parse_marks(at(4)),
            conn,
            table: t.clone(),
            sql: at(0).to_string(),
            retrieved: parse_csv(at(1)),
            fetch_size: at(2).parse().unwrap_or(100),
            cursor,
            values: process_query_params(cx, scan.params),
            open: false,
            eof: false,
            rows: VecDeque::new(),
            ctid: None,
        }))
    }

    /// `postgresExplainForeignScan`.
    fn explain_scan(
        &self,
        cx: &dyn Cx,
        scan: &fdw::ScanDesc,
        es: &mut dyn ExplainState,
    ) -> Result<()> {
        if let Some(raw) = scan.private.get(5).filter(|r| !r.is_empty()) {
            let names = join::relations(cx, raw, es);
            es.property_text("Relations", &names);
        }
        if es.verbose()
            && let Some(sql) = scan.private.first()
        {
            es.property_text("Remote SQL", sql);
        }
        Ok(())
    }

    /// `postgresAnalyzeForeignTable`: the remote table's pages
    /// (`deparseAnalyzeSizeSql`).
    fn analyze(&self, cx: &dyn Cx, t: &ForeignTable) -> Result<Option<u32>> {
        let conn = connection::connect_server(cx, t.server.oid, false)?;
        let sql = format!(
            "SELECT pg_catalog.pg_relation_size({}::pg_catalog.regclass) / {}",
            deparse::literal(&deparse::relation(t)),
            ext::storage::BLCKSZ
        );
        let res = connection::query_rows(&mut conn.borrow_mut(), &sql, cx)?;
        Ok(Some(
            res.value(0, 0).and_then(|v| v.parse().ok()).unwrap_or(0),
        ))
    }

    fn import_statistics(
        &self,
        cx: &dyn Cx,
        t: &ForeignTable,
        va_cols: &[String],
        verbose: bool,
    ) -> Result<Option<f64>> {
        stats::import(cx, t, va_cols, verbose)
    }

    /// `postgresAcquireSampleRowsFunc` (`analyze_sampling` off: every row
    /// is fetched, the sample taken locally).
    fn acquire_sample_rows(
        &self,
        cx: &dyn Cx,
        t: &ForeignTable,
        targrows: usize,
    ) -> Result<fdw::Sample> {
        let conn = connection::connect_server(cx, t.server.oid, false)?;
        let o = rel_options(cx, t);
        let dcx = Ctx::new(cx, t, &o.extensions);
        let mut sql = String::from("SELECT ");
        let retrieved = deparse::target_list(&dcx, &mut sql, &deparse::live_columns(t), false);
        sql.push_str(" FROM ");
        sql.push_str(&deparse::relation(t));
        let res = connection::query_rows(&mut conn.borrow_mut(), &sql, cx)?;
        // reservoir sampling (Algorithm R, as file_fdw's)
        let mut rows = Vec::new();
        let mut rng = ((t.relid as u64) << 32) | (std::process::id() as u64) | 1;
        for r in 0..res.rows.len() {
            cx.check_for_interrupts()?;
            let row = make_row(cx, t, &retrieved, &res, r, &[])?.0;
            let total = r as u64 + 1;
            if rows.len() < targrows {
                rows.push(row);
                continue;
            }
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let k = (rng % total) as usize;
            if k < targrows {
                rows[k] = row;
            }
        }
        Ok(fdw::Sample {
            rows,
            total_rows: res.rows.len() as f64,
        })
    }

    fn import_foreign_schema(
        &self,
        cx: &dyn Cx,
        stmt: &fdw::ImportSchema,
    ) -> Option<Result<Vec<String>>> {
        Some(import::import_schema(cx, stmt))
    }

    fn can_modify(&self) -> bool {
        true
    }

    fn plan_modify(&self, cx: &dyn Cx, m: &fdw::ModifyRel) -> Result<Option<Vec<String>>> {
        Ok(Some(modify::plan(cx, m)))
    }

    fn begin_modify(
        &self,
        cx: &dyn Cx,
        table: &ForeignTable,
        op: fdw::Operation,
        private: &[String],
    ) -> Result<Box<dyn fdw::ForeignModify>> {
        modify::begin(cx, table, op, private)
    }

    /// `postgresExplainForeignModify`.
    fn explain_modify(
        &self,
        _cx: &dyn Cx,
        private: &[String],
        es: &mut dyn ExplainState,
    ) -> Result<()> {
        if es.verbose()
            && let Some(sql) = private.first()
        {
            es.property_text("Remote SQL", sql);
            // (not for UPDATE and DELETE, which don't batch)
            if let Some(b) = private.get(5).and_then(|b| b.parse().ok()) {
                es.property_integer("Batch Size", None, b);
            }
        }
        Ok(())
    }

    fn plan_direct_modify(&self, cx: &dyn Cx, d: &fdw::DirectRel) -> Result<Option<Vec<String>>> {
        Ok(modify::plan_direct(cx, d))
    }

    fn begin_direct_modify(
        &self,
        cx: &dyn Cx,
        scan: &fdw::ScanDesc,
    ) -> Result<(u64, Vec<Vec<Option<Datum>>>)> {
        modify::exec_direct(cx, scan)
    }

    fn can_truncate(&self) -> bool {
        true
    }

    fn exec_truncate(
        &self,
        cx: &dyn Cx,
        tables: &[&ForeignTable],
        cascade: bool,
        restart_seqs: bool,
    ) -> Result<()> {
        modify::truncate(cx, tables, cascade, restart_seqs)
    }

    fn get_join_paths(&self, cx: &dyn Cx, j: &fdw::JoinRel) -> Result<Vec<fdw::ForeignPath>> {
        join::join_paths(cx, j)
    }

    fn get_upper_paths(&self, cx: &dyn Cx, u: &fdw::UpperRel) -> Result<Vec<fdw::ForeignPath>> {
        match u.stage {
            fdw::UpperStage::GroupAgg => Ok(upper::push_group(cx, u).into_iter().collect()),
            fdw::UpperStage::Ordered | fdw::UpperStage::Final => upper::push_final(cx, u),
            _ => Ok(Vec::new()),
        }
    }

    fn get_rel_plan(
        &self,
        cx: &dyn Cx,
        path: &fdw::ForeignPath,
        planner: &dyn fdw::Planner,
    ) -> Result<fdw::RelPlan> {
        let state = path.state.as_ref().map(|s| &s.0);
        if let Some(plan) = state.and_then(|s| s.downcast_ref::<fdw::RelPlan>()) {
            return Ok(plan.clone());
        }
        let info = state.and_then(|s| s.downcast_ref::<join::RelInfo>());
        let info = info.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "foreign path is not postgres_fdw's"
            )
        })?;
        Ok(join::plan(cx, info, planner))
    }

    /// `postgresGetForeignPaths` builds parameterized paths with
    /// `use_remote_estimate` only.
    fn param_paths(&self, cx: &dyn Cx, table: &ForeignTable) -> bool {
        rel_options(cx, table).use_remote_estimate
    }

    /// `postgresIsForeignPathAsyncCapable`. ponytail: a join's or upper
    /// relation's is its first table's (stock: any of its tables', which
    /// differs only where their table-level `async_capable` options do).
    fn is_async_capable(&self, cx: &dyn Cx, table: &ForeignTable) -> bool {
        rel_options(cx, table).async_capable
    }
}

/// A parameter value as an SQL literal (`deparseStringLiteral`).
fn param_literal(v: Option<&str>) -> String {
    v.map_or_else(|| "NULL".into(), deparse::literal)
}

/// `PgFdwScanState`.
struct Scan {
    conn: PgConn,
    table: ForeignTable,
    sql: String,
    retrieved: Vec<i16>,
    fetch_size: usize,
    cursor: u32,
    values: Vec<Option<String>>,
    /// The `$n` in `sql`: (offset, n).
    marks: Vec<(usize, usize)>,
    /// A join's (or upper relation's) output columns' types and typmods:
    /// its rows are those columns, not the table's.
    types: Option<Vec<(Oid, i32)>>,
    /// [`fdw::ScanDesc::columns`]: its columns' names for error context.
    names: Vec<Option<fdw::ColumnName>>,
    open: bool,
    eof: bool,
    rows: VecDeque<(Vec<Option<Datum>>, Option<Datum>)>,
    ctid: Option<Datum>,
}

impl Scan {
    /// `create_cursor`.
    fn create_cursor(&mut self, cx: &dyn Cx) -> Result<()> {
        // ponytail: DECLARE can't take Bind parameters here, so the values
        // go in as literals (the `$n::type` casts stay).
        let mut body = String::new();
        let mut at = 0;
        for &(o, n) in &self.marks {
            body.push_str(&self.sql[at..o]);
            body.push_str(&param_literal(self.values[n - 1].as_deref()));
            at = o + 1 + n.to_string().len();
        }
        body.push_str(&self.sql[at..]);
        let sql = format!("DECLARE c{} CURSOR FOR\n{}", self.cursor, body);
        let mut conn = self.conn.borrow_mut();
        if !conn.send_query_params(&sql, &[], &[]) {
            return Err(connection::report(&conn, None, Some(&sql)));
        }
        let res = connection::get_result(&mut conn, Some(cx))?;
        if res.as_ref().is_none_or(|r| r.status != Status::CommandOk) {
            return Err(connection::report(&conn, res.as_ref(), Some(&self.sql)));
        }
        self.open = true;
        Ok(())
    }

    /// `fetch_more_data`.
    fn fetch_more(&mut self, cx: &dyn Cx) -> Result<()> {
        let sql = format!("FETCH {} FROM c{}", self.fetch_size, self.cursor);
        let res = {
            let mut conn = self.conn.borrow_mut();
            let res = connection::exec_query(&mut conn, &sql, Some(cx))?;
            if res.status != Status::TuplesOk {
                return Err(connection::report(&conn, Some(&res), Some(&self.sql)));
            }
            res
        };
        let n = res.rows.len();
        for r in 0..n {
            let row = match &self.types {
                Some(types) => (types.iter().enumerate())
                    .map(|(j, &(t, m))| {
                        (res.value(r, j).map(|s| cx.type_input(t, s, m)))
                            .transpose()
                            .map_err(|e| conversion_context(e, &self.names, j, None))
                    })
                    .collect::<Result<Vec<_>>>()
                    .map(|row| (row, None))?,
                None => make_row(cx, &self.table, &self.retrieved, &res, r, &self.names)?,
            };
            self.rows.push_back(row);
        }
        self.eof = n < self.fetch_size;
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        if !self.open {
            return Ok(());
        }
        self.open = false;
        let sql = format!("CLOSE c{}", self.cursor);
        connection::do_sql_command(&mut self.conn.borrow_mut(), &sql, None)
    }
}

/// `make_tuple_from_result_row`: row `r` of `res` as the table's columns
/// (attnum - 1; NULL where not retrieved), and its ctid. `names`: a
/// scan's [`fdw::ScanDesc::columns`] (empty: the table's own names).
fn make_row(
    cx: &dyn Cx,
    t: &ForeignTable,
    retrieved: &[i16],
    res: &pgclient::PgResult,
    r: usize,
    names: &[Option<fdw::ColumnName>],
) -> Result<(Vec<Option<Datum>>, Option<Datum>)> {
    let mut row: Vec<Option<Datum>> = vec![None; t.columns.len()];
    let mut ctid = None;
    for (j, &a) in retrieved.iter().enumerate() {
        let Some(s) = res.value(r, j) else {
            continue;
        };
        let col = (a > 0).then(|| &t.columns[a as usize - 1]);
        let (typ, typmod) = col.map_or((TID, -1), |c| (c.typid, c.typmod));
        let v = cx.type_input(typ, s, typmod).map_err(|e| {
            let attname = col.map_or("ctid", |c| c.name.as_str());
            // (ctid: the last of the scan's names)
            let k = if a > 0 {
                a as usize - 1
            } else {
                names.len().wrapping_sub(1)
            };
            conversion_context(e, names, k, Some((attname, t.name.as_str())))
        })?;
        match col {
            None => ctid = Some(v),
            Some(_) => row[a as usize - 1] = Some(v),
        }
    }
    Ok((row, ctid))
}

/// `conversion_error_callback`: the context of a failed conversion of
/// column `j` of a scan's rows, by the query's names (`names`, from the
/// range table), else by the table's own (`table`: column and table).
fn conversion_context(
    e: ext::Error,
    names: &[Option<fdw::ColumnName>],
    j: usize,
    table: Option<(&str, &str)>,
) -> ext::Error {
    let named = match names.get(j) {
        _ if names.is_empty() => table,
        Some(Some(n)) => match &n.column {
            None => {
                return e.context(
                    "whole-row reference to foreign table \"%s\"",
                    args![n.relation.as_str()],
                );
            }
            Some(c) => Some((c.as_str(), n.relation.as_str())),
        },
        _ => None,
    };
    match named {
        Some((col, rel)) => e.context("column \"%s\" of foreign table \"%s\"", args![col, rel]),
        None => e.context(
            "processing expression at position %d in select list",
            args![j as i32 + 1],
        ),
    }
}

impl fdw::ForeignScan for Scan {
    /// `postgresIterateForeignScan`.
    fn iterate(&mut self, cx: &dyn Cx) -> Result<Option<Vec<Option<Datum>>>> {
        if !self.open {
            self.create_cursor(cx)?;
        }
        if self.rows.is_empty() && !self.eof {
            self.fetch_more(cx)?;
        }
        Ok(self.rows.pop_front().map(|(row, ctid)| {
            self.ctid = ctid;
            row
        }))
    }

    fn ctid(&self) -> Option<Datum> {
        self.ctid.clone()
    }

    /// `postgresReScanForeignScan`: a new cursor.
    fn rescan(&mut self, cx: &dyn Cx, params: &[(Oid, Option<Datum>)]) -> Result<()> {
        self.close()?;
        self.values = process_query_params(cx, params);
        self.rows.clear();
        self.eof = false;
        Ok(())
    }

    /// `postgresEndForeignScan`.
    fn end(&mut self, _cx: &dyn Cx) -> Result<()> {
        self.close()
    }
}

impl Drop for Scan {
    /// A scan stopped early (LIMIT) still closes its cursor; errors are
    /// the remote transaction's to report.
    fn drop(&mut self) {
        let in_block = (self.conn.try_borrow())
            .is_ok_and(|c| c.transaction_status() == Some(pgclient::XactStatus::InBlock));
        if self.open && in_block {
            let _ = self.close();
        }
    }
}

fn text(s: Option<String>) -> Option<Datum> {
    s.map(|s| Datum::from_bytes(s.as_bytes()))
}

/// `postgres_fdw_get_connections_internal`.
fn get_connections(cx: &dyn Cx, v12: bool) -> Result<Rows> {
    let rows: Vec<Result<Vec<Option<Datum>>>> = (connection::connections(cx)?.into_iter())
        .map(|(srv, user, valid, used, pid)| {
            Ok(if v12 {
                vec![
                    text(srv),
                    text(user),
                    Some(Datum::from_bool(valid)),
                    Some(Datum::from_bool(used)),
                    None,
                    Some(Datum::from_i32(pid)),
                ]
            } else {
                vec![text(srv), Some(Datum::from_bool(valid))]
            })
        })
        .collect();
    Ok(Box::new(rows.into_iter()))
}

/// `postgres_fdw_disconnect` (one argument) / `_disconnect_all`.
fn disconnect(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let serverid = match a.first() {
        Some(Some(d)) => {
            let name = String::from_utf8_lossy(d.as_bytes()).into_owned();
            match cx.foreign_server_by_name(&name)? {
                Some(s) => s.oid,
                None => {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "server \"%s\" does not exist", name
                    ));
                }
            }
        }
        _ => 0,
    };
    Ok(Some(Datum::from_bool(connection::disconnect(
        cx, serverid,
    )?)))
}

/// `postgres_fdw_connection`: the connection string of server `$2` for
/// user `$1` (CREATE SUBSCRIPTION ... SERVER).
fn fdw_connection(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let userid = a.first().cloned().flatten().map_or(0, |d| d.as_oid());
    let serverid = a.get(1).cloned().flatten().map_or(0, |d| d.as_oid());
    let um = connection::user_mapping(cx, userid, serverid)?;
    let srv = cx.foreign_server(serverid)?;
    let mut buf = String::new();
    let srvopts = srv
        .as_ref()
        .map(|s| s.options.as_slice())
        .unwrap_or_default();
    // UseScramPassthrough: the connection is made in a worker
    let scram = (um.options.iter().chain(srvopts)).find(|(k, _)| k == "use_scram_passthrough");
    if let Some((k, v)) = scram
        && option::def_bool(k, v)?
    {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "SCRAM pass-through authentication is not supported for subscription connections"
        )
        .detail(
            "The foreign server or user mapping for user \"%s\" has \"use_scram_passthrough\" enabled.",
            args![cx.role_name(userid).unwrap_or_default()],
        )
        .hint("Store a password in the user mapping instead.", vec![]));
    }
    for (k, v) in srvopts.iter().chain(&um.options) {
        if option::is_libpq_option(k) {
            if !buf.is_empty() {
                buf.push(' ');
            }
            // (escape_param_str)
            let v = v.replace('\\', "\\\\").replace('\'', "\\'");
            buf.push_str(&format!("{k} = '{v}'"));
        }
    }
    Ok(Some(Datum::from_bytes(buf.as_bytes())))
}
