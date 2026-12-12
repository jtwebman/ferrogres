//! postgres_fdw's connection cache and remote transactions
//! (contrib/postgres_fdw/connection.c).
//!
//! The cache is the session's state of the library ([`Cx::session_state`]),
//! keyed by user mapping; [`XactCallback`] ends the remote (sub)transactions
//! as upstream's `RegisterXactCallback`/`RegisterSubXactCallback` do.
//! Invalidation (`pgfdw_inval_callback`): an entry keeps the server and user
//! mapping it connected with and is invalidated once they differ.

use ext::fdw::{Server, UserMapping};
use ext::hooks::{SubXactEvent, XactEvent, XactHook};
use ext::{Cx, Error, Level, Oid, Result, SqlState, args, error, report, sqlstate};
use pgclient::{Conn, PgResult, Status, XactStatus};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

/// A shared remote connection.
pub(super) type PgConn = Rc<RefCell<Conn>>;

/// `ConnCacheEntry`.
struct Entry {
    conn: Option<PgConn>,
    serverid: Oid,
    /// 0 = no remote xact, 1 = main xact open, 2 = one savepoint, ...
    xact_depth: u32,
    have_prep_stmt: bool,
    have_error: bool,
    /// The remote (sub)transaction is read-only.
    xact_read_only: bool,
    changing_xact_state: bool,
    invalidated: bool,
    keep_connections: bool,
    /// What it connected with (gone = `None`).
    server: Option<Server>,
    mapping: Option<UserMapping>,
}

/// `ConnectionHash` and the per-transaction counters.
#[derive(Default)]
pub(super) struct Cache {
    entries: BTreeMap<Oid, Entry>,
    got_connection: bool,
    /// Nesting level of the topmost read-only local transaction (0: none).
    read_only_level: u32,
    cursor_number: u32,
    prep_stmt_number: u32,
}

/// The session's cache.
pub(super) fn cache(cx: &dyn Cx) -> Result<Rc<RefCell<Cache>>> {
    let st = cx.session_state("postgres_fdw", &mut || {
        Rc::new(RefCell::new(Cache::default()))
    })?;
    st.downcast::<RefCell<Cache>>().map_err(|_| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "postgres_fdw session state has the wrong type"
        )
    })
}

/// `MappingUserName`.
pub(super) fn mapping_user_name(cx: &dyn Cx, user: Oid) -> String {
    match user {
        0 => "public".into(),
        u => cx.role_name(u).unwrap_or_default(),
    }
}

/// `GetUserMapping`.
pub(super) fn user_mapping(cx: &dyn Cx, user: Oid, server: Oid) -> Result<UserMapping> {
    cx.user_mapping_for(user, server)?.ok_or_else(|| {
        let srvname = cx
            .foreign_server(server)
            .ok()
            .flatten()
            .map_or_else(String::new, |s| s.name);
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "user mapping not found for user \"%s\", server \"%s\"",
            mapping_user_name(cx, user),
            srvname
        )
    })
}

/// `GetConnection` of server `server` for the current user.
pub(super) fn connect_server(cx: &dyn Cx, server: Oid, will_prep_stmt: bool) -> Result<PgConn> {
    connect_as(cx, 0, server, will_prep_stmt)
}

/// `GetConnection` of server `server` for `user` (a scan's
/// `checkAsUser`; 0: the current user).
pub(super) fn connect_as(
    cx: &dyn Cx,
    user: Oid,
    server: Oid,
    will_prep_stmt: bool,
) -> Result<PgConn> {
    let user = if user == 0 { cx.current_user() } else { user };
    let um = user_mapping(cx, user, server)?;
    get_connection(cx, &um, will_prep_stmt)
}

fn bool_opt(opts: &ext::fdw::Options, name: &str, default: bool) -> bool {
    (ext::fdw::option(opts, name))
        .and_then(|v| super::option::def_bool(name, v).ok())
        .unwrap_or(default)
}

/// `GetConnection`: the connection for user mapping `um`, with a remote
/// transaction open at the current nesting level.
pub(super) fn get_connection(
    cx: &dyn Cx,
    um: &UserMapping,
    will_prep_stmt: bool,
) -> Result<PgConn> {
    // (the transaction callbacks run once the library is loaded)
    let _ = cx.load_library("postgres_fdw");
    let cache = cache(cx)?;
    let umid = um.umid;
    let server = cx.foreign_server(um.server)?;
    {
        let mut c = cache.borrow_mut();
        c.got_connection = true;
        let e = c.entries.entry(umid).or_insert_with(|| Entry {
            conn: None,
            serverid: um.server,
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
        reject_incomplete(cx, e)?;
        if e.conn.is_some() && (e.server != server || e.mapping.as_ref() != Some(um)) {
            e.invalidated = true;
        }
        if e.conn.is_some() && e.invalidated && e.xact_depth == 0 {
            e.conn = None;
        }
    }
    let new = cache.borrow().entries[&umid].conn.is_none();
    if new {
        make_new_connection(cx, &cache, um, server.as_ref())?;
    }
    if let Err(err) = begin_remote_xact(cx, &cache, um) {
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
        if let Some(e) = cache.borrow_mut().entries.get_mut(&umid) {
            e.conn = None;
        }
        make_new_connection(cx, &cache, um, server.as_ref())?;
        begin_remote_xact(cx, &cache, um)?;
    }
    let mut c = cache.borrow_mut();
    let e = c.entries.get_mut(&umid).expect("made above");
    e.have_prep_stmt |= will_prep_stmt;
    Ok(e.conn.clone().expect("connected above"))
}

/// `make_new_connection`.
fn make_new_connection(
    cx: &dyn Cx,
    cache: &RefCell<Cache>,
    um: &UserMapping,
    server: Option<&Server>,
) -> Result<()> {
    let conn = connect_pg_server(cx, um, server)?;
    let mut c = cache.borrow_mut();
    let e = c.entries.get_mut(&um.umid).expect("made by get_connection");
    e.xact_depth = 0;
    e.have_prep_stmt = false;
    e.have_error = false;
    e.changing_xact_state = false;
    e.invalidated = false;
    e.serverid = um.server;
    e.keep_connections = server.is_none_or(|s| bool_opt(&s.options, "keep_connections", true));
    e.server = server.cloned();
    e.mapping = Some(um.clone());
    e.conn = Some(Rc::new(RefCell::new(conn)));
    Ok(())
}

/// `connect_pg_server`.
// matches contrib/postgres_fdw/connection.c connect_pg_server
fn connect_pg_server(cx: &dyn Cx, um: &UserMapping, server: Option<&Server>) -> Result<Conn> {
    let srvname = server.map_or("", |s| s.name.as_str());
    // construct_connection_params
    let mut opts: Vec<(String, String)> = Vec::new();
    let srvopts = server.map(|s| s.options.as_slice()).unwrap_or_default();
    for (k, v) in srvopts.iter().chain(&um.options) {
        if super::option::is_libpq_option(k) {
            opts.push((k.clone(), v.clone()));
        }
    }
    if let Some(a) = cx
        .guc("postgres_fdw.application_name")?
        .filter(|s| !s.is_empty())
    {
        opts.push(("application_name".into(), a));
    }
    if let Some(i) = opts.iter().rposition(|(k, _)| k == "application_name") {
        let app = cx.guc("application_name")?.unwrap_or_default();
        let user = cx.role_name(cx.current_user()).unwrap_or_default();
        let v = super::option::process_appname(
            &opts[i].1,
            &app,
            cx.backend_pid(),
            &cx.database_name(),
            &user,
            &cx.guc("cluster_name")?.unwrap_or_default(),
            cx.session_start(),
        );
        if v.is_empty() {
            opts.remove(i);
        } else {
            opts[i].1 = v;
        }
    }
    opts.push(("fallback_application_name".into(), "postgres_fdw".into()));
    opts.push(("client_encoding".into(), "UTF8".into()));
    let superuser = cx.superuser();
    let has_pw = opts.iter().any(|(k, v)| k == "password" && !v.is_empty());
    let pw_required = bool_opt(&um.options, "password_required", true);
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
    let mut conn = Conn::connect_opts(opts, &|k: &str| cx.env_var(k)).map_err(|msg| {
        error!(
            sqlstate::SQLCLIENT_UNABLE_TO_ESTABLISH_SQLCONNECTION,
            "could not connect to server \"%s\"", srvname
        )
        .detail("%s", args![msg.trim_end()])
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
fn begin_remote_xact(cx: &dyn Cx, cache: &RefCell<Cache>, um: &UserMapping) -> Result<()> {
    let nest = cx.xact_nest_level();
    let curlevel = nest + 1;
    let serializable = cx.guc("transaction_isolation")?.as_deref() == Some("serializable");
    let deferrable = cx.guc("transaction_deferrable")?.as_deref() == Some("on");
    let mut c = cache.borrow_mut();
    // ponytail: the topmost read-only local level isn't known; the level
    // where the first read-only use happens stands for it (differs only for
    // a read-only mode set in an enclosing level after the remote
    // transaction started).
    if cx.xact_read_only() && c.read_only_level == 0 {
        c.read_only_level = if nest == 0 { 1 } else { curlevel };
    }
    let read_only_level = c.read_only_level;
    let e = c.entries.get_mut(&um.umid).expect("made by get_connection");
    let conn = e.conn.clone().expect("connected");
    let mut conn = conn.borrow_mut();
    if e.xact_depth == 0 {
        let ro = read_only_level == 1;
        let mut sql = String::from("START TRANSACTION ISOLATION LEVEL ");
        sql.push_str(if serializable {
            "SERIALIZABLE"
        } else {
            "REPEATABLE READ"
        });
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
fn reject_incomplete(cx: &dyn Cx, e: &Entry) -> Result<()> {
    if e.conn.is_none() || !e.changing_xact_state {
        return Ok(());
    }
    let name = (cx.foreign_server(e.serverid).ok().flatten()).map_or_else(String::new, |s| s.name);
    Err(error!(
        sqlstate::CONNECTION_EXCEPTION,
        "connection to server \"%s\" cannot be used due to abort cleanup failure", name
    ))
}

/// `GetCursorNumber`.
pub(super) fn cursor_number(cx: &dyn Cx) -> Result<u32> {
    let c = cache(cx)?;
    let mut c = c.borrow_mut();
    c.cursor_number += 1;
    Ok(c.cursor_number)
}

/// `GetPrepStmtNumber`.
pub(super) fn prep_stmt_number(cx: &dyn Cx) -> Result<u32> {
    let c = cache(cx)?;
    let mut c = c.borrow_mut();
    c.prep_stmt_number += 1;
    Ok(c.prep_stmt_number)
}

/// `pgfdw_get_result`: the last result of the query in progress, waiting
/// for it interruptibly (`cx`: whose cancel to check).
pub(super) fn get_result(conn: &mut Conn, cx: Option<&dyn Cx>) -> Result<Option<PgResult>> {
    let mut last = None;
    loop {
        while conn.is_busy() {
            if let Some(cx) = cx {
                cx.check_for_interrupts()?;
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
pub(super) fn exec_query(conn: &mut Conn, sql: &str, cx: Option<&dyn Cx>) -> Result<PgResult> {
    if !conn.send_query(sql) {
        return Ok(PgResult::client_error(conn.error_message()));
    }
    Ok(get_result(conn, cx)?.unwrap_or_else(|| PgResult::client_error(conn.error_message())))
}

/// [`exec_query`] of a query returning rows; a failure is reported.
pub(super) fn query_rows(conn: &mut Conn, sql: &str, cx: &dyn Cx) -> Result<PgResult> {
    let res = exec_query(conn, sql, Some(cx))?;
    if res.status != Status::TuplesOk {
        return Err(report(conn, Some(&res), Some(sql)));
    }
    Ok(res)
}

/// `do_sql_command`.
pub(super) fn do_sql_command(conn: &mut Conn, sql: &str, cx: Option<&dyn Cx>) -> Result<()> {
    if !conn.send_query(sql) {
        return Err(report(conn, None, Some(sql)));
    }
    match get_result(conn, cx)? {
        Some(r) if r.status == Status::CommandOk => Ok(()),
        r => Err(report(conn, r.as_ref(), Some(sql))),
    }
}

/// `pgfdw_report_error` at ERROR: remote error `res` (or the connection's
/// error message) as ours, with the remote SQL in its context.
// matches contrib/postgres_fdw/connection.c pgfdw_report_internal
pub(super) fn report(conn: &Conn, res: Option<&PgResult>, sql: Option<&str>) -> Error {
    let f = |c| res.and_then(|r| r.field(c));
    let code = (f(b'C').filter(|c| c.len() == 5))
        .and_then(|c| Some(SqlState(c.as_bytes().try_into().ok()?)))
        .unwrap_or(sqlstate::CONNECTION_FAILURE);
    let primary = f(b'M').unwrap_or_else(|| conn.error_message().trim_end().to_string());
    let mut e = if primary.is_empty() {
        error!(code, "could not obtain message string for remote error")
    } else {
        error!(code, "%s", primary)
    };
    if let Some(d) = f(b'D') {
        e = e.detail("%s", args![d]);
    }
    if let Some(h) = f(b'H') {
        e = e.hint("%s", args![h]);
    }
    if let Some(w) = f(b'W') {
        e = e.context("%s", args![w]);
    }
    if let Some(sql) = sql {
        e = e.context("remote SQL command: %s", args![sql]);
    }
    e
}

/// The transaction events postgres_fdw handles.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Event {
    PreCommit,
    PrePrepare,
    Abort,
    SubPreCommit,
    SubAbort,
}

/// `pgfdw_xact_callback` and `pgfdw_subxact_callback`.
pub(super) struct XactCallback;

impl XactHook for XactCallback {
    fn xact(&self, cx: &dyn Cx, event: XactEvent) -> Result<()> {
        let ev = match event {
            XactEvent::PreCommit | XactEvent::ParallelPreCommit => Event::PreCommit,
            XactEvent::PrePrepare => Event::PrePrepare,
            XactEvent::Abort | XactEvent::ParallelAbort => Event::Abort,
            _ => return Ok(()),
        };
        xact_callback(cx, ev, 1)
    }

    fn subxact(&self, cx: &dyn Cx, event: SubXactEvent, level: u32) -> Result<()> {
        let ev = match event {
            SubXactEvent::PreCommit => Event::SubPreCommit,
            SubXactEvent::Abort => Event::SubAbort,
            _ => return Ok(()),
        };
        xact_callback(cx, ev, level)
    }
}

/// A (sub)transaction end; `curlevel` is the nesting level ending (1 =
/// top). WARNINGs go to `cx`'s notices.
// matches contrib/postgres_fdw/connection.c pgfdw_xact_callback
fn xact_callback(cx: &dyn Cx, event: Event, curlevel: u32) -> Result<()> {
    let cache = cache(cx)?;
    let mut c = cache.borrow_mut();
    if !c.got_connection {
        return Ok(());
    }
    let sub = matches!(event, Event::SubPreCommit | Event::SubAbort);
    // the local transaction may have become read-only since the last
    // remote operation
    if event == Event::PreCommit && c.read_only_level == 0 && cx.xact_read_only() {
        c.read_only_level = 1;
    }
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
                Event::PreCommit | Event::SubPreCommit => {
                    if e.changing_xact_state {
                        let name = e.server.as_ref().map_or("", |s| s.name.as_str());
                        result = Err(error!(
                            sqlstate::CONNECTION_EXCEPTION,
                            "connection to server \"%s\" cannot be used due to abort cleanup failure",
                            name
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
                Event::PrePrepare => {
                    result = Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot PREPARE a transaction that has operated on postgres_fdw foreign tables"
                    ));
                    break;
                }
                Event::Abort | Event::SubAbort => abort_cleanup(cx, e, &mut conn, !sub),
            }
        }
        // pgfdw_reset_xact_state
        if sub {
            e.xact_depth -= 1;
        } else {
            e.xact_depth = 0;
            let drop_it = {
                let conn = conn.borrow();
                conn.is_bad()
                    || conn.transaction_status() != Some(XactStatus::Idle)
                    || e.changing_xact_state
                    || e.invalidated
                    || !e.keep_connections
            };
            if drop_it {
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

fn warning(mut e: Error) -> Error {
    e.level = Level::Warning;
    e
}

/// `pgfdw_abort_cleanup`.
fn abort_cleanup(cx: &dyn Cx, e: &mut Entry, conn: &mut Conn, toplevel: bool) {
    if e.changing_xact_state {
        return;
    }
    e.changing_xact_state = true;
    e.have_error = true;
    if conn.transaction_status().is_none() && !cancel_query(cx, conn) {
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
    if !exec_cleanup_query(cx, conn, &sql, false) {
        return;
    }
    if toplevel {
        if e.have_prep_stmt && e.have_error && !exec_cleanup_query(cx, conn, "DEALLOCATE ALL", true)
        {
            return;
        }
        e.have_prep_stmt = false;
        e.have_error = false;
    }
    e.changing_xact_state = false;
}

/// `pgfdw_cancel_query`: cancel the running query and drain its results.
fn cancel_query(cx: &dyn Cx, conn: &mut Conn) -> bool {
    if let Err(m) = conn.cancel() {
        cx.notice(report!(
            Warning,
            sqlstate::CONNECTION_FAILURE,
            "could not send cancel request: %s",
            m.trim_end()
        ));
        return false;
    }
    // wait out the query in progress (CONNECTION_CLEANUP_TIMEOUT)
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
fn exec_cleanup_query(cx: &dyn Cx, conn: &mut Conn, sql: &str, ignore_errors: bool) -> bool {
    if !conn.send_query(sql) {
        cx.notice(warning(report(conn, None, Some(sql))));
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
                cx.notice(warning(report(conn, Some(&r), Some(sql))));
            }
            ignore_errors
        }
        _ => true,
    }
}

/// (server name, user name, valid, used in xact, remote pid)
pub(super) type ConnInfo = (Option<String>, Option<String>, bool, bool, i32);

/// `postgres_fdw_get_connections(_1_2)`'s open connections.
pub(super) fn connections(cx: &dyn Cx) -> Result<Vec<ConnInfo>> {
    let cache = cache(cx)?;
    let mut c = cache.borrow_mut();
    let mut out = Vec::new();
    for (&umid, e) in c.entries.iter_mut() {
        let Some(conn) = &e.conn else {
            continue;
        };
        let server = cx.foreign_server(e.serverid)?;
        let mapping = cx.user_mapping_by_id(umid)?;
        if server != e.server || mapping != e.mapping {
            e.invalidated = true;
        }
        if e.invalidated && e.xact_depth == 0 {
            e.conn = None;
            continue;
        }
        out.push((
            server.map(|s| s.name),
            mapping.map(|m| mapping_user_name(cx, m.user)),
            !e.invalidated,
            e.xact_depth > 0,
            conn.borrow().backend_pid(),
        ));
    }
    Ok(out)
}

/// `disconnect_cached_connections` (`serverid` 0: all).
pub(super) fn disconnect(cx: &dyn Cx, serverid: Oid) -> Result<bool> {
    let cache = cache(cx)?;
    let mut result = false;
    for e in cache.borrow_mut().entries.values_mut() {
        if e.conn.is_none() || (serverid != 0 && e.serverid != serverid) {
            continue;
        }
        if e.xact_depth > 0 {
            cx.notice(match cx.foreign_server(e.serverid)? {
                None => report!(
                    Warning,
                    sqlstate::WARNING,
                    "cannot close dropped server connection because it is still in use"
                ),
                Some(s) => report!(
                    Warning,
                    sqlstate::WARNING,
                    "cannot close connection for server \"%s\" because it is still in use",
                    s.name
                ),
            });
        } else {
            e.conn = None;
            result = true;
        }
    }
    Ok(result)
}
