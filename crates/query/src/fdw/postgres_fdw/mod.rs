//! contrib/postgres_fdw: foreign tables on another PostgreSQL server
//! (postgres_fdw.c), through [`pgclient`].
//!
//! Scans push down the conditions [`deparse::is_foreign_expr`] accepts
//! and read the rows through a cursor, `fetch_size` at a time.
//! ponytail: no `use_remote_estimate` (the local estimates are used).

pub(crate) mod connection;
pub(crate) mod deparse;
mod group;
mod import;
mod join;
pub(crate) mod modify;
mod upper;
pub(crate) use modify::flush_pending;
pub(crate) mod option;
mod truncate;

use super::{FdwRoutine, ForeignPath, ForeignRel, ForeignScanState, RelSize};
use crate::exec::ExecCx;
use crate::exec::expr::Row;
use crate::exec::funcs::{FnCx, Native, Rows};
use crate::exec::typeio;
use crate::nodes::{CmdType, Expr, ForeignScan};
use crate::plan::cost::{Params, QualCost, clamp_row_est};
use catalog::CatalogSnapshot;
use connection::PgConn;
use errors::{Msg, Result, error, sqlstate};
use pgclient::Status;
use std::collections::VecDeque;
use storage::Oid;
use types::Datum;

pub(crate) struct PostgresFdw;

const DEFAULT_FDW_STARTUP_COST: f64 = 100.0;
const DEFAULT_FDW_TUPLE_COST: f64 = 0.2;

/// The options of a foreign table's server and the table itself
/// (`apply_server_options`, `apply_table_options`).
#[derive(Clone)]
pub(super) struct RelOptions {
    pub(super) fdw_startup_cost: f64,
    pub(super) fdw_tuple_cost: f64,
    pub(super) fetch_size: usize,
    pub(super) batch_size: usize,
    pub(super) extensions: Vec<Oid>,
    pub(super) async_capable: bool,
    pub(super) use_remote_estimate: bool,
}

pub(super) fn rel_options(cat: &CatalogSnapshot, relid: Oid) -> RelOptions {
    let ft = cat.foreign_table(relid);
    let srv = ft.and_then(|f| cat.server_by_oid(f.ftserver));
    let mut o = RelOptions {
        fdw_startup_cost: DEFAULT_FDW_STARTUP_COST,
        fdw_tuple_cost: DEFAULT_FDW_TUPLE_COST,
        fetch_size: 100,
        batch_size: 1,
        extensions: Vec::new(),
        async_capable: false,
        use_remote_estimate: false,
    };
    let lists = [
        srv.and_then(|s| s.srvoptions.as_ref()),
        ft.and_then(|f| f.ftoptions.as_ref()),
    ];
    for item in lists.into_iter().flatten().flatten() {
        let (k, v) = super::untransform(item);
        match k.as_str() {
            "fdw_startup_cost" => o.fdw_startup_cost = v.parse().unwrap_or(o.fdw_startup_cost),
            "fdw_tuple_cost" => o.fdw_tuple_cost = v.parse().unwrap_or(o.fdw_tuple_cost),
            "fetch_size" => o.fetch_size = v.parse().unwrap_or(o.fetch_size),
            "batch_size" => o.batch_size = v.parse().unwrap_or(o.batch_size),
            "async_capable" => {
                o.async_capable = crate::dblink::def_get_boolean(&k, &v).unwrap_or(false)
            }
            "use_remote_estimate" => {
                o.use_remote_estimate = crate::dblink::def_get_boolean(&k, &v).unwrap_or(false)
            }
            "extensions" => {
                o.extensions = option::extension_list(cat, &v).map_or_else(|_| Vec::new(), |x| x.0)
            }
            _ => {}
        }
    }
    o
}

impl FdwRoutine for PostgresFdw {
    /// `postgresGetForeignRelSize` (without `use_remote_estimate`).
    fn get_rel_size(&self, rel: &ForeignRel) -> RelSize {
        let (pages, tuples) = rel
            .cat
            .rel(rel.relid)
            .map_or((0.0, -1.0), |r| (r.relpages as f64, r.reltuples as f64));
        if tuples < 0.0 {
            // MAXALIGN(SizeofHeapTupleHeader)
            let width = rel.width.max(0) as f64 + 24.0;
            return RelSize {
                pages: 10.0,
                tuples: (10.0 * storage::BLCKSZ as f64 / width).floor(),
            };
        }
        RelSize { tuples, pages }
    }

    /// `postgresGetForeignPaths`, `estimate_path_cost_size` of a base
    /// relation.
    fn get_paths(
        &self,
        rel: &ForeignRel,
        size: &RelSize,
        restrict: QualCost,
        _rows: f64,
        retrieved: f64,
        cp: &Params,
        scan: &ForeignScan,
    ) -> Vec<ForeignPath> {
        let o = rel_options(rel.cat, rel.relid);
        let retrieved = clamp_row_est(retrieved).min(size.tuples.max(1.0));
        let mut startup = restrict.startup;
        let mut run =
            cp.seq_page_cost * size.pages + (cp.cpu_tuple_cost + restrict.per_tuple) * size.tuples;
        // (a path with pathkeys: DEFAULT_FDW_SORT_MULTIPLIER)
        if scan.sorted {
            startup *= upper::SORT_MULTIPLIER;
            run *= upper::SORT_MULTIPLIER;
        }
        let mut total = startup + run;
        startup += o.fdw_startup_cost;
        total += o.fdw_startup_cost + o.fdw_tuple_cost * retrieved + cp.cpu_tuple_cost * retrieved;
        vec![ForeignPath {
            startup,
            total,
            rows: None,
        }]
    }

    /// `add_paths_with_pathkeys_for_rel` of a base relation: its remote
    /// query with an ORDER BY.
    fn sorted_scan(
        &self,
        cat: &CatalogSnapshot,
        relid: Oid,
        scan: &ForeignScan,
        local: bool,
        keys: &[crate::fdw::SortSpec],
    ) -> Option<ForeignScan> {
        let f = crate::fdw::FinalRel {
            cat,
            cp: &Params::default(),
            relid,
            rels: &[],
            scan,
            cost: (0.0, 0.0, 0.0),
            width: 0,
            group_sorted: None,
            local,
            sort: (keys.iter())
                .map(|s| crate::fdw::SortSpec { ..*s })
                .collect(),
            limit: None,
            limit_est: (0.0, 0.0),
            ties: false,
        };
        let (mut s, _) = upper::push_final(&f)?;
        // (costed as a sorted path: get_paths, remote_paths)
        s.cost = None;
        Some(s)
    }

    /// `postgresGetForeignPlan` of a base relation: the conditions that
    /// can run remotely go into the remote query; `fdw_private` is
    /// (SQL, retrieved attnums, fetch_size).
    fn get_plan(
        &self,
        rel: &ForeignRel,
        quals: Vec<Expr>,
    ) -> Result<(Vec<Expr>, Vec<String>, Vec<Expr>)> {
        let (private, local, params) = plan_scan(rel, quals)?;
        Ok((local, private, params))
    }

    /// `postgresBeginForeignScan`.
    fn begin_scan(
        &self,
        cx: &ExecCx,
        relid: Oid,
        _cols: &[i16],
        scan: &ForeignScan,
        args: &[(Oid, Option<Datum>)],
    ) -> Result<Box<dyn ForeignScanState>> {
        let conn = connect(cx, relid, false)?;
        let env = cx.io.env.expect("connect checked it");
        let cursor = connection::cursor_number(&env.session.pgfdw);
        let sql = scan.private.first().cloned().unwrap_or_default();
        let retrieved = scan
            .private
            .get(1)
            .map(|s| s.split(',').filter_map(|a| a.parse().ok()).collect())
            .unwrap_or_default();
        let fetch_size = scan
            .private
            .get(2)
            .and_then(|s| s.parse().ok())
            .unwrap_or(100);
        let marks = (scan.private.get(4).map(String::as_str).unwrap_or(""))
            .split(',')
            .filter_map(|m| {
                let (o, n) = m.split_once(':')?;
                Some((o.parse().ok()?, n.parse().ok()?))
            })
            .collect();
        // a join's: its output columns' types
        let types = scan.private.get(6).filter(|t| !t.is_empty()).map(|t| {
            (t.split(',').filter(|s| !s.is_empty()))
                .map(|c| {
                    let (t, m) = c.split_once(':').unwrap_or((c, "-1"));
                    (t.parse().unwrap_or(0), m.parse().unwrap_or(-1))
                })
                .collect()
        });
        Ok(Box::new(Scan {
            types,
            marks,
            conn,
            relid,
            sql,
            retrieved,
            fetch_size,
            cursor,
            values: process_query_params(cx, args),
            open: false,
            eof: false,
            rows: VecDeque::new(),
            ctid: None,
        }))
    }

    /// `postgresGetForeignRelSize` and `estimate_path_cost_size` of a base
    /// relation with `use_remote_estimate`.
    fn remote_paths(
        &self,
        pcx: &crate::fdw::PlanCx,
        rel: &ForeignRel,
        scan: &ForeignScan,
        (local_sel, local_cost): (f64, QualCost),
        cp: &Params,
    ) -> Option<(f64, i32, ForeignPath)> {
        let o = rel_options(rel.cat, rel.relid);
        if !o.use_remote_estimate {
            return None;
        }
        let sql = (scan.private.get(9).filter(|s| !s.is_empty())).or(scan.private.first())?;
        let r = remote_estimate(pcx, rel.relid, sql)?;
        let rows = clamp_row_est(r.rows * local_sel);
        let path = add_transfer(
            &o,
            cp,
            r.rows,
            r.startup + local_cost.startup,
            r.total + local_cost.per_tuple * r.rows,
        );
        Some((rows, r.width, path))
    }

    /// `postgresGetForeignPaths` builds parameterized paths with
    /// `use_remote_estimate` only.
    fn param_paths(&self, cat: &CatalogSnapshot, relid: Oid) -> bool {
        rel_options(cat, relid).use_remote_estimate
    }

    /// `postgresIsForeignPathAsyncCapable`. ponytail: a join's or upper
    /// relation's is its first table's (stock: any of its tables', which
    /// differs only where their table-level `async_capable` options do).
    fn is_async_capable(&self, cat: &CatalogSnapshot, relid: Oid) -> bool {
        rel_options(cat, relid).async_capable
    }

    fn base_private(&self, b: &super::BaseRel) -> Option<super::RelPrivate> {
        Some(join::base(b))
    }

    fn push_final(&self, f: &super::FinalRel) -> Option<(ForeignScan, (f64, f64, f64))> {
        upper::push_final(f)
    }

    fn push_group(&self, g: &super::GroupRel) -> Option<super::GroupPlan> {
        group::push_group(g)
    }

    /// `postgresGetForeignJoinPaths`.
    fn get_join_paths(&self, j: &super::JoinRel) -> Option<(super::RelPrivate, ForeignPath)> {
        join::join_paths(j)
    }

    fn sorted_join(
        &self,
        j: &super::JoinRel,
        private: &super::RelPrivate,
        keys: &[(Vec<&Expr>, Oid, bool)],
    ) -> Option<(super::RelPrivate, ForeignPath)> {
        join::sorted_join(j, private, keys)
    }

    fn get_join_plan(
        &self,
        cat: &CatalogSnapshot,
        private: &super::RelPrivate,
        target: &dyn Fn(&std::collections::BTreeSet<usize>) -> Vec<Expr>,
    ) -> (Vec<Expr>, Vec<String>, Vec<Expr>) {
        join::plan(cat, private, target)
    }

    /// `postgresAnalyzeForeignTable` (the pages: [`Self::analyze_pages`]).
    fn analyze_table(&self, _cat: &CatalogSnapshot, _relid: Oid) -> Result<Option<u32>> {
        Ok(Some(0))
    }

    /// `postgresAnalyzeForeignTable`'s `deparseAnalyzeSizeSql` query.
    fn analyze_pages(&self, cx: &ExecCx, relid: Oid) -> Result<Option<u32>> {
        let conn = connect(cx, relid, false)?;
        let mut lit = String::new();
        deparse::string_literal(&mut lit, &deparse::relation(cx.io.cat, relid));
        let sql = format!(
            "SELECT pg_catalog.pg_relation_size({lit}::pg_catalog.regclass) / {}",
            storage::BLCKSZ
        );
        let mut c = conn.borrow_mut();
        let res = connection::exec_query(&mut c, &sql, Some(cx.cancel))?;
        if res.status != Status::TuplesOk {
            return Err(connection::report(&c, Some(&res), Some(&sql)));
        }
        Ok(Some(
            res.value(0, 0).and_then(|v| v.parse().ok()).unwrap_or(0),
        ))
    }

    /// `postgresAcquireSampleRowsFunc` (`analyze_sampling` off: every row
    /// is fetched, the sample taken locally).
    fn acquire_sample_rows(
        &self,
        cx: &ExecCx,
        relid: Oid,
        targrows: usize,
    ) -> Result<(Vec<Row>, f64)> {
        let cat = cx.io.cat;
        let conn = connect(cx, relid, false)?;
        let o = rel_options(cat, relid);
        let dcx = deparse::Ctx {
            cat,
            xact: None,
            relid,
            exts: &o.extensions,
            qualify: 0,
            rels: &[],
            subqs: &[],
            upper: false,
        };
        let mut sql = String::from("SELECT ");
        let retrieved =
            deparse::target_list(&dcx, &mut sql, &deparse::live_columns(cat, relid), false);
        sql.push_str(" FROM ");
        sql.push_str(&deparse::relation(cat, relid));
        let res = {
            let mut c = conn.borrow_mut();
            let res = connection::exec_query(&mut c, &sql, Some(cx.cancel))?;
            if res.status != Status::TuplesOk {
                return Err(connection::report(&c, Some(&res), Some(&sql)));
            }
            res
        };
        // reservoir sampling (Algorithm R, as file_fdw's)
        let mut rows = Vec::new();
        let mut rng = (relid as u64) << 32 | (std::process::id() as u64) | 1;
        for r in 0..res.rows.len() {
            cx.check_cancel()?;
            let row = make_row(cx, relid, &retrieved, &res, r)?.0;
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
        Ok((rows, res.rows.len() as f64))
    }

    fn import_schema(
        &self,
        cx: &ExecCx,
        stmt: &parser::ast::ImportForeignSchemaStmt,
        serverid: Oid,
    ) -> Option<Result<Vec<String>>> {
        Some(import::import_schema(cx, stmt, serverid))
    }

    fn can_truncate(&self) -> bool {
        true
    }

    /// `postgresExecForeignTruncate`.
    fn exec_truncate(
        &self,
        cx: &ExecCx,
        relids: &[Oid],
        cascade: bool,
        restart_seqs: bool,
    ) -> Result<()> {
        truncate::truncate(cx, relids, cascade, restart_seqs)
    }

    fn can_modify(&self) -> bool {
        true
    }

    /// `postgresPlanForeignModify`.
    fn plan_modify(&self, m: &super::ModifyRel) -> Result<Option<Vec<String>>> {
        Ok(Some(modify::plan(m)))
    }

    /// `postgresPlanDirectModify`.
    fn plan_direct(&self, d: &super::DirectRel) -> Option<Vec<String>> {
        modify::plan_direct(d)
    }

    /// `postgresBeginDirectModify`, `postgresIterateDirectModify`.
    fn exec_direct(
        &self,
        cx: &ExecCx,
        relid: Oid,
        private: &[String],
        args: &[(Oid, Option<Datum>)],
    ) -> Result<(u64, Vec<Row>)> {
        modify::exec_direct(cx, relid, private, &process_query_params(cx, args))
    }

    /// `postgresBeginForeignModify`.
    fn begin_modify(
        &self,
        cx: &ExecCx,
        relid: Oid,
        op: CmdType,
        private: &[String],
    ) -> Result<Box<dyn super::ForeignModifyState>> {
        modify::begin(cx, relid, op, private)
    }

    /// `postgresExplainForeignModify`.
    fn explain_modify(
        &self,
        private: &[String],
        verbose: bool,
        out: &mut crate::explain::format::Out,
    ) {
        if verbose && let Some(sql) = private.first() {
            out.text("Remote SQL", sql);
            // (not for UPDATE and DELETE, which don't batch)
            if let Some(b) = private.get(5).and_then(|b| b.parse().ok()) {
                out.integer("Batch Size", None, b);
            }
        }
    }

    /// `postgresExplainForeignScan`.
    fn explain_scan(
        &self,
        cat: &CatalogSnapshot,
        _relid: Oid,
        scan: &ForeignScan,
        _costs: bool,
        verbose: bool,
        names: &dyn Fn(usize) -> (Oid, String),
        out: &mut crate::explain::format::Out,
    ) {
        if let Some(raw) =
            (scan.private.get(5)).filter(|r| scan.operation.is_none() && !r.is_empty())
        {
            out.text("Relations", &join::relations(cat, raw, verbose, names));
        }
        if verbose && let Some(sql) = scan.private.first() {
            out.text("Remote SQL", sql);
        }
    }
}

/// `GetConnection` of foreign table `relid`'s server for the current user.
fn connect(cx: &ExecCx, relid: Oid, will_prep_stmt: bool) -> Result<PgConn> {
    let serverid = cx.io.cat.foreign_table(relid).map_or(0, |f| f.ftserver);
    connect_server(cx, serverid, will_prep_stmt)
}

/// `GetConnection` of server `serverid` for the current user.
fn connect_server(cx: &ExecCx, serverid: Oid, will_prep_stmt: bool) -> Result<PgConn> {
    let cat = cx.io.cat;
    let env = cx.io.env.ok_or_else(|| {
        error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "postgres_fdw needs a session"
        )
    })?;
    let um = connection::user_mapping(cat, env.role, serverid)?;
    let user = connection::User {
        cat,
        env,
        um,
        userid: env.role,
    };
    connection::get_connection(&user, will_prep_stmt)
}

/// `estimate_path_cost_size`'s last step: the connection overhead, the
/// transfer of `retrieved` rows and their local handling.
pub(super) fn add_transfer(
    o: &RelOptions,
    cp: &Params,
    retrieved: f64,
    startup: f64,
    total: f64,
) -> ForeignPath {
    ForeignPath {
        startup: startup + o.fdw_startup_cost,
        total: total
            + o.fdw_startup_cost
            + o.fdw_tuple_cost * retrieved
            + cp.cpu_tuple_cost * retrieved,
        rows: None,
    }
}

/// `get_remote_estimate`: the remote server's EXPLAIN of `sql` (on the
/// connection of `relid`'s server), once per statement planned. An error
/// is kept for the planner to raise.
// matches contrib/postgres_fdw/postgres_fdw.c get_remote_estimate
pub(super) fn remote_estimate(
    pcx: &crate::fdw::PlanCx,
    relid: Oid,
    sql: &str,
) -> Option<crate::fdw::RemoteEst> {
    let sql = format!("EXPLAIN {sql}");
    if let Some(r) = pcx.cache.borrow().get(&sql) {
        return *r;
    }
    let ask = || -> Result<crate::fdw::RemoteEst> {
        let cat = pcx.cat;
        let serverid = cat.foreign_table(relid).map_or(0, |f| f.ftserver);
        let um = connection::user_mapping(cat, pcx.env.role, serverid)?;
        let user = connection::User {
            cat,
            env: pcx.env,
            um,
            userid: pcx.env.role,
        };
        let conn = connection::get_connection(&user, false)?;
        let mut c = conn.borrow_mut();
        let res = connection::exec_query(&mut c, &sql, Some(pcx.env.cancel))?;
        if res.status != Status::TuplesOk {
            return Err(connection::report(&c, Some(&res), Some(&sql)));
        }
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
            Some(crate::fdw::RemoteEst {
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
    let r = match ask() {
        Ok(r) => Some(r),
        Err(e) => {
            pcx.error.borrow_mut().get_or_insert(e);
            None
        }
    };
    pcx.cache.borrow_mut().insert(sql, r);
    r
}

/// `process_query_params`: the parameters' text (the types' output, as the
/// remote's `$n::type` casts read them).
pub(super) fn process_query_params(
    cx: &ExecCx,
    args: &[(Oid, Option<Datum>)],
) -> Vec<Option<String>> {
    (args.iter())
        .map(|(t, d)| d.as_ref().map(|d| deparse::output(cx.io.cat, *t, d)))
        .collect()
}

/// The remote query of a base relation scan: (fdw_private, local quals,
/// params).
fn plan_scan(rel: &ForeignRel, quals: Vec<Expr>) -> Result<(Vec<String>, Vec<Expr>, Vec<Expr>)> {
    let o = rel_options(rel.cat, rel.relid);
    let cx = deparse::Ctx {
        cat: rel.cat,
        xact: None,
        relid: rel.relid,
        exts: &o.extensions,
        qualify: 0,
        rels: &[],
        subqs: &[],
        upper: false,
    };
    // (an outer Var that isn't a Param stays local)
    let outer_var = |q: &Expr| {
        let mut found = false;
        crate::nodes::walk_expr(q, 0, &mut |e, depth| {
            found |= matches!(e, Expr::Var(v) if v.varlevelsup > depth);
            !found
        });
        found
    };
    let (remote, local): (Vec<Expr>, Vec<Expr>) = quals
        .into_iter()
        .partition(|q| !outer_var(q) && deparse::is_foreign_expr(&cx, q));
    let mut params: Vec<Expr> = Vec::new();
    let mut marks: Vec<(usize, usize)> = Vec::new();
    // attrs_used: the reltarget and the local conditions' columns
    let mut attrs: Vec<i16> = rel.cols.to_vec();
    for q in &local {
        for v in q.vars() {
            if v.varlevelsup == 0 && !attrs.contains(&v.varattno) {
                attrs.push(v.varattno);
            }
        }
    }
    // deparseSelectSql
    let mut buf = String::from("SELECT ");
    let retrieved = deparse::target_list(&cx, &mut buf, &attrs, false);
    buf.push_str(" FROM ");
    buf.push_str(&deparse::relation(rel.cat, rel.relid));
    // (use_remote_estimate's EXPLAIN: placeholders for the `$n`)
    let mut explain = String::new();
    if !remote.is_empty() {
        let mut d = deparse::Expr2Sql {
            cx: &cx,
            buf: std::mem::take(&mut buf),
            params: Some(&mut params),
            marks: Vec::new(),
        };
        d.buf.push_str(" WHERE ");
        d.conditions(&remote);
        buf = d.buf;
        marks = d.marks;
        if !params.is_empty() {
            let at = buf.find(" WHERE ").unwrap_or(buf.len());
            let mut d = deparse::Expr2Sql {
                cx: &cx,
                buf: format!("{} WHERE ", &buf[..at]),
                params: None,
                marks: Vec::new(),
            };
            d.conditions(&remote);
            explain = d.buf + rel.lock;
        }
    }
    let where_sql = match buf.find(" WHERE ") {
        Some(i) if !remote.is_empty() => buf[i..].to_string(),
        _ => String::new(),
    };
    buf.push_str(rel.lock);
    let attrs: Vec<String> = retrieved.iter().map(|a| a.to_string()).collect();
    let marks: Vec<String> = marks.iter().map(|(o, n)| format!("{o}:{n}")).collect();
    // (SQL, retrieved attnums, fetch_size, WHERE clause, `$n` marks, a
    // join's relations and output types, the locking clause's length, a
    // join's subqueries, the SQL with placeholders for the `$n` if any)
    let private = vec![
        buf,
        attrs.join(","),
        o.fetch_size.to_string(),
        where_sql,
        marks.join(","),
        String::new(),
        String::new(),
        rel.lock.len().to_string(),
        String::new(),
        explain,
    ];
    Ok((private, local, params))
}

/// A parameter value as an SQL literal (`deparseStringLiteral`).
fn literal(v: Option<&str>) -> String {
    let Some(v) = v else {
        return "NULL".into();
    };
    let e = if v.contains('\\') { "E" } else { "" };
    let mut s = format!("{e}'");
    for c in v.chars() {
        if c == '\'' || c == '\\' {
            s.push(c);
        }
        s.push(c);
    }
    s.push('\'');
    s
}

/// `PgFdwScanState`.
struct Scan {
    conn: PgConn,
    relid: Oid,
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
    open: bool,
    eof: bool,
    rows: VecDeque<(Row, Option<Datum>)>,
    ctid: Option<Datum>,
}

impl Scan {
    /// `create_cursor`.
    fn create_cursor(&mut self, cx: &ExecCx) -> Result<()> {
        // ponytail: DECLARE can't take Bind parameters here, so the values
        // go in as literals (the `$n::type` casts stay).
        let mut body = String::new();
        let mut at = 0;
        for &(o, n) in &self.marks {
            body.push_str(&self.sql[at..o]);
            body.push_str(&literal(self.values[n - 1].as_deref()));
            at = o + 1 + n.to_string().len();
        }
        body.push_str(&self.sql[at..]);
        let sql = format!("DECLARE c{} CURSOR FOR\n{}", self.cursor, body);
        let mut conn = self.conn.borrow_mut();
        if !conn.send_query_params(&sql, &[], &[]) {
            return Err(connection::report(&conn, None, Some(&sql)));
        }
        let res = connection::get_result(&mut conn, Some(cx.cancel))?;
        if res.as_ref().is_none_or(|r| r.status != Status::CommandOk) {
            return Err(connection::report(&conn, res.as_ref(), Some(&self.sql)));
        }
        self.open = true;
        Ok(())
    }

    /// `fetch_more_data`.
    fn fetch_more(&mut self, cx: &ExecCx) -> Result<()> {
        let sql = format!("FETCH {} FROM c{}", self.fetch_size, self.cursor);
        let res = {
            let mut conn = self.conn.borrow_mut();
            let res = connection::exec_query(&mut conn, &sql, Some(cx.cancel))?;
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
                        res.value(r, j)
                            .map(|s| typeio::input(&cx.io, t, s, m))
                            .transpose()
                    })
                    .collect::<Result<Row>>()
                    .map(|row| (row, None))?,
                None => make_row(cx, self.relid, &self.retrieved, &res, r)?,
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
        let mut conn = self.conn.borrow_mut();
        let res = connection::exec_query(&mut conn, &sql, None)?;
        if res.status != Status::CommandOk {
            return Err(connection::report(&conn, Some(&res), Some(&sql)));
        }
        Ok(())
    }
}

/// `make_tuple_from_result_row`: row `r` of `res` as the table's columns
/// (attnum - 1; NULL where not retrieved), and its ctid.
pub(crate) fn make_row(
    cx: &ExecCx,
    relid: Oid,
    retrieved: &[i16],
    res: &pgclient::PgResult,
    r: usize,
) -> Result<(Row, Option<Datum>)> {
    let cat = cx.io.cat;
    let cols = cat.columns(relid);
    let mut row: Row = vec![None; cols.len()];
    let mut ctid = None;
    for (j, &a) in retrieved.iter().enumerate() {
        let Some(s) = res.value(r, j) else {
            continue;
        };
        let (typ, typmod) = match a {
            -1 => (typeio::oid::TID, -1),
            a => {
                let c = &cols[a as usize - 1];
                (c.atttypid, c.atttypmod)
            }
        };
        let v = typeio::input(&cx.io, typ, s, typmod).map_err(|mut e| {
            if e.context.is_none() {
                let relname = cat
                    .rel(relid)
                    .map_or("", |r| r.relname.as_str())
                    .to_string();
                let ctx = match a {
                    -1 => format!("column \"ctid\" of foreign table \"{relname}\""),
                    a => format!(
                        "column \"{}\" of foreign table \"{relname}\"",
                        cols[a as usize - 1].attname
                    ),
                };
                e.context = Some(Msg {
                    id: "%s",
                    args: errors::args![ctx],
                });
            }
            e
        })?;
        if a == -1 {
            ctid = Some(v);
        } else {
            row[a as usize - 1] = Some(v);
        }
    }
    Ok((row, ctid))
}

impl ForeignScanState for Scan {
    /// `postgresIterateForeignScan`.
    fn iterate(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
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

    /// `postgresEndForeignScan`.
    fn end(&mut self, _cx: &ExecCx) -> Result<()> {
        self.close()
    }
}

impl Drop for Scan {
    /// A scan stopped early (LIMIT) still closes its cursor; errors are
    /// the remote transaction's to report.
    fn drop(&mut self) {
        let in_block = self
            .conn
            .try_borrow()
            .is_ok_and(|c| c.transaction_status() == Some(pgclient::XactStatus::InBlock));
        if self.open && in_block {
            let _ = self.close();
        }
    }
}

/// The C functions of the postgres_fdw library.
pub(crate) fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "postgres_fdw_get_connections" => Native::Set(|cx, _| get_connections(cx, false)),
        "postgres_fdw_get_connections_1_2" => Native::Set(|cx, _| get_connections(cx, true)),
        "postgres_fdw_disconnect" => Native::Scalar(disconnect),
        "postgres_fdw_disconnect_all" => Native::Scalar(disconnect),
        "postgres_fdw_connection" => Native::Scalar(fdw_connection),
        _ => return None,
    })
}

/// Whether `prosrc` is a postgres_fdw symbol (`CREATE FUNCTION`'s check).
pub(crate) fn is_symbol(prosrc: &str) -> bool {
    native(prosrc).is_some() || matches!(prosrc, "postgres_fdw_handler" | "postgres_fdw_validator")
}

/// `postgres_fdw_get_connections_internal`.
fn get_connections(cx: &FnCx, v12: bool) -> Result<Rows> {
    let env = cx.env()?;
    let text = |s: Option<String>| s.map(|s| Datum::from_bytes(s.as_bytes()));
    let rows: Vec<Result<Row>> = connection::connections(cx.io.cat, &env.session.pgfdw)
        .into_iter()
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
fn disconnect(cx: &FnCx, args: &[Option<Datum>]) -> Result<Option<Datum>> {
    let env = cx.env()?;
    let cat = cx.io.cat;
    let serverid = match args.first() {
        Some(Some(d)) => {
            let name = String::from_utf8_lossy(d.as_bytes()).into_owned();
            match cat.server_by_name(&name) {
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
    let mut warnings = Vec::new();
    let r = connection::disconnect(cat, &env.session.pgfdw, serverid, &mut warnings);
    env.session.notices.borrow_mut().extend(warnings);
    Ok(Some(Datum::from_bool(r)))
}

/// `postgres_fdw_connection`: the connection string of server `$2` for
/// user `$1` (CREATE SUBSCRIPTION ... SERVER).
fn fdw_connection(cx: &FnCx, args: &[Option<Datum>]) -> Result<Option<Datum>> {
    let cat = cx.io.cat;
    let userid = args[0].as_ref().map_or(0, |d| d.as_oid());
    let serverid = args[1].as_ref().map_or(0, |d| d.as_oid());
    let um = connection::user_mapping(cat, userid, serverid)?;
    let srv = cat.server_by_oid(serverid);
    let mut buf = String::new();
    for list in [
        srv.and_then(|s| s.srvoptions.as_ref()),
        um.umoptions.as_ref(),
    ] {
        for o in list.into_iter().flatten() {
            let (k, v) = super::untransform(o);
            if option::is_libpq_option(&k) {
                if !buf.is_empty() {
                    buf.push(' ');
                }
                buf.push_str(&format!("{k} = '{}'", crate::dblink::escape_param_str(&v)));
            }
        }
    }
    Ok(Some(Datum::from_bytes(buf.as_bytes())))
}
