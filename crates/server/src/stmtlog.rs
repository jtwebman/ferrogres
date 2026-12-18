//! Statement logging of postgres.c: `log_statement` (check_log_statement,
//! utility.c GetCommandLogLevel), `log_duration`, `log_min_duration_statement`,
//! `log_min_duration_sample`, `log_statement_sample_rate`,
//! `log_transaction_sample_rate` (check_log_duration), and the `Parameters:`
//! detail of `log_parameter_max_length`.

use crate::session::Session;
use errors::{PgError, args, report, sqlstate};
use parser::ast::Stmt;

/// `LOGSTMT_DDL`, `LOGSTMT_MOD`, `LOGSTMT_ALL`.
const DDL: u8 = 1;
const MOD: u8 = 2;
const ALL: u8 = 3;

/// utility.c `GetCommandLogLevel`.
fn level(s: &Stmt) -> u8 {
    match s {
        Stmt::Select(_)
        | Stmt::Transaction(_)
        | Stmt::VariableSet(_)
        | Stmt::VariableShow(_)
        | Stmt::DeclareCursor(_)
        | Stmt::ClosePortal(_)
        | Stmt::Fetch(_)
        | Stmt::Notify(_)
        | Stmt::Listen(_)
        | Stmt::Unlisten(_)
        | Stmt::Load(_)
        | Stmt::Vacuum(_)
        | Stmt::Repack(_)
        | Stmt::CheckPoint(_)
        | Stmt::Discard(_)
        | Stmt::Lock(_)
        | Stmt::ConstraintsSet(_)
        | Stmt::Reindex(_)
        | Stmt::Deallocate(_)
        | Stmt::Do(_)
        | Stmt::Call(_)
        | Stmt::Wait(_)
        // ponytail: EXECUTE of a prepared statement counts as ALL, not as its statement
        | Stmt::Execute(_) => ALL,
        Stmt::Insert(_)
        | Stmt::Update(_)
        | Stmt::Delete(_)
        | Stmt::Merge(_)
        | Stmt::Truncate(_) => MOD,
        Stmt::Copy(c) => {
            if c.is_from {
                MOD
            } else {
                ALL
            }
        }
        Stmt::Prepare(p) => level(&p.query),
        Stmt::Explain(e) => {
            if e.options.iter().any(|o| o.defname == "analyze") {
                level(&e.query)
            } else {
                ALL
            }
        }
        _ => DDL,
    }
}

/// `check_log_statement`.
fn check(sess: &mut Session, sql: &str) -> bool {
    let setting = match sess.hot().log_statement {
        "none" => return false,
        "ddl" => DDL,
        "mod" => MOD,
        _ => ALL,
    };
    let opts = sess.lexer_options();
    let Ok(stmts) = parser::raw_parser(sql, opts, &mut Vec::new()) else {
        return false;
    };
    setting == ALL || stmts.iter().any(|s| level(&s.stmt) <= setting)
}

/// `errdetail_execute`: the statement an EXECUTE runs.
fn detail_execute(sess: &mut Session, sql: &str) -> Option<String> {
    let opts = sess.lexer_options();
    let stmts = parser::raw_parser(sql, opts, &mut Vec::new()).ok()?;
    stmts.iter().find_map(|s| match &s.stmt {
        Stmt::Execute(e) => sess
            .prepared(e.name.as_bytes())
            .ok()
            .map(|p| format!("prepare: {}", p.sql)),
        _ => None,
    })
}

fn emit(sess: &Session, e: PgError, detail: Option<String>) {
    let e = match detail {
        Some(d) => e.detail("%s", args![d]),
        None => e,
    };
    sess.log.log_hide(&e);
}

/// What a command was, for its log lines.
pub enum Kind<'a> {
    Statement(&'a str),
    Parse(&'a str, &'a str),
    Bind(&'a str, &'a str, &'a str),
    Execute(&'a str, &'a str, &'a str),
}

/// `exec_simple_query`'s "statement: %s": logged if `log_statement` asks
/// for it. Returns whether it was (`was_logged`).
pub fn statement(sess: &mut Session, sql: &str) -> bool {
    if !check(sess, sql) {
        return false;
    }
    let d = detail_execute(sess, sql);
    emit(
        sess,
        report!(Log, sqlstate::SUCCESSFUL_COMPLETION, "statement: %s", sql),
        d,
    );
    true
}

/// `$1 = 'text', $2 = NULL` (`BuildParamLogString`), each value cut to
/// `max` bytes (-1: whole).
pub fn param_string(values: &[Option<Vec<u8>>], formats: &[i16], max: i32) -> String {
    let mut s = String::new();
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            s += ", ";
        }
        s += &format!("${} = ", i + 1);
        let binary = match formats.len() {
            0 => false,
            1 => formats[0] != 0,
            _ => formats.get(i).copied().unwrap_or(0) != 0,
        };
        match v {
            None => s += "NULL",
            Some(b) => {
                // ponytail: binary values are shown as hex, not through the type's output
                let t = if binary {
                    format!(
                        "\\x{}",
                        b.iter().map(|x| format!("{x:02x}")).collect::<String>()
                    )
                } else {
                    String::from_utf8_lossy(b).into_owned()
                };
                s += &quoted(&t, max);
            }
        }
    }
    s
}

/// `appendStringInfoStringQuoted`: `'s'` with quotes doubled, cut to `max`
/// bytes (-1: whole) and an ellipsis when cut.
// matches src/backend/utils/mb/stringinfo_mb.c appendStringInfoStringQuoted
pub fn quoted(s: &str, max: i32) -> String {
    if max >= 0 && s.len() > max as usize {
        let mut n = max as usize;
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        format!("'{}...'", s[..n].replace('\'', "''"))
    } else {
        format!("'{}'", s.replace('\'', "''"))
    }
}

/// `exec_execute_message`'s "execute %s: %s", with the Parameters detail.
pub fn execute(sess: &mut Session, name: &str, portal: &str, sql: &str) -> bool {
    if !check(sess, sql) {
        return false;
    }
    let d = params_detail(sess, portal);
    emit(
        sess,
        report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "%s %s%s%s: %s",
            "execute",
            if name.is_empty() { "<unnamed>" } else { name },
            if portal.is_empty() { "" } else { "/" },
            portal,
            sql
        ),
        d,
    );
    true
}

fn params_detail(sess: &Session, portal: &str) -> Option<String> {
    if sess.guc.int("log_parameter_max_length") == 0 {
        return None;
    }
    let p = sess.log.portal_params(portal)?;
    (!p.is_empty()).then(|| format!("Parameters: {p}"))
}

/// `check_log_duration` and the "duration: ..." lines, timed from the
/// statement start (`GetCurrentStatementStartTimestamp`): no clock read
/// unless a duration may be logged.
pub fn duration(sess: &mut Session, was_logged: bool, kind: Kind) {
    let hot = sess.hot();
    let (log_duration, min, min_sample) = (
        hot.log_duration,
        hot.log_min_duration_statement,
        hot.log_min_duration_sample,
    );
    let g = &sess.guc;
    let sampled = sess.log.xact_sampled();
    if !(log_duration || min >= 0 || min_sample >= 0 || sampled) {
        return;
    }
    // matches src/backend/utils/adt/timestamp.c TimestampDifference
    let el = (types::datetime::current_timestamp() - sess.xact.stmt_start).max(0);
    let (secs, usecs) = (el / 1_000_000, el % 1_000_000);
    let msecs = usecs / 1000;
    let exceeded = |m: i32| {
        m == 0 || (m > 0 && (secs > i64::from(m) / 1000 || secs * 1000 + msecs >= i64::from(m)))
    };
    let mut in_sample = false;
    if exceeded(min_sample) {
        let rate = g.real("log_statement_sample_rate");
        in_sample = rate != 0.0 && (rate == 1.0 || crate::elog::random() <= rate);
    }
    if !(exceeded(min) || in_sample || log_duration || sampled) {
        return;
    }
    let msec = format!("{}.{:03}", secs * 1000 + msecs, usecs % 1000);
    let id = sqlstate::SUCCESSFUL_COMPLETION;
    if !((exceeded(min) || in_sample || sampled) && !was_logged) {
        return emit(sess, report!(Log, id, "duration: %s ms", msec), None);
    }
    match kind {
        Kind::Statement(sql) => {
            let d = detail_execute(sess, sql);
            emit(
                sess,
                report!(Log, id, "duration: %s ms  statement: %s", msec, sql),
                d,
            )
        }
        Kind::Parse(name, sql) => emit(
            sess,
            report!(
                Log,
                id,
                "duration: %s ms  parse %s: %s",
                msec,
                if name.is_empty() { "<unnamed>" } else { name },
                sql
            ),
            None,
        ),
        Kind::Bind(stmt, portal, sql) => {
            let d = params_detail(sess, portal);
            emit(
                sess,
                report!(
                    Log,
                    id,
                    "duration: %s ms  bind %s%s%s: %s",
                    msec,
                    if stmt.is_empty() { "<unnamed>" } else { stmt },
                    if portal.is_empty() { "" } else { "/" },
                    portal,
                    sql
                ),
                d,
            )
        }
        Kind::Execute(stmt, portal, sql) => {
            let d = params_detail(sess, portal);
            emit(
                sess,
                report!(
                    Log,
                    id,
                    "duration: %s ms  %s %s%s%s: %s",
                    msec,
                    "execute",
                    if stmt.is_empty() { "<unnamed>" } else { stmt },
                    if portal.is_empty() { "" } else { "/" },
                    portal,
                    sql
                ),
                d,
            )
        }
    }
}
