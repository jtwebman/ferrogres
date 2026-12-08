//! contrib/dblink: queries on other servers through [`pgclient`].
//!
//! The persistent connections (the unnamed one and the named ones) live in
//! the session ([`State`]). Rows come back as text and are converted with
//! the input functions of the FROM clause's column definitions, under the
//! remote DateStyle/IntervalStyle (`applyRemoteGucs`).
// matches contrib/dblink/dblink.c

use crate::exec::expr::Row;
use crate::exec::funcs::{FnCx, Native, Rows};
use crate::exec::typeio::{self, IoCx};
use errors::{Msg, PgError, Result, Severity, SqlState, error, sqlstate};
use pgclient::{Conn, PgResult, Status};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use storage::Oid;
use types::Datum;
use types::typoid::{BOOL, TEXT};

/// A persistent connection (`remoteConn`).
pub(crate) struct RConn {
    conn: RefCell<Conn>,
    open_cursors: Cell<i32>,
    new_xact: Cell<bool>,
    /// A dblink call is converting rows read from it (`materializingResult`).
    in_use: Cell<bool>,
}

/// The session's connections (`pconn`, `remoteConnHash`).
#[derive(Default)]
pub(crate) struct State {
    unnamed: Option<Rc<RConn>>,
    named: BTreeMap<String, Rc<RConn>>,
    /// The unnamed connection is in use even while not connected (the
    /// mark is `pconn`'s, which outlives its PGconn).
    unnamed_in_use: Rc<Cell<bool>>,
}

/// Environment variables set by the session (regress.c `regress_setenv`),
/// what libpq reads before the process environment.
pub(crate) fn session_env(cx: &FnCx) -> impl Fn(&str) -> Option<String> {
    let vars = cx
        .io
        .env
        .map(|e| e.session.env_vars.borrow().clone())
        .unwrap_or_default();
    move |k: &str| vars.get(k).cloned()
}

fn text(d: &Option<Datum>) -> String {
    d.as_ref()
        .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
        .unwrap_or_default()
}

fn text_datum(s: &str) -> Datum {
    Datum::from_bytes(s.as_bytes().to_vec())
}

fn state<'a>(cx: &'a FnCx) -> Result<&'a RefCell<State>> {
    Ok(&cx.env()?.session.dblink)
}

/// `truncate_identifier`.
fn key(name: &str) -> String {
    let mut n = name.to_string();
    if n.len() > 63 {
        let mut end = 63;
        while !n.is_char_boundary(end) {
            end -= 1;
        }
        n.truncate(end);
    }
    n
}

fn by_name(cx: &FnCx, name: &str) -> Result<Option<Rc<RConn>>> {
    Ok(state(cx)?.borrow().named.get(&key(name)).cloned())
}

/// `dblink_conn_not_avail`.
fn not_avail(conname: Option<&str>) -> PgError {
    match conname {
        Some(c) => error!(
            sqlstate::CONNECTION_DOES_NOT_EXIST,
            "connection \"%s\" not available", c
        ),
        None => error!(
            sqlstate::CONNECTION_DOES_NOT_EXIST,
            "connection not available"
        ),
    }
}

/// `dblink_check_conn_not_in_use`.
fn check_not_in_use(in_use: bool, conname: Option<&str>) -> Result<()> {
    if !in_use {
        return Ok(());
    }
    Err(match conname {
        Some(c) => error!(
            sqlstate::OBJECT_IN_USE,
            "connection \"%s\" is already in use", c
        ),
        None => error!(sqlstate::OBJECT_IN_USE, "connection is already in use"),
    })
}

/// The unnamed connection, if connected, and whether it's in use.
fn unnamed(cx: &FnCx) -> Result<(Option<Rc<RConn>>, bool)> {
    let st = state(cx)?.borrow();
    Ok((st.unnamed.clone(), st.unnamed_in_use.get()))
}

/// A connection to run something on: a persistent one (`true`: the
/// unnamed one) or one made just for this call (`dblink_get_conn`).
enum Target {
    Persistent(Rc<RConn>, bool),
    Transient(Box<RefCell<Conn>>),
}

impl Target {
    fn conn(&self) -> &RefCell<Conn> {
        match self {
            Target::Persistent(r, _) => &r.conn,
            Target::Transient(c) => c,
        }
    }
}

/// Resolve `conname_or_str` (`dblink_get_conn`): a named connection, or a
/// new one from a server name or connection string.
fn get_conn(cx: &FnCx, conname_or_str: &str) -> Result<(Target, Option<String>)> {
    if let Some(r) = by_name(cx, conname_or_str)? {
        check_not_in_use(r.in_use.get(), Some(conname_or_str))?;
        return Ok((
            Target::Persistent(r, false),
            Some(conname_or_str.to_string()),
        ));
    }
    let connstr = connect_string(cx, conname_or_str)?.unwrap_or_else(|| conname_or_str.into());
    connstr_check(cx, &connstr)?;
    check_proxy_conninfo(&connstr)?;
    let conn = connect(cx, &connstr)?;
    security_check(cx, &conn, &connstr)?;
    Ok((Target::Transient(Box::new(RefCell::new(conn))), None))
}

/// Run `f`, which converts rows read from `t`, with `t` marked in use
/// (`materializingResult`).
fn converting<T>(cx: &FnCx, t: &Target, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let mark: Rc<Cell<bool>> = match t {
        Target::Persistent(_, true) => state(cx)?.borrow().unnamed_in_use.clone(),
        Target::Persistent(r, false) => {
            r.in_use.set(true);
            let res = f();
            r.in_use.set(false);
            return res;
        }
        Target::Transient(_) => return f(),
    };
    mark.set(true);
    let res = f();
    mark.set(false);
    res
}

/// `libpqsrv_connect` + the could-not-establish error.
fn connect(cx: &FnCx, connstr: &str) -> Result<Conn> {
    let env = session_env(cx);
    Conn::connect(connstr, &env).map_err(|msg| {
        error!(
            sqlstate::SQLCLIENT_UNABLE_TO_ESTABLISH_SQLCONNECTION,
            "could not establish connection"
        )
        .detail("%s", errors::args![msg.trim_end()])
    })
}

/// `libpqsrv_check_proxy_conninfo`.
fn check_proxy_conninfo(connstr: &str) -> Result<()> {
    let opts = pgclient::conninfo::parse(connstr).map_err(|e| {
        error!(
            sqlstate::SQLCLIENT_UNABLE_TO_ESTABLISH_SQLCONNECTION,
            "could not establish connection"
        )
        .detail("%s", errors::args![e.trim_end()])
    })?;
    check_proxy_opts(&opts)
}

/// `libpqsrv_check_proxy_conninfo_opts`, in libpq's option order.
pub(crate) fn check_proxy_opts(opts: &[(String, String)]) -> Result<()> {
    for o in pgclient::conninfo::OPTIONS {
        if opts.iter().any(|(k, _)| k == o.keyword) && !is_valid_proxy_option(o.keyword) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to set connection option \"%s\"", o.keyword
            ));
        }
    }
    Ok(())
}

/// `libpqsrv_is_valid_proxy_option`.
// matches src/backend/libpq/be-fe-helpers.c libpqsrv_is_valid_proxy_option
fn is_valid_proxy_option(kw: &str) -> bool {
    !(kw.starts_with("oauth_") || kw == "sslkeylogfile")
}

fn connstr_has_pw(connstr: &str) -> bool {
    pgclient::conninfo::parse(connstr)
        .is_ok_and(|o| o.iter().any(|(k, v)| k == "password" && !v.is_empty()))
}

/// Whether the caller counts as superuser: `dblink_connect_u` is SECURITY
/// DEFINER, so it runs as its (superuser) owner.
fn superuser(cx: &FnCx) -> Result<bool> {
    let env = cx.env()?;
    Ok(env.superuser || DEFINER.with(Cell::get))
}

thread_local! {
    /// Set while a SECURITY DEFINER dblink function runs as its owner.
    // ponytail: the executor doesn't switch users for C functions; the
    // definer variants set this for their call.
    static DEFINER: Cell<bool> = const { Cell::new(false) };
}

/// `dblink_connstr_check`.
fn connstr_check(cx: &FnCx, connstr: &str) -> Result<()> {
    if superuser(cx)? || connstr_has_pw(connstr) {
        return Ok(());
    }
    Err(error!(
        sqlstate::S_R_E_PROHIBITED_SQL_STATEMENT_ATTEMPTED,
        "password or GSSAPI delegated credentials required"
    )
    .detail(
        "Non-superusers must provide a password in the connection string or send delegated GSSAPI credentials.",
        vec![],
    ))
}

/// `dblink_security_check`.
fn security_check(cx: &FnCx, conn: &Conn, connstr: &str) -> Result<()> {
    if superuser(cx)? || (conn.used_password() && connstr_has_pw(connstr)) {
        return Ok(());
    }
    Err(error!(
        sqlstate::S_R_E_PROHIBITED_SQL_STATEMENT_ATTEMPTED,
        "password or GSSAPI delegated credentials required"
    )
    .detail(
        "Non-superusers may only connect using credentials they provide, eg: password in connection string or delegated GSSAPI credentials.",
        vec![],
    )
    .hint(
        "Ensure provided credentials match target server's authentication method.",
        vec![],
    ))
}

/// `get_connect_string`: the connection string of foreign server
/// `servername`, if there is one.
fn connect_string(cx: &FnCx, servername: &str) -> Result<Option<String>> {
    let cat = cx.io.cat;
    let Some(srv) = cat.server_by_name(&key(servername)) else {
        return Ok(None);
    };
    let env = cx.env()?;
    let um = cat
        .user_mapping(env.role, srv.oid)
        .or_else(|| cat.user_mapping(0, srv.oid));
    let Some(um) = um else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "user mapping not found for user \"%s\", server \"%s\"",
            crate::foreigncmds::mapping_user_name(cat, env.role),
            srv.srvname.as_str()
        ));
    };
    if !cat.is_superuser(env.role)
        && !cat.object_aclcheck(
            catalog::PG_FOREIGN_SERVER_RELID,
            srv.oid,
            env.role,
            catalog::ACL_USAGE,
        )
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for foreign server %s",
            srv.srvname.as_str()
        ));
    }
    let fdw = cat.fdw_by_oid(srv.srvfdw);
    let mut buf = String::new();
    let lists = [
        (
            fdw.and_then(|f| f.fdwoptions.clone()),
            catalog::PG_FOREIGN_DATA_WRAPPER,
        ),
        (srv.srvoptions.clone(), catalog::PG_FOREIGN_SERVER_RELID),
        (um.umoptions.clone(), catalog::PG_USER_MAPPING),
    ];
    for (opts, context) in lists {
        for o in opts.unwrap_or_default() {
            let (k, v) = crate::fdw::untransform(&o);
            if is_valid_option(&k, context) {
                buf.push_str(&format!("{k}='{}' ", escape_param_str(&v)));
            }
        }
    }
    Ok(Some(buf))
}

/// `escape_param_str`.
pub(crate) fn escape_param_str(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        if c == '\\' || c == '\'' {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

/// `is_valid_dblink_option`.
fn is_valid_option(kw: &str, context: Oid) -> bool {
    let Some(o) = pgclient::conninfo::option(kw) else {
        return false;
    };
    if o.dispchar.contains('D') || kw == "client_encoding" || kw.starts_with("oauth_") {
        return false;
    }
    if kw == "user" || o.dispchar.contains('*') {
        context == catalog::PG_USER_MAPPING
    } else {
        context == catalog::PG_FOREIGN_SERVER_RELID
    }
}

/// `dblink_fdw_validator`.
pub(crate) fn fdw_validator(
    cat: &catalog::CatalogSnapshot,
    _user: Oid,
    _session: &crate::Session,
    options: &[String],
    context: Oid,
) -> Result<()> {
    let _ = cat;
    for o in options {
        let (k, v) = crate::fdw::untransform(o);
        let scram = k == "use_scram_passthrough"
            && (context == catalog::PG_FOREIGN_SERVER_RELID || context == catalog::PG_USER_MAPPING);
        if !scram && !is_valid_option(&k, context) {
            let valid: Vec<&str> = pgclient::conninfo::OPTIONS
                .iter()
                .map(|o| o.keyword)
                .filter(|k| is_valid_option(k, context))
                .collect();
            return Err(crate::foreigncmds::invalid_option(
                sqlstate::FDW_OPTION_NAME_NOT_FOUND,
                &k,
                &valid,
            ));
        }
        if scram {
            def_get_boolean(&k, &v)?;
        }
    }
    Ok(())
}

/// `defGetBoolean` of a string option.
pub(crate) fn def_get_boolean(name: &str, v: &str) -> Result<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "t" | "yes" | "y" | "on" | "1" => Ok(true),
        "false" | "f" | "no" | "n" | "off" | "0" => Ok(false),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a Boolean value", name
        )),
    }
}

/// `dblink_res_error`: report remote error `res` as an ERROR (`fail`) or
/// a NOTICE, with context "`what` on ... connection".
fn res_error(
    cx: &FnCx,
    conn: &Conn,
    conname: Option<&str>,
    res: &PgResult,
    fail: bool,
    what: &str,
) -> Result<()> {
    let code = res
        .field(b'C')
        .filter(|c| c.len() == 5)
        .map(|c| SqlState(c.as_bytes().try_into().unwrap()))
        .unwrap_or(sqlstate::CONNECTION_FAILURE);
    let primary = res
        .field(b'M')
        .unwrap_or_else(|| conn.error_message().trim_end().to_string());
    let mut e = if primary.is_empty() {
        error!(code, "could not obtain message string for remote error")
    } else {
        error!(code, "%s", primary)
    };
    if !fail {
        e.severity = Severity::Notice;
    }
    if let Some(d) = res.field(b'D') {
        e = e.detail("%s", errors::args![d]);
    }
    if let Some(h) = res.field(b'H') {
        e = e.hint("%s", errors::args![h]);
    }
    let ours = match conname {
        Some(c) => format!("{what} on dblink connection named \"{c}\""),
        None => format!("{what} on unnamed dblink connection"),
    };
    let ctx = match res.field(b'W') {
        Some(w) => format!("{w}\n{ours}"),
        None => ours,
    };
    e.context = Some(Msg {
        id: "%s",
        args: errors::args![ctx],
    });
    if fail {
        return Err(e);
    }
    cx.env()?.session.notices.borrow_mut().push(e);
    Ok(())
}

/// `dblink_res_internalerror`.
fn internal_error(conn: &Conn, what: &str) -> PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "%s: %s",
        what,
        conn.error_message().trim_end()
    )
}

/// The rows of `res` as values of the FROM clause's columns
/// (`materializeResult`).
fn materialize(cx: &FnCx, conn: &RefCell<Conn>, res: &PgResult) -> Result<Vec<Row>> {
    if res.status == Status::CommandOk {
        // one text column with the command status
        return Ok(vec![vec![Some(text_datum(&res.tag))]]);
    }
    if cx.coldefs.is_empty() && cx.rettype == catalog::pseudo::RECORD {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "function returning record called in context that cannot accept type record"
        ));
    }
    if res.fields.len() != cx.coldefs.len() {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "remote query result rowtype does not match the specified FROM clause rowtype"
        ));
    }
    if res.rows.is_empty() {
        return Ok(Vec::new());
    }
    let dt = remote_dt(cx.io.dt, &conn.borrow());
    let io = IoCx {
        cat: cx.io.cat,
        sp: cx.io.sp,
        cfg: cx.io.cfg,
        dt: dt.as_ref().unwrap_or(cx.io.dt),
        env: cx.io.env,
    };
    let mut out = Vec::with_capacity(res.rows.len());
    for (r, row) in res.rows.iter().enumerate() {
        let mut vals = Vec::with_capacity(row.len());
        for (i, (_, typ, typmod)) in cx.coldefs.iter().enumerate() {
            vals.push(match res.value(r, i) {
                Some(s) => Some(typeio::input(&io, *typ, s, *typmod)?),
                None => {
                    typeio::input_null(&io, *typ)?;
                    None
                }
            });
        }
        out.push(vals);
    }
    Ok(out)
}

/// `applyRemoteGucs`: the local DateTimeConfig with the remote session's
/// DateStyle and IntervalStyle, if they differ.
fn remote_dt(dt: &types::DateTimeConfig, conn: &Conn) -> Option<types::DateTimeConfig> {
    let ds = conn.parameter_status("DateStyle");
    let is = conn.parameter_status("IntervalStyle");
    let mut new = dt.clone();
    if let Some(ds) = ds
        && let Ok((s, o, _)) =
            types::datetime::check_datestyle(ds, (dt.date_style, dt.date_order), "ISO, MDY")
    {
        new.date_style = s;
        new.date_order = o;
    }
    if let Some(i) = is.and_then(types::datetime::interval_style) {
        new.interval_style = i;
    }
    (new.date_style != dt.date_style
        || new.date_order != dt.date_order
        || new.interval_style != dt.interval_style)
        .then_some(new)
}

fn rows(v: Vec<Row>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

fn is_bool(cx: &FnCx, i: usize) -> bool {
    cx.argtypes.get(i) == Some(&BOOL)
}

// --- the SQL functions -----------------------------------------------------------------------

/// `dblink_connect(text[, text])`.
fn dblink_connect(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (connname, conname_or_str) = match a.len() {
        2 => (Some(text(&a[0])), text(&a[1])),
        _ => (None, text(&a[0])),
    };
    let connstr = connect_string(cx, &conname_or_str)?.unwrap_or(conname_or_str);
    connstr_check(cx, &connstr)?;
    if let Some(n) = &connname
        && by_name(cx, n)?.is_some()
    {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "duplicate connection name"
        ));
    }
    if connname.is_none() {
        let (cur, in_use) = unnamed(cx)?;
        if cur.is_some() {
            check_not_in_use(in_use, None)?;
        }
    }
    check_proxy_conninfo(&connstr)?;
    let conn = connect(cx, &connstr)?;
    security_check(cx, &conn, &connstr)?;
    let rc = Rc::new(RConn {
        conn: RefCell::new(conn),
        open_cursors: Cell::new(0),
        new_xact: Cell::new(false),
        in_use: Cell::new(false),
    });
    let mut st = state(cx)?.borrow_mut();
    match connname {
        Some(n) => {
            st.named.insert(key(&n), rc);
        }
        None => st.unnamed = Some(rc),
    }
    Ok(Some(text_datum("OK")))
}

/// `dblink_connect_u`: as its SECURITY DEFINER owner.
fn dblink_connect_u(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    DEFINER.with(|d| d.set(true));
    let r = dblink_connect(cx, a);
    DEFINER.with(|d| d.set(false));
    r
}

/// `dblink_disconnect([text])`.
fn dblink_disconnect(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    if a.len() == 1 {
        let n = text(&a[0]);
        let r = by_name(cx, &n)?.ok_or_else(|| not_avail(Some(&n)))?;
        check_not_in_use(r.in_use.get(), Some(&n))?;
        state(cx)?.borrow_mut().named.remove(&key(&n));
    } else {
        let (cur, in_use) = unnamed(cx)?;
        if cur.is_none() {
            return Err(not_avail(None));
        }
        check_not_in_use(in_use, None)?;
        state(cx)?.borrow_mut().unnamed = None;
    }
    Ok(Some(text_datum("OK")))
}

/// A persistent connection by name, or the unnamed one (`conname` None),
/// checked available and not in use.
fn persistent_conn(cx: &FnCx, conname: Option<&str>) -> Result<(Rc<RConn>, bool)> {
    match conname {
        Some(n) => {
            let r = by_name(cx, n)?.ok_or_else(|| not_avail(Some(n)))?;
            check_not_in_use(r.in_use.get(), Some(n))?;
            Ok((r, false))
        }
        None => {
            let (cur, in_use) = unnamed(cx)?;
            let r = cur.ok_or_else(|| not_avail(None))?;
            check_not_in_use(in_use, None)?;
            Ok((r, true))
        }
    }
}

/// `dblink_open`.
fn dblink_open(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (conname, curname, sql, fail) = match a.len() {
        2 => (None, text(&a[0]), text(&a[1]), true),
        3 if is_bool(cx, 2) => (
            None,
            text(&a[0]),
            text(&a[1]),
            a[2].as_ref().unwrap().as_bool(),
        ),
        3 => (Some(text(&a[0])), text(&a[1]), text(&a[2]), true),
        _ => (
            Some(text(&a[0])),
            text(&a[1]),
            text(&a[2]),
            a[3].as_ref().unwrap().as_bool(),
        ),
    };
    let (rc, _) = persistent_conn(cx, conname.as_deref())?;
    let mut conn = rc.conn.borrow_mut();
    if conn.transaction_status() == Some(pgclient::XactStatus::Idle) {
        let res = conn.exec("BEGIN");
        if res.status != Status::CommandOk {
            return Err(internal_error(&conn, "begin error"));
        }
        rc.new_xact.set(true);
        rc.open_cursors.set(0);
    }
    if rc.new_xact.get() {
        rc.open_cursors.set(rc.open_cursors.get() + 1);
    }
    let res = conn.exec(&format!("DECLARE {curname} CURSOR FOR {sql}"));
    if res.status != Status::CommandOk {
        let what = format!("while opening cursor \"{curname}\"");
        res_error(cx, &conn, conname.as_deref(), &res, fail, &what)?;
        return Ok(Some(text_datum("ERROR")));
    }
    Ok(Some(text_datum("OK")))
}

/// `dblink_close`.
fn dblink_close(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (conname, curname, fail) = match a.len() {
        1 => (None, text(&a[0]), true),
        2 if is_bool(cx, 1) => (None, text(&a[0]), a[1].as_ref().unwrap().as_bool()),
        2 => (Some(text(&a[0])), text(&a[1]), true),
        _ => (
            Some(text(&a[0])),
            text(&a[1]),
            a[2].as_ref().unwrap().as_bool(),
        ),
    };
    let (rc, _) = persistent_conn(cx, conname.as_deref())?;
    let mut conn = rc.conn.borrow_mut();
    let res = conn.exec(&format!("CLOSE {curname}"));
    if res.status != Status::CommandOk {
        let what = format!("while closing cursor \"{curname}\"");
        res_error(cx, &conn, conname.as_deref(), &res, fail, &what)?;
        return Ok(Some(text_datum("ERROR")));
    }
    if rc.new_xact.get() {
        rc.open_cursors.set(rc.open_cursors.get() - 1);
        if rc.open_cursors.get() == 0 {
            rc.new_xact.set(false);
            let res = conn.exec("COMMIT");
            if res.status != Status::CommandOk {
                return Err(internal_error(&conn, "commit error"));
            }
        }
    }
    Ok(Some(text_datum("OK")))
}

/// `dblink_fetch`.
fn dblink_fetch(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let int = |d: &Option<Datum>| d.as_ref().unwrap().as_i32();
    let (conname, curname, howmany, fail) = match a.len() {
        4 => (
            Some(text(&a[0])),
            text(&a[1]),
            int(&a[2]),
            a[3].as_ref().unwrap().as_bool(),
        ),
        3 if is_bool(cx, 2) => (
            None,
            text(&a[0]),
            int(&a[1]),
            a[2].as_ref().unwrap().as_bool(),
        ),
        3 => (Some(text(&a[0])), text(&a[1]), int(&a[2]), true),
        _ => (None, text(&a[0]), int(&a[1]), true),
    };
    let (rc, unnamed) = persistent_conn(cx, conname.as_deref())?;
    let t = Target::Persistent(rc.clone(), unnamed);
    let res = rc
        .conn
        .borrow_mut()
        .exec(&format!("FETCH {howmany} FROM {curname}"));
    if !res.ok() {
        let what = format!("while fetching from cursor \"{curname}\"");
        res_error(cx, &rc.conn.borrow(), conname.as_deref(), &res, fail, &what)?;
        return rows(Vec::new());
    }
    if res.status == Status::CommandOk {
        return Err(error!(
            sqlstate::INVALID_CURSOR_NAME,
            "cursor \"%s\" does not exist",
            curname.as_str()
        ));
    }
    rows(converting(cx, &t, || materialize(cx, &rc.conn, &res))?)
}

/// `dblink(...)`: `dblink_record_internal` synchronous.
fn dblink_record(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let (first, sql, fail) = match a.len() {
        3 => (
            Some(text(&a[0])),
            text(&a[1]),
            a[2].as_ref().unwrap().as_bool(),
        ),
        2 if is_bool(cx, 1) => (None, text(&a[0]), a[1].as_ref().unwrap().as_bool()),
        2 => (Some(text(&a[0])), text(&a[1]), true),
        _ => (None, text(&a[0]), true),
    };
    let (target, conname) = match &first {
        Some(f) => get_conn(cx, f)?,
        None => (Target::Persistent(persistent_conn(cx, None)?.0, true), None),
    };
    let res = target.conn().borrow_mut().exec(&sql);
    if !res.ok() {
        res_error(
            cx,
            &target.conn().borrow(),
            conname.as_deref(),
            &res,
            fail,
            "while executing query",
        )?;
        return rows(Vec::new());
    }
    rows(converting(cx, &target, || {
        materialize(cx, target.conn(), &res)
    })?)
}

/// `dblink_send_query`.
fn dblink_send_query(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let n = text(&a[0]);
    let (rc, _) = persistent_conn(cx, Some(&n))?;
    let mut conn = rc.conn.borrow_mut();
    let ok = conn.send_query(&text(&a[1]));
    if !ok {
        let e = errors::report!(
            Notice,
            sqlstate::INTERNAL_ERROR,
            "could not send query: %s",
            conn.error_message().trim_end()
        );
        cx.env()?.session.notices.borrow_mut().push(e);
    }
    Ok(Some(Datum::from_i32(ok as i32)))
}

/// `dblink_get_result`.
fn dblink_get_result(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let n = text(&a[0]);
    let fail = a.get(1).is_none_or(|d| d.as_ref().unwrap().as_bool());
    let (rc, _) = persistent_conn(cx, Some(&n))?;
    let t = Target::Persistent(rc.clone(), false);
    let Some(res) = rc.conn.borrow_mut().get_result() else {
        return rows(Vec::new());
    };
    if !res.ok() {
        res_error(
            cx,
            &rc.conn.borrow(),
            Some(&n),
            &res,
            fail,
            "while executing query",
        )?;
        return rows(Vec::new());
    }
    rows(converting(cx, &t, || materialize(cx, &rc.conn, &res))?)
}

/// `dblink_get_connections`.
fn dblink_get_connections(cx: &FnCx, _: &[Option<Datum>]) -> Result<Option<Datum>> {
    let names: Vec<Option<Datum>> = state(cx)?
        .borrow()
        .named
        .keys()
        .map(|k| Some(text_datum(k)))
        .collect();
    if names.is_empty() {
        return Ok(None);
    }
    let e = typeio::elem_info(cx.io.cat, TEXT)?;
    Ok(Some(
        types::array::Array::from_items(TEXT, names).encode(&e),
    ))
}

/// `dblink_is_busy`.
fn dblink_is_busy(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (rc, _) = persistent_conn(cx, Some(&text(&a[0])))?;
    let mut conn = rc.conn.borrow_mut();
    conn.consume_input();
    Ok(Some(Datum::from_i32(conn.is_busy() as i32)))
}

/// `dblink_cancel_query`.
fn dblink_cancel_query(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (rc, _) = persistent_conn(cx, Some(&text(&a[0])))?;
    let msg = match rc.conn.borrow().cancel() {
        Ok(()) => "OK".to_string(),
        Err(e) => e.trim_end().to_string(),
    };
    Ok(Some(text_datum(&msg)))
}

/// `dblink_error_message`.
fn dblink_error_message(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (rc, _) = persistent_conn(cx, Some(&text(&a[0])))?;
    let conn = rc.conn.borrow();
    let m = conn.error_message().trim_end();
    Ok(Some(text_datum(if m.is_empty() { "OK" } else { m })))
}

/// `dblink_exec`.
fn dblink_exec(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (first, sql, fail) = match a.len() {
        3 => (
            Some(text(&a[0])),
            text(&a[1]),
            a[2].as_ref().unwrap().as_bool(),
        ),
        2 if is_bool(cx, 1) => (None, text(&a[0]), a[1].as_ref().unwrap().as_bool()),
        2 => (Some(text(&a[0])), text(&a[1]), true),
        _ => (None, text(&a[0]), true),
    };
    let (target, conname) = match &first {
        Some(f) => get_conn(cx, f)?,
        None => (Target::Persistent(persistent_conn(cx, None)?.0, true), None),
    };
    let res = target.conn().borrow_mut().exec(&sql);
    match res.status {
        Status::CommandOk => Ok(Some(text_datum(&res.tag))),
        Status::TuplesOk => Err(error!(
            sqlstate::S_R_E_PROHIBITED_SQL_STATEMENT_ATTEMPTED,
            "statement returning results not allowed"
        )),
        _ => {
            res_error(
                cx,
                &target.conn().borrow(),
                conname.as_deref(),
                &res,
                fail,
                "while executing command",
            )?;
            Ok(Some(text_datum("ERROR")))
        }
    }
}

/// `dblink_get_notify([text])`.
fn dblink_get_notify(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let conname = a.first().map(text);
    let (rc, _) = persistent_conn(cx, conname.as_deref())?;
    let mut conn = rc.conn.borrow_mut();
    conn.consume_input();
    let out = conn
        .notifies
        .drain(..)
        .map(|n| {
            vec![
                Some(text_datum(&n.channel)),
                Some(Datum::from_i32(n.pid)),
                Some(text_datum(&n.payload)),
            ]
        })
        .collect();
    rows(out)
}

// --- the local-table helpers -----------------------------------------------------------------

/// `get_rel_from_relname`: the relation named by `name`.
fn rel_from_name(cx: &FnCx, name: &str) -> Result<Oid> {
    Ok(typeio::input(cx.io, typeio::oid::REGCLASS, name, -1)?.as_oid())
}

/// `generate_relation_name`.
fn relation_name(cx: &FnCx, relid: Oid) -> Result<String> {
    typeio::output(cx.io, typeio::oid::REGCLASS, &Datum::from_oid(relid))
}

fn quote_ident(s: &str) -> String {
    guc::quote_identifier(s, false)
}

fn quote_literal(s: &str) -> String {
    String::from_utf8_lossy(&types::quote_literal(s.as_bytes())).into_owned()
}

/// `dblink_get_pkey`.
fn dblink_get_pkey(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let relid = rel_from_name(cx, &text(&a[0]))?;
    let cat = cx.io.cat;
    let attrs = cat.attributes(relid);
    let Some(ix) = cat.indexes_of(relid).into_iter().find(|i| i.indisprimary) else {
        return rows(Vec::new());
    };
    let out = ix
        .indkey
        .iter()
        .take(ix.indnkeyatts as usize)
        .enumerate()
        .map(|(i, k)| {
            let name = attrs
                .iter()
                .find(|at| at.attnum == *k)
                .map_or(String::new(), |at| at.attname.clone());
            vec![Some(Datum::from_i32(i as i32 + 1)), Some(text_datum(&name))]
        })
        .collect();
    rows(out)
}

/// Columns by physical position: (name, type), `None` if dropped.
type Columns = Vec<Option<(String, Oid)>>;

/// The table's columns.
fn columns(cx: &FnCx, relid: Oid) -> Columns {
    let mut atts: Vec<_> = cx
        .io
        .cat
        .attributes(relid)
        .iter()
        .filter(|a| a.attnum > 0)
        .collect();
    atts.sort_by_key(|a| a.attnum);
    atts.into_iter()
        .map(|a| (!a.attisdropped).then(|| (a.attname.clone(), a.atttypid)))
        .collect()
}

/// `validate_pkattnums`: 0-based physical columns.
fn pkattnums(cx: &FnCx, cols: &[Option<(String, Oid)>], vec: &Datum, n: i32) -> Result<Vec<usize>> {
    let s = typeio::output(cx.io, typeio::oid::INT2VECTOR, vec)?;
    let given: Vec<i32> = s
        .split_whitespace()
        .filter_map(|x| x.parse().ok())
        .collect();
    let n = n.min(given.len() as i32);
    if n <= 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "number of key attributes must be > 0"
        ));
    }
    let bad = |k: i32| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid attribute number %d", k
        )
    };
    given[..n as usize]
        .iter()
        .map(|&k| {
            if k <= 0 || k as usize > cols.len() {
                return Err(bad(k));
            }
            cols.iter()
                .enumerate()
                .filter(|(_, c)| c.is_some())
                .nth(k as usize - 1)
                .map(|(j, _)| j)
                .ok_or_else(|| bad(k))
        })
        .collect()
}

/// `get_text_array_contents`.
fn text_array(cx: &FnCx, d: &Datum) -> Result<Vec<Option<String>>> {
    let e = typeio::elem_info(cx.io.cat, TEXT)?;
    let a = types::array::Array::decode(d.as_bytes(), &e)?;
    Ok(a.items
        .iter()
        .map(|i| {
            i.as_ref()
                .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
        })
        .collect())
}

fn key_count_error(source: bool) -> PgError {
    if source {
        error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "source key array length must match number of key attributes"
        )
    } else {
        error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "target key array length must match number of key attributes"
        )
    }
}

/// `col = 'v'` / `col IS NULL` joined by AND.
fn key_quals(cols: &[Option<(String, Oid)>], pk: &[usize], vals: &[Option<String>]) -> String {
    pk.iter()
        .zip(vals)
        .map(|(&k, v)| {
            let name = quote_ident(&cols[k].as_ref().unwrap().0);
            match v {
                Some(v) => format!("{name} = {}", quote_literal(v)),
                None => format!("{name} IS NULL"),
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// `get_tuple_of_interest`: the row's columns as text, by physical
/// position.
fn tuple_of_interest(
    cx: &FnCx,
    relid: Oid,
    cols: &[Option<(String, Oid)>],
    pk: &[usize],
    src: &[Option<String>],
) -> Result<Option<Vec<Option<String>>>> {
    let list: Vec<String> = cols
        .iter()
        .map(|c| c.as_ref().map_or("NULL".into(), |(n, _)| quote_ident(n)))
        .collect();
    let sql = format!(
        "SELECT {} FROM {} WHERE {}",
        list.join(", "),
        relation_name(cx, relid)?,
        key_quals(cols, pk, src)
    );
    let spi = crate::spi::Spi::from_io(cx.io).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })?;
    let r = spi.execute_oneshot(
        &sql,
        parser::RawParseMode::Default,
        None,
        &[],
        0,
        &mut |_, _| Ok(()),
    )?;
    if r.rows.len() > 1 {
        return Err(error!(
            sqlstate::CARDINALITY_VIOLATION,
            "source criteria matched more than one record"
        ));
    }
    let Some(row) = r.rows.into_iter().next() else {
        return Ok(None);
    };
    let cat = spi.catalog()?;
    row.iter()
        .zip(&r.columns)
        .map(|(v, c)| v.as_ref().map(|d| spi.output(&cat, c.typ, d)).transpose())
        .collect::<Result<Vec<_>>>()
        .map(Some)
}

fn source_row(
    cx: &FnCx,
    relid: Oid,
    cols: &[Option<(String, Oid)>],
    pk: &[usize],
    src: &[Option<String>],
) -> Result<Vec<Option<String>>> {
    tuple_of_interest(cx, relid, cols, pk, src)?
        .ok_or_else(|| error!(sqlstate::CARDINALITY_VIOLATION, "source row not found"))
}

/// The value of physical column `i`: the target key value for key
/// columns, else the row's.
fn value_of(i: usize, pk: &[usize], tgt: &[Option<String>], row: &[Option<String>]) -> String {
    let v = match pk.iter().position(|&k| k == i) {
        Some(k) => tgt[k].clone(),
        None => row[i].clone(),
    };
    v.map_or("NULL".into(), |v| quote_literal(&v))
}

/// The common arguments of the build_sql functions.
fn build_args(cx: &FnCx, a: &[Option<Datum>]) -> Result<(Oid, Columns, Vec<usize>)> {
    let relid = rel_from_name(cx, &text(&a[0]))?;
    let cols = columns(cx, relid);
    let pk = pkattnums(
        cx,
        &cols,
        a[1].as_ref().unwrap(),
        a[2].as_ref().unwrap().as_i32(),
    )?;
    Ok((relid, cols, pk))
}

/// `dblink_build_sql_insert`.
fn build_sql_insert(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (relid, cols, pk) = build_args(cx, a)?;
    let src = text_array(cx, a[3].as_ref().unwrap())?;
    if src.len() != pk.len() {
        return Err(key_count_error(true));
    }
    let tgt = text_array(cx, a[4].as_ref().unwrap())?;
    if tgt.len() != pk.len() {
        return Err(key_count_error(false));
    }
    let row = source_row(cx, relid, &cols, &pk, &src)?;
    let names: Vec<String> = cols.iter().flatten().map(|(n, _)| quote_ident(n)).collect();
    let vals: Vec<String> = (0..cols.len())
        .filter(|&i| cols[i].is_some())
        .map(|i| value_of(i, &pk, &tgt, &row))
        .collect();
    let sql = format!(
        "INSERT INTO {}({}) VALUES({})",
        relation_name(cx, relid)?,
        names.join(","),
        vals.join(",")
    );
    Ok(Some(text_datum(&sql)))
}

/// `dblink_build_sql_delete`.
fn build_sql_delete(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (relid, cols, pk) = build_args(cx, a)?;
    let tgt = text_array(cx, a[3].as_ref().unwrap())?;
    if tgt.len() != pk.len() {
        return Err(key_count_error(false));
    }
    let sql = format!(
        "DELETE FROM {} WHERE {}",
        relation_name(cx, relid)?,
        key_quals(&cols, &pk, &tgt)
    );
    Ok(Some(text_datum(&sql)))
}

/// `dblink_build_sql_update`.
fn build_sql_update(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (relid, cols, pk) = build_args(cx, a)?;
    let src = text_array(cx, a[3].as_ref().unwrap())?;
    if src.len() != pk.len() {
        return Err(key_count_error(true));
    }
    let tgt = text_array(cx, a[4].as_ref().unwrap())?;
    if tgt.len() != pk.len() {
        return Err(key_count_error(false));
    }
    let row = source_row(cx, relid, &cols, &pk, &src)?;
    let sets: Vec<String> = (0..cols.len())
        .filter_map(|i| {
            let (n, _) = cols[i].as_ref()?;
            Some(format!(
                "{} = {}",
                quote_ident(n),
                value_of(i, &pk, &tgt, &row)
            ))
        })
        .collect();
    let sql = format!(
        "UPDATE {} SET {} WHERE {}",
        relation_name(cx, relid)?,
        sets.join(", "),
        key_quals(&cols, &pk, &tgt)
    );
    Ok(Some(text_datum(&sql)))
}

/// The function for C symbol `prosrc` of the dblink library; `secdef`:
/// declared SECURITY DEFINER.
pub(crate) fn native(prosrc: &str, secdef: bool) -> Option<Native> {
    Some(match prosrc {
        "dblink_connect" if secdef => Native::Scalar(dblink_connect_u),
        "dblink_connect" => Native::Scalar(dblink_connect),
        "dblink_disconnect" => Native::Scalar(dblink_disconnect),
        "dblink_open" => Native::Scalar(dblink_open),
        "dblink_close" => Native::Scalar(dblink_close),
        "dblink_fetch" => Native::Set(dblink_fetch),
        "dblink_record" => Native::Set(dblink_record),
        "dblink_exec" => Native::Scalar(dblink_exec),
        "dblink_get_pkey" => Native::Set(dblink_get_pkey),
        "dblink_build_sql_insert" => Native::Scalar(build_sql_insert),
        "dblink_build_sql_delete" => Native::Scalar(build_sql_delete),
        "dblink_build_sql_update" => Native::Scalar(build_sql_update),
        "dblink_send_query" => Native::Scalar(dblink_send_query),
        "dblink_get_result" => Native::Set(dblink_get_result),
        "dblink_get_connections" => Native::Scalar(dblink_get_connections),
        "dblink_is_busy" => Native::Scalar(dblink_is_busy),
        "dblink_cancel_query" => Native::Scalar(dblink_cancel_query),
        "dblink_error_message" => Native::Scalar(dblink_error_message),
        "dblink_get_notify" => Native::Set(dblink_get_notify),
        // ponytail: current_query() is not tracked; NULL like a caller with no query text
        "dblink_current_query" => Native::Scalar(|_, _| Ok(None)),
        _ => return None,
    })
}
