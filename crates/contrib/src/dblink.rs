//! contrib/dblink: queries on other servers through [`pgclient`], on the
//! extension API.
//!
//! The persistent connections (the unnamed one and the named ones) are the
//! session's state of the library ([`Cx::session_state`]). Rows come back as
//! text and are converted with the input functions of the FROM clause's
//! column definitions ([`Cx::result_columns`]), under the remote DateStyle
//! and IntervalStyle (`applyRemoteGucs`).
// matches contrib/dblink/dblink.c

use ext::typoid::{BOOL, OID, TEXT};
use ext::{
    Cx, Datum, Error, Function, Level, Library, Oid, Registry, Result, Rows, SqlState, args, error,
    report, sqlstate,
};
use pgclient::{Conn, PgResult, Status};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

const REGCLASS: Oid = 2205;
const INT2VECTOR: Oid = 22;

pub const LIBRARY: Library = Library {
    name: "dblink",
    register,
};

fn register(r: &mut Registry) {
    r.with_cx(&[
        ("dblink_connect", dblink_connect),
        ("dblink_disconnect", dblink_disconnect),
        ("dblink_open", dblink_open),
        ("dblink_close", dblink_close),
        ("dblink_exec", dblink_exec),
        ("dblink_build_sql_insert", build_sql_insert),
        ("dblink_build_sql_delete", build_sql_delete),
        ("dblink_build_sql_update", build_sql_update),
        ("dblink_send_query", dblink_send_query),
        ("dblink_get_connections", dblink_get_connections),
        ("dblink_is_busy", dblink_is_busy),
        ("dblink_cancel_query", dblink_cancel_query),
        ("dblink_error_message", dblink_error_message),
        // ponytail: current_query() is not tracked; NULL like a caller with no query text
        ("dblink_current_query", |_, _| Ok(None)),
        ("dblink_fdw_validator", fdw_validator),
    ]);
    for (s, f) in [
        ("dblink_fetch", dblink_fetch as ext::CxSetFn),
        ("dblink_record", dblink_record),
        ("dblink_get_pkey", dblink_get_pkey),
        ("dblink_get_result", dblink_get_result),
        ("dblink_get_notify", dblink_get_notify),
    ] {
        r.add(s, Function::WithCxSet(f));
    }
}

/// A persistent connection (`remoteConn`).
struct RConn {
    conn: RefCell<Conn>,
    open_cursors: Cell<i32>,
    new_xact: Cell<bool>,
    /// A dblink call is converting rows read from it (`materializingResult`).
    in_use: Cell<bool>,
}

/// The session's connections (`pconn`, `remoteConnHash`).
#[derive(Default)]
struct State {
    unnamed: Option<Rc<RConn>>,
    named: BTreeMap<String, Rc<RConn>>,
    /// The unnamed connection is in use even while not connected (the
    /// mark is `pconn`'s, which outlives its PGconn).
    unnamed_in_use: Rc<Cell<bool>>,
}

fn state(cx: &dyn Cx) -> Result<Rc<RefCell<State>>> {
    let st = cx.session_state("dblink", &mut || Rc::new(RefCell::new(State::default())))?;
    st.downcast::<RefCell<State>>().map_err(|_| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "dblink session state has the wrong type"
        )
    })
}

fn text(d: &Option<Datum>) -> String {
    d.as_ref()
        .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
        .unwrap_or_default()
}

fn text_datum(s: &str) -> Datum {
    Datum::from_bytes(s.as_bytes())
}

fn flag(d: &Option<Datum>) -> bool {
    d.as_ref().is_some_and(|d| d.as_bool())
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

fn by_name(cx: &dyn Cx, name: &str) -> Result<Option<Rc<RConn>>> {
    Ok(state(cx)?.borrow().named.get(&key(name)).cloned())
}

/// `dblink_conn_not_avail`.
fn not_avail(conname: Option<&str>) -> Error {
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
fn unnamed(cx: &dyn Cx) -> Result<(Option<Rc<RConn>>, bool)> {
    let st = state(cx)?;
    let st = st.borrow();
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
fn get_conn(cx: &dyn Cx, conname_or_str: &str) -> Result<(Target, Option<String>)> {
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
fn converting<T>(cx: &dyn Cx, t: &Target, f: impl FnOnce() -> Result<T>) -> Result<T> {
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
fn connect(cx: &dyn Cx, connstr: &str) -> Result<Conn> {
    Conn::connect(connstr, &|k: &str| cx.env_var(k)).map_err(|msg| {
        error!(
            sqlstate::SQLCLIENT_UNABLE_TO_ESTABLISH_SQLCONNECTION,
            "could not establish connection"
        )
        .detail("%s", args![msg.trim_end()])
    })
}

/// `libpqsrv_check_proxy_conninfo`, in libpq's option order.
fn check_proxy_conninfo(connstr: &str) -> Result<()> {
    let opts = pgclient::conninfo::parse(connstr).map_err(|e| {
        error!(
            sqlstate::SQLCLIENT_UNABLE_TO_ESTABLISH_SQLCONNECTION,
            "could not establish connection"
        )
        .detail("%s", args![e.trim_end()])
    })?;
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

/// `dblink_connstr_check`.
fn connstr_check(cx: &dyn Cx, connstr: &str) -> Result<()> {
    if cx.superuser() || connstr_has_pw(connstr) {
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
fn security_check(cx: &dyn Cx, conn: &Conn, connstr: &str) -> Result<()> {
    if cx.superuser() || (conn.used_password() && connstr_has_pw(connstr)) {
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
fn connect_string(cx: &dyn Cx, servername: &str) -> Result<Option<String>> {
    let Some(srv) = cx.foreign_server_by_name(&key(servername))? else {
        return Ok(None);
    };
    let user = cx.current_user();
    let Some(um) = cx.user_mapping_for(user, srv.oid)? else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "user mapping not found for user \"%s\", server \"%s\"",
            match user {
                0 => "public".to_string(),
                u => cx.role_name(u).unwrap_or_default(),
            },
            srv.name.as_str()
        ));
    };
    let usage = cx.query(
        "SELECT has_server_privilege($1, 'USAGE')",
        &[(OID, Some(Datum::from_oid(srv.oid)))],
        true,
        0,
    )?;
    if usage.text(cx, 0, 0)?.as_deref() != Some("t") {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for foreign server %s",
            srv.name.as_str()
        ));
    }
    // (the foreign-data wrapper's options are never valid here)
    let mut buf = String::new();
    for (opts, mapping) in [(&srv.options, false), (&um.options, true)] {
        for (k, v) in opts {
            if is_valid_option(k, mapping) {
                buf.push_str(&format!("{k}='{}' ", escape_param_str(v)));
            }
        }
    }
    Ok(Some(buf))
}

/// `escape_param_str`.
fn escape_param_str(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        if c == '\\' || c == '\'' {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

/// `is_valid_dblink_option` of a server's (`mapping` false) or user
/// mapping's option.
fn is_valid_option(kw: &str, mapping: bool) -> bool {
    let Some(o) = pgclient::conninfo::option(kw) else {
        return false;
    };
    if o.dispchar.contains('D') || kw == "client_encoding" || kw.starts_with("oauth_") {
        return false;
    }
    if kw == "user" || o.dispchar.contains('*') {
        mapping
    } else {
        !mapping
    }
}

/// `dblink_fdw_validator(text[], oid)`: `context` is the class of the
/// object the options are for (`pg_user_mapping` or `pg_foreign_server`;
/// a foreign data wrapper's accept none).
fn fdw_validator(_cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    const FOREIGN_SERVER: Oid = 1417;
    const USER_MAPPING: Oid = 1418;
    let items = match a.first().cloned().flatten() {
        Some(d) => ext::array::Array::decode(d.as_bytes(), &ext::array::TEXT)?.items,
        None => Vec::new(),
    };
    let context = a.get(1).cloned().flatten().map_or(0, |d| d.as_oid());
    let items: Vec<String> = (items.iter().flatten())
        .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
        .collect();
    let valid = |k: &str| match context {
        FOREIGN_SERVER => is_valid_option(k, false),
        USER_MAPPING => is_valid_option(k, true),
        _ => false,
    };
    for (k, v) in ext::fdw::parse_options(items.iter().map(String::as_str)) {
        let scram =
            k == "use_scram_passthrough" && (context == FOREIGN_SERVER || context == USER_MAPPING);
        if !scram && !valid(&k) {
            let names: Vec<&str> = pgclient::conninfo::OPTIONS
                .iter()
                .map(|o| o.keyword)
                .filter(|k| valid(k))
                .collect();
            let mut e = ext::fdw::invalid_option(&k, &names);
            e.code = sqlstate::FDW_OPTION_NAME_NOT_FOUND;
            return Err(e);
        }
        if scram {
            def_get_boolean(&k, &v)?;
        }
    }
    Ok(None)
}

/// `defGetBoolean` of a string option.
fn def_get_boolean(name: &str, v: &str) -> Result<bool> {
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
    cx: &dyn Cx,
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
        error!(code, "%s", primary.as_str())
    };
    if !fail {
        e.level = Level::Notice;
    }
    if let Some(d) = res.field(b'D') {
        e = e.detail("%s", args![d]);
    }
    if let Some(h) = res.field(b'H') {
        e = e.hint("%s", args![h]);
    }
    let ours = match conname {
        Some(c) => format!("{what} on dblink connection named \"{c}\""),
        None => format!("{what} on unnamed dblink connection"),
    };
    let ctx = match res.field(b'W') {
        Some(w) => format!("{w}\n{ours}"),
        None => ours,
    };
    e = e.context("%s", args![ctx]);
    if fail {
        return Err(e);
    }
    cx.notice(e);
    Ok(())
}

/// `dblink_res_internalerror`.
fn internal_error(conn: &Conn, what: &str) -> Error {
    error!(
        sqlstate::INTERNAL_ERROR,
        "%s: %s",
        what,
        conn.error_message().trim_end()
    )
}

/// Run `f` with the remote session's DateStyle and IntervalStyle set
/// (`applyRemoteGucs`), restoring them afterwards.
fn with_remote_gucs<T>(cx: &dyn Cx, conn: &Conn, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let mut saved = Vec::new();
    for name in ["DateStyle", "IntervalStyle"] {
        let (Some(remote), Some(local)) = (conn.parameter_status(name), cx.guc(name)?) else {
            continue;
        };
        if remote != local {
            cx.set_guc(name, remote)?;
            saved.push((name, local));
        }
    }
    let r = f();
    for (name, local) in saved.into_iter().rev() {
        let _ = cx.set_guc(name, &local);
    }
    r
}

type Row = Vec<Option<Datum>>;

/// The rows of `res` as values of the FROM clause's columns
/// (`materializeResult`).
fn materialize(cx: &dyn Cx, conn: &RefCell<Conn>, res: &PgResult) -> Result<Vec<Row>> {
    if res.status == Status::CommandOk {
        // one text column with the command status
        return Ok(vec![vec![Some(text_datum(&res.tag))]]);
    }
    let cols = cx.result_columns()?;
    if res.fields.len() != cols.len() {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "remote query result rowtype does not match the specified FROM clause rowtype"
        ));
    }
    if res.rows.is_empty() {
        return Ok(Vec::new());
    }
    with_remote_gucs(cx, &conn.borrow(), || {
        let mut out = Vec::with_capacity(res.rows.len());
        for r in 0..res.rows.len() {
            let mut vals = Vec::with_capacity(cols.len());
            for (i, c) in cols.iter().enumerate() {
                vals.push(match res.value(r, i) {
                    Some(s) => Some(cx.type_input(c.typid, s, c.typmod)?),
                    None => {
                        cx.type_input_null(c.typid)?;
                        None
                    }
                });
            }
            out.push(vals);
        }
        Ok(out)
    })
}

fn rows(v: Vec<Row>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

fn is_bool(cx: &dyn Cx, i: usize) -> bool {
    cx.arg_type(i) == BOOL
}

// --- the SQL functions -----------------------------------------------------------------------

/// `dblink_connect(text[, text])` (and `dblink_connect_u`, SECURITY DEFINER
/// as its superuser owner).
fn dblink_connect(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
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
    let st = state(cx)?;
    let mut st = st.borrow_mut();
    match connname {
        Some(n) => {
            st.named.insert(key(&n), rc);
        }
        None => st.unnamed = Some(rc),
    }
    Ok(Some(text_datum("OK")))
}

/// `dblink_disconnect([text])`.
fn dblink_disconnect(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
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
fn persistent_conn(cx: &dyn Cx, conname: Option<&str>) -> Result<(Rc<RConn>, bool)> {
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
fn dblink_open(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (conname, curname, sql, fail) = match a.len() {
        2 => (None, text(&a[0]), text(&a[1]), true),
        3 if is_bool(cx, 2) => (None, text(&a[0]), text(&a[1]), flag(&a[2])),
        3 => (Some(text(&a[0])), text(&a[1]), text(&a[2]), true),
        _ => (Some(text(&a[0])), text(&a[1]), text(&a[2]), flag(&a[3])),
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
fn dblink_close(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (conname, curname, fail) = match a.len() {
        1 => (None, text(&a[0]), true),
        2 if is_bool(cx, 1) => (None, text(&a[0]), flag(&a[1])),
        2 => (Some(text(&a[0])), text(&a[1]), true),
        _ => (Some(text(&a[0])), text(&a[1]), flag(&a[2])),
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
fn dblink_fetch(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let int = |d: &Option<Datum>| d.as_ref().unwrap().as_i32();
    let (conname, curname, howmany, fail) = match a.len() {
        4 => (Some(text(&a[0])), text(&a[1]), int(&a[2]), flag(&a[3])),
        3 if is_bool(cx, 2) => (None, text(&a[0]), int(&a[1]), flag(&a[2])),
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
fn dblink_record(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let (first, sql, fail) = match a.len() {
        3 => (Some(text(&a[0])), text(&a[1]), flag(&a[2])),
        2 if is_bool(cx, 1) => (None, text(&a[0]), flag(&a[1])),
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
fn dblink_send_query(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let n = text(&a[0]);
    let (rc, _) = persistent_conn(cx, Some(&n))?;
    let mut conn = rc.conn.borrow_mut();
    let ok = conn.send_query(&text(&a[1]));
    if !ok {
        cx.notice(report!(
            Notice,
            sqlstate::INTERNAL_ERROR,
            "could not send query: %s",
            conn.error_message().trim_end()
        ));
    }
    Ok(Some(Datum::from_i32(ok as i32)))
}

/// `dblink_get_result`.
fn dblink_get_result(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let n = text(&a[0]);
    let fail = a.get(1).is_none_or(flag);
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
fn dblink_get_connections(cx: &dyn Cx, _: &[Option<Datum>]) -> Result<Option<Datum>> {
    let names: Vec<Option<Datum>> = state(cx)?
        .borrow()
        .named
        .keys()
        .map(|k| Some(text_datum(k)))
        .collect();
    if names.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        ext::array::Array::from_items(TEXT, names).encode(&ext::array::TEXT),
    ))
}

/// `dblink_is_busy`.
fn dblink_is_busy(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (rc, _) = persistent_conn(cx, Some(&text(&a[0])))?;
    let mut conn = rc.conn.borrow_mut();
    conn.consume_input();
    Ok(Some(Datum::from_i32(conn.is_busy() as i32)))
}

/// `dblink_cancel_query`.
fn dblink_cancel_query(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (rc, _) = persistent_conn(cx, Some(&text(&a[0])))?;
    let msg = match rc.conn.borrow().cancel() {
        Ok(()) => "OK".to_string(),
        Err(e) => e.trim_end().to_string(),
    };
    Ok(Some(text_datum(&msg)))
}

/// `dblink_error_message`.
fn dblink_error_message(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (rc, _) = persistent_conn(cx, Some(&text(&a[0])))?;
    let conn = rc.conn.borrow();
    let m = conn.error_message().trim_end();
    Ok(Some(text_datum(if m.is_empty() { "OK" } else { m })))
}

/// `dblink_exec`.
fn dblink_exec(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (first, sql, fail) = match a.len() {
        3 => (Some(text(&a[0])), text(&a[1]), flag(&a[2])),
        2 if is_bool(cx, 1) => (None, text(&a[0]), flag(&a[1])),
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
fn dblink_get_notify(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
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
fn rel_from_name(cx: &dyn Cx, name: &str) -> Result<Oid> {
    Ok(cx.type_input(REGCLASS, name, -1)?.as_oid())
}

/// `generate_relation_name`.
fn relation_name(cx: &dyn Cx, relid: Oid) -> Result<String> {
    cx.type_output(REGCLASS, &Datum::from_oid(relid))
}

fn quote_ident(s: &str) -> String {
    ext::hooks::quote_identifier(s)
}

fn quote_literal(s: &str) -> String {
    String::from_utf8_lossy(&ext::util::quote_literal(s.as_bytes())).into_owned()
}

/// `dblink_get_pkey`.
fn dblink_get_pkey(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let relid = rel_from_name(cx, &text(&a[0]))?;
    let r = cx.query(
        "SELECT k.ord::int4, a.attname::text \
         FROM pg_index x CROSS JOIN LATERAL unnest(x.indkey::int2[]) WITH ORDINALITY k(attnum, ord) \
         JOIN pg_attribute a ON a.attrelid = x.indrelid AND a.attnum = k.attnum \
         WHERE x.indrelid = $1 AND x.indisprimary AND k.ord <= x.indnkeyatts \
         ORDER BY k.ord",
        &[(OID, Some(Datum::from_oid(relid)))],
        true,
        0,
    )?;
    rows(r.rows)
}

/// The table's columns by physical position, `None` if dropped.
type Columns = Vec<Option<String>>;

fn columns(cx: &dyn Cx, relid: Oid) -> Result<Columns> {
    let r = cx.query(
        "SELECT attname::text, attisdropped FROM pg_attribute \
         WHERE attrelid = $1 AND attnum > 0 ORDER BY attnum",
        &[(OID, Some(Datum::from_oid(relid)))],
        true,
        0,
    )?;
    (0..r.rows.len())
        .map(|i| {
            let dropped = r.text(cx, i, 1)?.as_deref() == Some("t");
            Ok(if dropped { None } else { r.text(cx, i, 0)? })
        })
        .collect()
}

/// `validate_pkattnums`: 0-based physical columns.
fn pkattnums(cx: &dyn Cx, cols: &Columns, vec: &Datum, n: i32) -> Result<Vec<usize>> {
    let s = cx.type_output(INT2VECTOR, vec)?;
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
fn text_array(d: &Datum) -> Result<Vec<Option<String>>> {
    let a = ext::array::Array::decode(d.as_bytes(), &ext::array::TEXT)?;
    Ok(a.items
        .iter()
        .map(|i| {
            i.as_ref()
                .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
        })
        .collect())
}

fn key_count_error(source: bool) -> Error {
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
fn key_quals(cols: &Columns, pk: &[usize], vals: &[Option<String>]) -> String {
    pk.iter()
        .zip(vals)
        .map(|(&k, v)| {
            let name = quote_ident(cols[k].as_ref().unwrap());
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
fn source_row(
    cx: &dyn Cx,
    relid: Oid,
    cols: &Columns,
    pk: &[usize],
    src: &[Option<String>],
) -> Result<Vec<Option<String>>> {
    let list: Vec<String> = cols
        .iter()
        .map(|c| c.as_ref().map_or("NULL".into(), |n| quote_ident(n)))
        .collect();
    let sql = format!(
        "SELECT {} FROM {} WHERE {}",
        list.join(", "),
        relation_name(cx, relid)?,
        key_quals(cols, pk, src)
    );
    let r = cx.query(&sql, &[], true, 0)?;
    if r.rows.len() > 1 {
        return Err(error!(
            sqlstate::CARDINALITY_VIOLATION,
            "source criteria matched more than one record"
        ));
    }
    if r.rows.is_empty() {
        return Err(error!(
            sqlstate::CARDINALITY_VIOLATION,
            "source row not found"
        ));
    }
    (0..r.columns.len()).map(|c| r.text(cx, 0, c)).collect()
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
fn build_args(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<(Oid, Columns, Vec<usize>)> {
    let relid = rel_from_name(cx, &text(&a[0]))?;
    let cols = columns(cx, relid)?;
    let pk = pkattnums(
        cx,
        &cols,
        a[1].as_ref().unwrap(),
        a[2].as_ref().unwrap().as_i32(),
    )?;
    Ok((relid, cols, pk))
}

type Vals = Vec<Option<String>>;

/// The source and target key arrays, checked against the key length.
fn key_arrays(a: &[Option<Datum>], pk: &[usize]) -> Result<(Vals, Vals)> {
    let src = text_array(a[3].as_ref().unwrap())?;
    if src.len() != pk.len() {
        return Err(key_count_error(true));
    }
    let tgt = text_array(a[4].as_ref().unwrap())?;
    if tgt.len() != pk.len() {
        return Err(key_count_error(false));
    }
    Ok((src, tgt))
}

/// `dblink_build_sql_insert`.
fn build_sql_insert(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (relid, cols, pk) = build_args(cx, a)?;
    let (src, tgt) = key_arrays(a, &pk)?;
    let row = source_row(cx, relid, &cols, &pk, &src)?;
    let names: Vec<String> = cols.iter().flatten().map(|n| quote_ident(n)).collect();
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
fn build_sql_delete(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (relid, cols, pk) = build_args(cx, a)?;
    let tgt = text_array(a[3].as_ref().unwrap())?;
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
fn build_sql_update(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (relid, cols, pk) = build_args(cx, a)?;
    let (src, tgt) = key_arrays(a, &pk)?;
    let row = source_row(cx, relid, &cols, &pk, &src)?;
    let sets: Vec<String> = (0..cols.len())
        .filter_map(|i| {
            let n = cols[i].as_ref()?;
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
