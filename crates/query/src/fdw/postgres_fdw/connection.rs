//! postgres_fdw's connection cache and remote transactions
//! (contrib/postgres_fdw/connection.c).
//!
//! The cache lives in the session ([`crate::Session::pgfdw`]), keyed by
//! user mapping. The server's transaction code calls [`xact_callback`] at
//! each (sub)transaction end, as upstream's `RegisterXactCallback` does.
//! Invalidation (`pgfdw_inval_callback`): an entry keeps the server and
//! user mapping rows it connected with and is invalidated once they differ.

use catalog::{CatalogSnapshot, PgForeignServer, PgUserMapping};
use errors::{Msg, PgError, Result, Severity, SqlState, error, report, sqlstate};
use pgclient::{Conn, PgResult, Status, XactStatus};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use storage::Oid;

/// A shared remote connection.
pub(crate) type PgConn = Rc<RefCell<Conn>>;

/// `ConnCacheEntry`.
struct Entry {
    conn: Option<PgConn>,
    serverid: Oid,
    /// 0 = no remote xact, 1 = main xact open, 2 = one savepoint, ...
    xact_depth: usize,
    have_prep_stmt: bool,
    have_error: bool,
    /// The remote (sub)transaction is read-only.
    xact_read_only: bool,
    changing_xact_state: bool,
    invalidated: bool,
    keep_connections: bool,
    /// The rows connected with (gone = `None`).
    server: Option<PgForeignServer>,
    mapping: Option<PgUserMapping>,
}

/// `ConnectionHash` and the per-transaction counters.
#[derive(Default)]
pub struct Cache {
    entries: BTreeMap<Oid, Entry>,
    got_connection: bool,
    /// Nesting level of the topmost read-only local transaction (0: none).
    read_only_level: usize,
    cursor_number: u32,
    prep_stmt_number: u32,
    /// Insert batches with rows waiting (`es_insert_pending_result_relations`).
    pub(super) pending: Vec<std::rc::Weak<RefCell<super::modify::Modify>>>,
}

/// The transaction events postgres_fdw handles.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum XactEvent {
    PreCommit,
    PrePrepare,
    Abort,
    SubPreCommit,
    SubAbort,
}

/// What a connection is looked up for.
pub(crate) struct User<'a> {
    pub cat: &'a CatalogSnapshot,
    pub env: crate::exec::typeio::Env<'a>,
    pub um: &'a PgUserMapping,
    /// The user the mapping is for (`UserMapping.userid`).
    pub userid: Oid,
}

/// `GetUserMapping`.
pub(crate) fn user_mapping(
    cat: &CatalogSnapshot,
    userid: Oid,
    serverid: Oid,
) -> Result<&PgUserMapping> {
    cat.user_mapping(userid, serverid)
        .or_else(|| cat.user_mapping(0, serverid))
        .ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "user mapping not found for user \"%s\", server \"%s\"",
                crate::foreigncmds::mapping_user_name(cat, userid),
                cat.server_by_oid(serverid)
                    .map_or("", |s| s.srvname.as_str())
            )
        })
}

fn opt(list: &Option<Vec<String>>, name: &str) -> Option<String> {
    list.iter()
        .flatten()
        .map(|o| crate::fdw::untransform(o))
        .find(|(k, _)| k == name)
        .map(|(_, v)| v)
}

fn bool_opt(list: &Option<Vec<String>>, name: &str, default: bool) -> bool {
    opt(list, name)
        .and_then(|v| crate::dblink::def_get_boolean(name, &v).ok())
        .unwrap_or(default)
}

/// `GetConnection`: the connection for user mapping `u.um`, with a
/// remote transaction open at the current nesting level.
pub(crate) fn get_connection(u: &User, will_prep_stmt: bool) -> Result<PgConn> {
    let cache = &u.env.session.pgfdw;
    let umid = u.um.oid;
    let server = u.cat.server_by_oid(u.um.umserver);
    {
        let mut c = cache.borrow_mut();
        c.got_connection = true;
        let e = c.entries.entry(umid).or_insert_with(|| Entry {
            conn: None,
            serverid: u.um.umserver,
            xact_depth: 0,
            have_prep_stmt: false,
            have_error: false,
            xact_read_only: false,
            changing_xact_state: false,
            invalidated: false,
            keep_connections: true,
            server: None,
            mapping: None,
        });
        reject_incomplete(u.cat, e)?;
        if e.conn.is_some() && (e.server.as_ref() != server || e.mapping.as_ref() != Some(u.um)) {
            e.invalidated = true;
        }
        if e.conn.is_some() && e.invalidated && e.xact_depth == 0 {
            e.conn = None;
        }
    }
    let new = cache.borrow().entries[&umid].conn.is_none();
    if new {
        make_new_connection(u)?;
    }
    let r = begin_remote_xact(u);
    if let Err(err) = r {
        let retry = {
            let c = cache.borrow();
            let e = &c.entries[&umid];
            err.code == sqlstate::CONNECTION_FAILURE
                && e.conn.as_ref().is_some_and(|c| c.borrow().is_bad())
                && e.xact_depth == 0
        };
        if !retry {
            return Err(err);
        }
        cache.borrow_mut().entries.get_mut(&umid).unwrap().conn = None;
        make_new_connection(u)?;
        begin_remote_xact(u)?;
    }
    let mut c = cache.borrow_mut();
    let e = c.entries.get_mut(&umid).unwrap();
    e.have_prep_stmt |= will_prep_stmt;
    Ok(e.conn.clone().unwrap())
}

/// `make_new_connection`.
fn make_new_connection(u: &User) -> Result<()> {
    let server = u.cat.server_by_oid(u.um.umserver).cloned();
    let conn = connect_pg_server(u)?;
    let mut c = u.env.session.pgfdw.borrow_mut();
    let e = c.entries.get_mut(&u.um.oid).unwrap();
    e.xact_depth = 0;
    e.have_prep_stmt = false;
    e.have_error = false;
    e.changing_xact_state = false;
    e.invalidated = false;
    e.serverid = u.um.umserver;
    let srvopts = server.as_ref().and_then(|s| s.srvoptions.clone());
    e.keep_connections = bool_opt(&srvopts, "keep_connections", true);
    e.server = server;
    e.mapping = Some(u.um.clone());
    e.conn = Some(Rc::new(RefCell::new(conn)));
    Ok(())
}

/// `connect_pg_server`.
// matches contrib/postgres_fdw/connection.c connect_pg_server
fn connect_pg_server(u: &User) -> Result<Conn> {
    let server = u.cat.server_by_oid(u.um.umserver);
    let srvname = server.map_or("", |s| s.srvname.as_str());
    // construct_connection_params
    let mut opts: Vec<(String, String)> = Vec::new();
    for list in [
        server.and_then(|s| s.srvoptions.as_ref()),
        u.um.umoptions.as_ref(),
    ] {
        for o in list.into_iter().flatten() {
            let (k, v) = crate::fdw::untransform(o);
            if super::option::is_libpq_option(&k) {
                opts.push((k, v));
            }
        }
    }
    let guc_app = u
        .env
        .guc
        .guc()
        .get("postgres_fdw.application_name")
        .filter(|s| !s.is_empty());
    if let Some(a) = guc_app {
        opts.push(("application_name".into(), a));
    }
    if let Some(i) = opts.iter().rposition(|(k, _)| k == "application_name") {
        let app = u.env.guc.guc().get("application_name").unwrap_or_default();
        let db = u
            .cat
            .database(u.cat.db.oid)
            .map(|d| d.datname.clone())
            .unwrap_or_default();
        let user = u.cat.role_name(u.env.role);
        let pid = u.env.session.backend_pid;
        let v = super::option::process_appname(&opts[i].1, &app, pid, &db, &user);
        if v.is_empty() {
            opts.remove(i);
        } else {
            opts[i].1 = v;
        }
    }
    opts.push(("fallback_application_name".into(), "postgres_fdw".into()));
    opts.push(("client_encoding".into(), "UTF8".into()));
    let superuser = u.cat.is_superuser(u.userid);
    let has_pw = opts.iter().any(|(k, v)| k == "password" && !v.is_empty());
    let pw_required = bool_opt(&u.um.umoptions, "password_required", true);
    // check_conn_params
    if !superuser && !has_pw && pw_required {
        return Err(error!(
            sqlstate::S_R_E_PROHIBITED_SQL_STATEMENT_ATTEMPTED,
            "password or GSSAPI delegated credentials required"
        )
        .detail(
            "Non-superusers must delegate GSSAPI credentials, provide a password, or enable SCRAM pass-through in user mapping.",
            vec![],
        ));
    }
    for (k, _) in &opts {
        if k.starts_with("oauth_") || k == "sslkeylogfile" {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to set connection option \"%s\"",
                k.as_str()
            ));
        }
    }
    let vars = u.env.session.env_vars.borrow().clone();
    let mut conn = Conn::connect_opts(opts, &|k: &str| vars.get(k).cloned()).map_err(|msg| {
        error!(
            sqlstate::SQLCLIENT_UNABLE_TO_ESTABLISH_SQLCONNECTION,
            "could not connect to server \"%s\"", srvname
        )
        .detail("%s", errors::args![msg.trim_end()])
    })?;
    // pgfdw_security_check
    if !superuser && pw_required && !(conn.used_password() && has_pw) {
        return Err(error!(
            sqlstate::S_R_E_PROHIBITED_SQL_STATEMENT_ATTEMPTED,
            "password or GSSAPI delegated credentials required"
        )
        .detail(
            "Non-superuser cannot connect if the server does not request a password or use GSSAPI with delegated credentials.",
            vec![],
        )
        .hint(
            "Target server's authentication method must be changed or password_required=false set in the user mapping attributes.",
            vec![],
        ));
    }
    // configure_remote_session
    for sql in [
        "SET search_path = pg_catalog",
        "SET timezone = 'GMT'",
        "SET datestyle = ISO",
        "SET intervalstyle = postgres",
        "SET extra_float_digits = 3",
    ] {
        do_sql_command(&mut conn, sql, None)?;
    }
    Ok(conn)
}

/// `begin_remote_xact`.
fn begin_remote_xact(u: &User) -> Result<()> {
    let curlevel = u.env.xact.nest_level() + 1;
    let guc = u.env.guc.guc();
    let serializable = guc.get("transaction_isolation").as_deref() == Some("serializable");
    let deferrable = guc.get("transaction_deferrable").as_deref() == Some("on");
    let mut c = u.env.session.pgfdw.borrow_mut();
    // ponytail: the topmost read-only local level isn't tracked by the
    // transaction code; the level where the first read-only use happens
    // stands for it (differs only for a read-only mode set in an
    // enclosing level after the remote transaction started).
    if u.env.read_only && c.read_only_level == 0 {
        c.read_only_level = if u.env.xact.nest_level() == 0 {
            1
        } else {
            curlevel
        };
    }
    let read_only_level = c.read_only_level;
    let e = c.entries.get_mut(&u.um.oid).unwrap();
    let conn = e.conn.clone().unwrap();
    let mut conn = conn.borrow_mut();
    if e.xact_depth == 0 {
        let ro = read_only_level == 1;
        let mut sql = format!(
            "START TRANSACTION ISOLATION LEVEL {}",
            if serializable {
                "SERIALIZABLE"
            } else {
                "REPEATABLE READ"
            }
        );
        if ro {
            sql.push_str(" READ ONLY");
        }
        if deferrable {
            sql.push_str(" DEFERRABLE");
        }
        e.changing_xact_state = true;
        do_sql_command(&mut conn, &sql, None)?;
        e.xact_depth = 1;
        e.xact_read_only = ro;
        e.changing_xact_state = false;
    } else if !e.xact_read_only && e.xact_depth == read_only_level {
        e.changing_xact_state = true;
        do_sql_command(&mut conn, "SET TRANSACTION READ ONLY", None)?;
        e.xact_read_only = true;
        e.changing_xact_state = false;
    }
    while e.xact_depth < curlevel {
        let ro = e.xact_depth + 1 == read_only_level;
        let mut sql = format!("SAVEPOINT s{}", e.xact_depth + 1);
        if ro {
            sql.push_str("; SET TRANSACTION READ ONLY");
        }
        e.changing_xact_state = true;
        do_sql_command(&mut conn, &sql, None)?;
        e.xact_depth += 1;
        if ro {
            e.xact_read_only = true;
        }
        e.changing_xact_state = false;
    }
    Ok(())
}

/// `pgfdw_reject_incomplete_xact_state_change`.
fn reject_incomplete(cat: &CatalogSnapshot, e: &Entry) -> Result<()> {
    if e.conn.is_none() || !e.changing_xact_state {
        return Ok(());
    }
    Err(error!(
        sqlstate::CONNECTION_EXCEPTION,
        "connection to server \"%s\" cannot be used due to abort cleanup failure",
        cat.server_by_oid(e.serverid)
            .map_or("", |s| s.srvname.as_str())
    ))
}

/// `GetCursorNumber`.
pub(crate) fn cursor_number(cache: &RefCell<Cache>) -> u32 {
    let mut c = cache.borrow_mut();
    c.cursor_number += 1;
    c.cursor_number
}

/// `GetPrepStmtNumber`.
pub(crate) fn prep_stmt_number(cache: &RefCell<Cache>) -> u32 {
    let mut c = cache.borrow_mut();
    c.prep_stmt_number += 1;
    c.prep_stmt_number
}

/// `pgfdw_get_result`: the last result of the query in progress, waiting
/// for it interruptibly (`cancel`: the statement's cancel flag).
pub(crate) fn get_result(conn: &mut Conn, cancel: Option<&AtomicBool>) -> Result<Option<PgResult>> {
    let mut last = None;
    loop {
        while conn.is_busy() {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err(error!(
                    sqlstate::QUERY_CANCELED,
                    "canceling statement due to user request"
                ));
            }
            if !conn.wait(Duration::from_millis(100)) {
                break;
            }
        }
        let Some(r) = conn.get_result() else {
            return Ok(last);
        };
        let copy = matches!(r.status, Status::CopyIn | Status::CopyOut);
        last = Some(r);
        if copy || conn.is_bad() {
            return Ok(last);
        }
    }
}

/// `pgfdw_exec_query`.
pub(crate) fn exec_query(
    conn: &mut Conn,
    sql: &str,
    cancel: Option<&AtomicBool>,
) -> Result<PgResult> {
    if !conn.send_query(sql) {
        return Ok(PgResult::client_error(conn.error_message()));
    }
    Ok(get_result(conn, cancel)?.unwrap_or_else(|| PgResult::client_error(conn.error_message())))
}

/// `do_sql_command`.
pub(crate) fn do_sql_command(
    conn: &mut Conn,
    sql: &str,
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    if !conn.send_query(sql) {
        return Err(report(conn, None, Some(sql)));
    }
    match get_result(conn, cancel)? {
        Some(r) if r.status == Status::CommandOk => Ok(()),
        r => Err(report(conn, r.as_ref(), Some(sql))),
    }
}

/// `pgfdw_report_error` at ERROR: remote error `res` (or the connection's
/// error message) as ours, with the remote SQL in its context.
// matches contrib/postgres_fdw/connection.c pgfdw_report_internal
pub(crate) fn report(conn: &Conn, res: Option<&PgResult>, sql: Option<&str>) -> PgError {
    let f = |c| res.and_then(|r| r.field(c));
    let code = f(b'C')
        .filter(|c| c.len() == 5)
        .map(|c| SqlState(c.as_bytes().try_into().unwrap()))
        .unwrap_or(sqlstate::CONNECTION_FAILURE);
    let primary = f(b'M').unwrap_or_else(|| conn.error_message().trim_end().to_string());
    let mut e = if primary.is_empty() {
        error!(code, "could not obtain message string for remote error")
    } else {
        error!(code, "%s", primary)
    };
    if let Some(d) = f(b'D') {
        e = e.detail("%s", errors::args![d]);
    }
    if let Some(h) = f(b'H') {
        e = e.hint("%s", errors::args![h]);
    }
    let mut ctx: Vec<String> = f(b'W').into_iter().collect();
    if let Some(sql) = sql {
        ctx.push(format!("remote SQL command: {sql}"));
    }
    if !ctx.is_empty() {
        e.context = Some(Msg {
            id: "%s",
            args: errors::args![ctx.join("\n")],
        });
    }
    e
}

/// The server's transaction code tells the cache of a (sub)transaction
/// end (`pgfdw_xact_callback`, `pgfdw_subxact_callback`); `curlevel` is
/// the nesting level ending (1 = top). WARNINGs go to `warnings`.
// matches contrib/postgres_fdw/connection.c pgfdw_xact_callback
pub fn xact_callback(
    cache: &RefCell<Cache>,
    event: XactEvent,
    curlevel: usize,
    warnings: &mut Vec<PgError>,
) -> Result<()> {
    let mut c = cache.borrow_mut();
    if !c.got_connection {
        return Ok(());
    }
    let sub = matches!(event, XactEvent::SubPreCommit | XactEvent::SubAbort);
    let read_only_level = c.read_only_level;
    let mut result = Ok(());
    for e in c.entries.values_mut() {
        let Some(conn) = e.conn.clone() else {
            continue;
        };
        if sub && e.xact_depth < curlevel {
            continue;
        }
        if e.xact_depth > 0 {
            let mut conn = conn.borrow_mut();
            match event {
                XactEvent::PreCommit | XactEvent::SubPreCommit => {
                    if e.changing_xact_state {
                        result = Err(error!(
                            sqlstate::CONNECTION_EXCEPTION,
                            "connection to server \"%s\" cannot be used due to abort cleanup failure",
                            e.server.as_ref().map_or("", |s| s.srvname.as_str())
                        ));
                        break;
                    }
                    let sql = if sub {
                        format!("RELEASE SAVEPOINT s{curlevel}")
                    } else if read_only_level > 0 && !e.xact_read_only {
                        "SET TRANSACTION READ ONLY; COMMIT TRANSACTION".to_string()
                    } else {
                        "COMMIT TRANSACTION".to_string()
                    };
                    e.changing_xact_state = true;
                    if let Err(err) = do_sql_command(&mut conn, &sql, None) {
                        result = Err(err);
                        break;
                    }
                    e.changing_xact_state = false;
                    if !sub {
                        if e.have_prep_stmt && e.have_error {
                            let _ = exec_query(&mut conn, "DEALLOCATE ALL", None);
                        }
                        e.have_prep_stmt = false;
                        e.have_error = false;
                    }
                }
                XactEvent::PrePrepare => {
                    result = Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot PREPARE a transaction that has operated on postgres_fdw foreign tables"
                    ));
                    break;
                }
                XactEvent::Abort | XactEvent::SubAbort => {
                    abort_cleanup(e, &mut conn, !sub, warnings);
                }
            }
        }
        // pgfdw_reset_xact_state
        if sub {
            e.xact_depth -= 1;
        } else {
            e.xact_depth = 0;
            let conn = conn.borrow();
            if conn.is_bad()
                || conn.transaction_status() != Some(XactStatus::Idle)
                || e.changing_xact_state
                || e.invalidated
                || !e.keep_connections
            {
                drop(conn);
                e.conn = None;
            }
        }
    }
    if !sub || read_only_level == curlevel {
        c.read_only_level = 0;
        for e in c.entries.values_mut() {
            e.xact_read_only = false;
        }
    }
    if !sub && result.is_ok() {
        c.got_connection = false;
        c.cursor_number = 0;
    }
    result
}

/// `pgfdw_abort_cleanup`.
fn abort_cleanup(e: &mut Entry, conn: &mut Conn, toplevel: bool, warnings: &mut Vec<PgError>) {
    if e.changing_xact_state {
        return;
    }
    e.changing_xact_state = true;
    e.have_error = true;
    if conn.transaction_status().is_none() && !cancel_query(conn, warnings) {
        return;
    }
    let sql = if toplevel {
        "ABORT TRANSACTION".to_string()
    } else {
        format!(
            "ROLLBACK TO SAVEPOINT s{0}; RELEASE SAVEPOINT s{0}",
            e.xact_depth
        )
    };
    if !exec_cleanup_query(conn, &sql, false, warnings) {
        return;
    }
    if toplevel {
        if e.have_prep_stmt
            && e.have_error
            && !exec_cleanup_query(conn, "DEALLOCATE ALL", true, warnings)
        {
            return;
        }
        e.have_prep_stmt = false;
        e.have_error = false;
    }
    e.changing_xact_state = false;
}

/// `pgfdw_cancel_query`: cancel the running query and drain its results.
fn cancel_query(conn: &mut Conn, warnings: &mut Vec<PgError>) -> bool {
    if let Err(m) = conn.cancel() {
        warnings.push(report!(
            Warning,
            sqlstate::CONNECTION_FAILURE,
            "could not send cancel request: %s",
            m.trim_end()
        ));
        return false;
    }
    drain(conn)
}

/// Wait out the query in progress (up to 30 s, CONNECTION_CLEANUP_TIMEOUT).
fn drain(conn: &mut Conn) -> bool {
    let end = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        while conn.is_busy() {
            if std::time::Instant::now() > end || !conn.wait(Duration::from_millis(100)) {
                return false;
            }
        }
        if conn.get_result().is_none() {
            return !conn.is_bad();
        }
    }
}

/// `pgfdw_exec_cleanup_query`.
fn exec_cleanup_query(
    conn: &mut Conn,
    sql: &str,
    ignore_errors: bool,
    warnings: &mut Vec<PgError>,
) -> bool {
    if !conn.send_query(sql) {
        let mut w = report(conn, None, Some(sql));
        w.severity = Severity::Warning;
        warnings.push(w);
        return false;
    }
    let end = std::time::Instant::now() + Duration::from_secs(30);
    let mut last = None;
    loop {
        while conn.is_busy() {
            if std::time::Instant::now() > end || !conn.wait(Duration::from_millis(100)) {
                return false;
            }
        }
        match conn.get_result() {
            Some(r) => last = Some(r),
            None => break,
        }
    }
    match last {
        Some(r) if r.status != Status::CommandOk => {
            if !ignore_errors {
                let mut w = report(conn, Some(&r), Some(sql));
                w.severity = Severity::Warning;
                warnings.push(w);
            }
            ignore_errors
        }
        _ => true,
    }
}

/// (server name, user name, valid, used in xact, remote pid)
pub(crate) type ConnInfo = (Option<String>, Option<String>, bool, bool, i32);

/// `postgres_fdw_get_connections(_1_2)`: (server name, user name, valid,
/// used in xact, closed, remote pid) of each open connection.
pub(crate) fn connections(cat: &CatalogSnapshot, cache: &RefCell<Cache>) -> Vec<ConnInfo> {
    let mut c = cache.borrow_mut();
    let mut out = Vec::new();
    for (umid, e) in c.entries.iter_mut() {
        let Some(conn) = &e.conn else {
            continue;
        };
        let server = cat.server_by_oid(e.serverid);
        let mapping = cat.user_mapping_by_oid(*umid);
        if server != e.server.as_ref() || mapping != e.mapping.as_ref() {
            e.invalidated = true;
        }
        if e.invalidated && e.xact_depth == 0 {
            e.conn = None;
            continue;
        }
        out.push((
            server.map(|s| s.srvname.clone()),
            mapping.map(|m| crate::foreigncmds::mapping_user_name(cat, m.umuser)),
            !e.invalidated,
            e.xact_depth > 0,
            conn.borrow().backend_pid(),
        ));
    }
    out
}

/// `disconnect_cached_connections` (`serverid` 0: all).
pub(crate) fn disconnect(
    cat: &CatalogSnapshot,
    cache: &RefCell<Cache>,
    serverid: Oid,
    warnings: &mut Vec<PgError>,
) -> bool {
    let mut result = false;
    for e in cache.borrow_mut().entries.values_mut() {
        if e.conn.is_none() || (serverid != 0 && e.serverid != serverid) {
            continue;
        }
        if e.xact_depth > 0 {
            warnings.push(match cat.server_by_oid(e.serverid) {
                None => report!(
                    Warning,
                    sqlstate::WARNING,
                    "cannot close dropped server connection because it is still in use"
                ),
                Some(s) => report!(
                    Warning,
                    sqlstate::WARNING,
                    "cannot close connection for server \"%s\" because it is still in use",
                    s.srvname.as_str()
                ),
            });
        } else {
            e.conn = None;
            result = true;
        }
    }
    result
}
