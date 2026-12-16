//! Check and show hooks, for the parameters that don't need a catalog or
//! a running server to validate.
//!
//! ponytail: hooks not here accept any value that passes the type checks:
//! TimeZone/log_timezone (names shown as given, no offsets/abbrevs),
//! timezone_abbreviations, lc_messages/lc_collate/lc_ctype (no setlocale check), role and
//! session_authorization (no role lookup), default_text_search_config,
//! default_table_access_method's catalog part, default_tablespace, temp_tablespaces'
//! catalog part, transaction_* (no snapshot/subxact state), client_encoding's
//! conversion check, max_stack_depth's rlimit check,
//! backtrace_functions, debug_io_direct, log_connections,
//! createrole_self_grant,
//! wal_consistency_checking,
//! primary_slot_name and the existence part of synchronized_standby_slots.
//! Add each when its subsystem lands.

use crate::{Guc, Msg, Source, Val, enum_name, msg};
use errors::{SqlState, args, sqlstate};

/// A check hook's failure (`GUC_check_errmsg` / `errdetail` / `errhint`).
pub struct HookErr {
    pub code: SqlState,
    /// Replaces the default "invalid value for parameter" message.
    pub msg: Option<Msg>,
    pub detail: Option<Msg>,
    pub hint: Option<Msg>,
}

impl HookErr {
    /// The hook's own message as an ERROR (for callers outside `set`).
    pub(crate) fn into_error(self) -> errors::PgError {
        let m = self.msg.expect("hook message");
        let mut e = errors::PgError::new(errors::Severity::Error, self.code, m.id, m.args);
        e.detail = self.detail;
        e.hint = self.hint;
        e
    }

    /// `GUC_check_errdetail`.
    pub fn detail(m: Msg) -> HookErr {
        detail(m)
    }

    /// `GUC_check_errmsg`.
    pub fn msg(m: Msg) -> HookErr {
        errmsg(sqlstate::INVALID_PARAMETER_VALUE, m)
    }
}

fn detail(m: Msg) -> HookErr {
    HookErr {
        code: sqlstate::INVALID_PARAMETER_VALUE,
        msg: None,
        detail: Some(m),
        hint: None,
    }
}

fn errmsg(code: SqlState, m: Msg) -> HookErr {
    HookErr {
        code,
        msg: Some(m),
        detail: None,
        hint: None,
    }
}

fn list_invalid() -> HookErr {
    detail(msg("List syntax is invalid.", vec![]))
}

/// A check hook's plain `return false`.
fn invalid() -> HookErr {
    HookErr {
        code: sqlstate::INVALID_PARAMETER_VALUE,
        msg: None,
        detail: None,
        hint: None,
    }
}

/// `strtou64(s, &endp, 0)` with `*endp == '\0'` and no ERANGE: leading
/// spaces, a sign (`-` wraps), `0x` hex, `0` octal.
pub fn parse_strtou64(s: &str) -> Option<u64> {
    let t = s.trim_start_matches(|c: char| is_space(c as u8) && c.is_ascii());
    let (neg, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let (radix, digits) = if let Some(h) = t.strip_prefix("0x").or(t.strip_prefix("0X")) {
        (16, h)
    } else if t.len() > 1 && t.starts_with('0') {
        (8, &t[1..])
    } else {
        (10, t)
    };
    if digits.is_empty() {
        // "" parses as 0 (endp at the end); a bare sign or "0x" doesn't
        return (s.trim().is_empty() || t == "0").then_some(0);
    }
    let v = u64::from_str_radix(digits, radix).ok()?;
    Some(if neg { v.wrapping_neg() } else { v })
}

/// xlogrecovery.c `check_recovery_target_time`: a date and time (no
/// special values), in range.
fn recovery_target_time(s: &str) -> Result<(), HookErr> {
    use types::datetime::parse::{
        DTK_DATE, MAXDATEFIELDS, MAXDATELEN, decode_date_time, parse_date_time,
    };
    if ["now", "today", "tomorrow", "yesterday"].contains(&s) {
        return Err(invalid());
    }
    let cfg = types::DateTimeConfig::default();
    let d = parse_date_time(s, MAXDATELEN + MAXDATEFIELDS)
        .ok()
        .and_then(|f| decode_date_time(&f, &cfg).ok())
        .ok_or_else(invalid)?;
    if d.dtype != DTK_DATE {
        return Err(invalid());
    }
    if types::datetime::timestamp::timestamptz_in(s, -1, &cfg).is_err() {
        return Err(detail(msg("Timestamp out of range: \"%s\".", args![s])));
    }
    Ok(())
}

/// `scanner_isspace`.
fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

/// `SplitIdentifierString` / `SplitGUCList`: `None` on a syntax error.
fn split(s: &str, sep: u8, downcase: bool, enc: &str) -> Option<Vec<String>> {
    let b = s.as_bytes();
    let mut i = 0;
    let skip = |i: &mut usize| {
        while *i < b.len() && is_space(b[*i]) {
            *i += 1;
        }
    };
    skip(&mut i);
    let mut out = Vec::new();
    if i == b.len() {
        return Some(out);
    }
    loop {
        let mut name = if b.get(i) == Some(&b'"') {
            let mut v = Vec::new();
            i += 1;
            loop {
                let q = b[i..].iter().position(|&c| c == b'"')? + i;
                v.extend_from_slice(&b[i..q]);
                if b.get(q + 1) == Some(&b'"') {
                    v.push(b'"');
                    i = q + 2;
                } else {
                    i = q + 1;
                    break;
                }
            }
            String::from_utf8(v).ok()?
        } else {
            let st = i;
            while i < b.len() && b[i] != sep && !is_space(b[i]) {
                i += 1;
            }
            if i == st {
                return None;
            }
            let t = &s[st..i];
            if downcase {
                t.to_ascii_lowercase()
            } else {
                t.to_string()
            }
        };
        skip(&mut i);
        let done = if b.get(i) == Some(&sep) {
            i += 1;
            skip(&mut i);
            false
        } else if i == b.len() {
            true
        } else {
            return None;
        };
        if downcase {
            crate::truncate_identifier(&mut name, enc);
        }
        out.push(name);
        if done {
            return Some(out);
        }
    }
}

/// `SplitIdentifierString`: unquoted names are downcased and truncated to
/// 63 bytes of database encoding `enc`.
pub fn split_identifier_string(s: &str, sep: u8, enc: &str) -> Option<Vec<String>> {
    split(s, sep, true, enc)
}

/// `SplitGUCList`: like [`split_identifier_string`] without case folding.
pub fn split_guc_list(s: &str, sep: u8) -> Option<Vec<String>> {
    split(s, sep, false, "UTF8")
}

/// `pg_clean_ascii`: bytes outside printable ASCII become `\xNN`.
fn clean_ascii(s: &str) -> String {
    let mut out = String::new();
    for c in s.bytes() {
        if (32..=126).contains(&c) {
            out.push(c as char);
        } else {
            out += &format!("\\x{c:02x}");
        }
    }
    out
}

/// `canonicalize_path` (Unix): collapse `//`, `.`, and `..` where possible,
/// drop trailing slashes.
pub(crate) fn canonicalize_path(p: &str) -> String {
    let abs = p.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for c in p.split('/') {
        match c {
            "" | "." => {}
            ".." if parts.last().is_some_and(|l| *l != "..") => {
                parts.pop();
            }
            ".." if abs => {}
            c => parts.push(c),
        }
    }
    let j = parts.join("/");
    match (abs, j.is_empty()) {
        (true, _) => format!("/{j}"),
        (false, true) => ".".into(),
        (false, false) => j,
    }
}

/// The GUC_check_errdetail texts of `check_timezone`.
fn tz_detail(d: &str) -> Msg {
    for id in [
        "Cannot specify months in time zone interval.",
        "Cannot specify days in time zone interval.",
        "PostgreSQL does not support leap seconds.",
        "UTC timezone offset is out of range.",
    ] {
        if d == id {
            return msg(id, vec![]);
        }
    }
    msg("UTC timezone offset is out of range.", vec![])
}

/// `check_datestyle`: canonical "Style, Order".
fn datestyle(g: &Guc, s: &str) -> Result<String, HookErr> {
    let cur = g.str("DateStyle");
    let (style, order) = cur.split_once(", ").unwrap_or(("ISO", "MDY"));
    let (mut style, mut order) = (style.to_string(), order.to_string());
    let (mut have_style, mut have_order, mut ok) = (false, false, true);
    let list = split_identifier_string(s, b',', "UTF8").ok_or_else(list_invalid)?;
    let starts = |t: &str, p: &str| t.len() >= p.len() && t[..p.len()].eq_ignore_ascii_case(p);
    for tok in &list {
        let t = tok.as_str();
        let mut set_style = |new: &str| {
            if have_style && style != new {
                ok = false;
            }
            style = new.into();
            have_style = true;
        };
        if t.eq_ignore_ascii_case("ISO") {
            set_style("ISO");
        } else if t.eq_ignore_ascii_case("SQL") {
            set_style("SQL");
        } else if starts(t, "POSTGRES") {
            set_style("Postgres");
        } else if t.eq_ignore_ascii_case("GERMAN") {
            set_style("German");
            if !have_order {
                order = "DMY".into();
            }
        } else if t.eq_ignore_ascii_case("YMD")
            || t.eq_ignore_ascii_case("DMY")
            || starts(t, "EURO")
            || t.eq_ignore_ascii_case("MDY")
            || t.eq_ignore_ascii_case("US")
            || starts(t, "NONEURO")
        {
            let new = if t.eq_ignore_ascii_case("YMD") {
                "YMD"
            } else if t.eq_ignore_ascii_case("DMY") || (starts(t, "EURO")) {
                "DMY"
            } else {
                "MDY"
            };
            if have_order && order != new {
                ok = false;
            }
            order = new.into();
            have_order = true;
        } else if t.eq_ignore_ascii_case("DEFAULT") {
            let sub = datestyle(g, &g.reset_string("DateStyle").unwrap_or_default())?;
            let (s2, o2) = sub.split_once(", ").unwrap();
            if !have_style {
                style = s2.into();
            }
            if !have_order {
                order = o2.into();
            }
        } else {
            return Err(detail(msg("Unrecognized key word: \"%s\".", args![t])));
        }
    }
    if !ok {
        return Err(detail(msg(
            "Conflicting \"DateStyle\" specifications.",
            vec![],
        )));
    }
    Ok(format!("{style}, {order}"))
}

/// Process-type names of `proctypelist.h` (log_min_messages).
const PROCESS_TYPES: &[&str] = &[
    "archiver",
    "autovacuum",
    "backend",
    "bgworker",
    "bgwriter",
    "checkpointer",
    "postmaster",
    "ioworker",
    "syslogger",
    "slotsyncworker",
    "startup",
    "walreceiver",
    "walsender",
    "walsummarizer",
    "walwriter",
];

const LOG_LEVELS: &[&str] = &[
    "debug5", "debug4", "debug3", "debug2", "debug1", "debug", "info", "notice", "warning",
    "error", "log", "fatal", "panic",
];

/// `check_log_min_messages` (elog.c): canonical, sorted form.
fn log_min_messages(s: &str) -> Result<String, HookErr> {
    let mut list = split_guc_list(s, b',').ok_or_else(list_invalid)?;
    let level_ok = |l: &str| LOG_LEVELS.iter().any(|x| x.eq_ignore_ascii_case(l));
    let mut have_default = false;
    let mut seen: Vec<&str> = Vec::new();
    for e in &list {
        match e.split_once(':') {
            None => {
                if have_default {
                    return Err(detail(msg(
                        "Redundant specification of default log level.",
                        vec![],
                    )));
                }
                if !level_ok(e) {
                    return Err(detail(msg("Unrecognized log level: \"%s\".", args![e])));
                }
                have_default = true;
            }
            Some((ptype, level)) => {
                if !level_ok(level) {
                    return Err(detail(msg(
                        "Unrecognized log level for process type \"%s\": \"%s\".",
                        args![ptype, level],
                    )));
                }
                let Some(p) = PROCESS_TYPES.iter().find(|p| p.eq_ignore_ascii_case(ptype)) else {
                    return Err(detail(msg(
                        "Unrecognized process type \"%s\".",
                        args![ptype],
                    )));
                };
                if seen.contains(p) {
                    return Err(detail(msg(
                        "Redundant log level specification for process type \"%s\".",
                        args![ptype],
                    )));
                }
                seen.push(p);
            }
        }
    }
    if !have_default {
        return Err(detail(msg("Default log level was not defined.", vec![])));
    }
    list.sort_by(|a, b| match (a.contains(':'), b.contains(':')) {
        (false, _) => std::cmp::Ordering::Less,
        (_, false) => std::cmp::Ordering::Greater,
        _ => a.cmp(b),
    });
    Ok(list.join(", "))
}

/// `check_client_encoding`: Ok(canonical name), Err(None) for an unknown
/// (or server-only) encoding, Err(Some(name)) for one without a conversion
/// to and from `server`.
pub(crate) fn client_encoding(s: &str, server: &str) -> Result<String, Option<&'static str>> {
    let clean: String = s
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let (_, canon) = crate::ENCODINGS
        .iter()
        .find(|(a, _)| *a == clean)
        .ok_or(None)?;
    if *canon == "MULE_INTERNAL" {
        return Err(None);
    }
    // PrepareClientEncoding: FindDefaultConversionProc both ways
    let ok = server.is_empty()
        || *canon == server
        || [*canon, server].contains(&"SQL_ASCII")
        || types::mb::has_conversion(canon, server);
    if !ok {
        return Err(Some(canon));
    }
    // Pre-9.1 JDBC drivers want "UNICODE" read back as sent.
    Ok(if s == "UNICODE" {
        s.into()
    } else {
        canon.to_string()
    })
}

const SLRU_BUFFERS: &[&str] = &[
    "commit_timestamp_buffers",
    "multixact_member_buffers",
    "multixact_offset_buffers",
    "notify_buffers",
    "serializable_buffers",
    "subtransaction_buffers",
    "transaction_buffers",
];

/// Refuses `password_encryption = md5` unless `ferrogres.allow_classical_crypto`.
pub(crate) fn classical(g: &Guc, e: u16) -> Result<(), HookErr> {
    let id = g
        .lookup("password_encryption")
        .expect("password_encryption");
    if enum_name(&g.def(id), e) == "md5" && !g.bool("ferrogres.allow_classical_crypto") {
        return Err(HookErr {
            code: sqlstate::FEATURE_NOT_SUPPORTED,
            msg: Some(msg(
                "md5 password encryption is classical cryptography and is refused",
                vec![],
            )),
            detail: None,
            hint: Some(msg(
                "Start the server with ferrogres.allow_classical_crypto = on to allow it.",
                vec![],
            )),
        });
    }
    Ok(())
}

/// The check hook for `name`; may canonicalize `v`.
pub(crate) fn check(g: &Guc, name: &str, v: &mut Val, source: Source) -> Result<(), HookErr> {
    let linux = cfg!(target_os = "linux");
    match (name, v) {
        // localbuf.c check_temp_buffers
        ("temp_buffers", Val::Int(n))
            if source != Source::Test
                && g.nloc_buffer != 0
                && g.nloc_buffer as i64 != *n as i64 =>
        {
            return Err(detail(msg(
                "\"temp_buffers\" cannot be changed after any temporary tables have been accessed in the session.",
                vec![],
            )));
        }
        ("application_name" | "cluster_name", Val::Str(Some(s))) => *s = clean_ascii(s),
        // pg_locale.c check_locale_monetary / _numeric / _time: does the OS know it
        ("lc_monetary" | "lc_numeric" | "lc_time", Val::Str(Some(s))) => {
            if !types::locale::exists(s) {
                return Err(invalid());
            }
        }
        ("DateStyle", Val::Str(Some(s))) => *s = datestyle(g, s)?,
        ("TimeZone", Val::Str(Some(s))) => {
            if let Some(db) = g.tzdb() {
                types::datetime::check_timezone(s, db).map_err(|(m, d)| HookErr {
                    code: sqlstate::INVALID_PARAMETER_VALUE,
                    msg: m.map(|_| {
                        msg(
                            "time zone \"%s\" appears to use leap seconds",
                            args![s.as_str()],
                        )
                    }),
                    detail: d.map(|d| tz_detail(&d)),
                    hint: None,
                })?;
            }
        }
        ("timezone_abbreviations", Val::Str(Some(s))) => {
            let dir = g.share_dir().map(|d| d.join("timezonesets"));
            // Only a real share directory has the files; without one, only
            // the built-in "Default" set exists.
            types::datetime::AbbrevTable::load(s, dir.as_deref()).map_err(|e| HookErr {
                code: e.code,
                msg: Some(e.message.clone()),
                detail: e.detail.clone(),
                hint: e.hint.clone(),
            })?;
        }
        ("client_encoding", Val::Str(Some(s))) => {
            *s = client_encoding(s, g.str("server_encoding")).map_err(|e| match e {
                None => HookErr {
                    code: sqlstate::INVALID_PARAMETER_VALUE,
                    msg: None,
                    detail: None,
                    hint: None,
                },
                Some(canon) => HookErr {
                    code: sqlstate::FEATURE_NOT_SUPPORTED,
                    ..detail(msg(
                        "Conversion between %s and %s is not supported.",
                        args![canon, g.str("server_encoding")],
                    ))
                },
            })?
        }
        ("search_path" | "temp_tablespaces", Val::Str(Some(s))) => {
            split_identifier_string(s, b',', "UTF8").ok_or_else(list_invalid)?;
        }
        // tableamapi.c check_default_table_access_method; the catalog lookup
        // is query::varcmds::check_table_am_setting
        ("default_table_access_method", Val::Str(Some(s))) if s.is_empty() => {
            return Err(detail(msg(
                "\"%s\" cannot be empty.",
                args!["default_table_access_method"],
            )));
        }
        ("default_table_access_method", Val::Str(Some(s))) if s.len() >= 64 => {
            return Err(detail(msg(
                "\"%s\" is too long (maximum %d characters).",
                args!["default_table_access_method", 63],
            )));
        }
        // slot.c check_synchronized_standby_slots / validate_sync_standby_slots
        // (ReplicationSlotValidateNameInternal; the slots' existence isn't checked)
        ("synchronized_standby_slots", Val::Str(Some(s))) if !s.is_empty() => {
            for n in split_identifier_string(s, b',', "UTF8").ok_or_else(list_invalid)? {
                let err = |code, m: Msg, hint: Option<Msg>| HookErr {
                    code,
                    hint,
                    ..detail(m)
                };
                if n.is_empty() {
                    return Err(err(
                        sqlstate::INVALID_NAME,
                        msg("replication slot name \"%s\" is too short", args![n]),
                        None,
                    ));
                }
                if n.len() >= 64 {
                    return Err(err(
                        sqlstate::NAME_TOO_LONG,
                        msg("replication slot name \"%s\" is too long", args![n]),
                        None,
                    ));
                }
                if !(n.bytes()).all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') {
                    return Err(err(
                        sqlstate::INVALID_NAME,
                        msg(
                            "replication slot name \"%s\" contains invalid character",
                            args![n],
                        ),
                        Some(msg(
                            "Replication slot names may only contain lower case letters, numbers, and the underscore character.",
                            args![],
                        )),
                    ));
                }
                if n == "pg_conflict_detection" {
                    return Err(err(
                        sqlstate::RESERVED_NAME,
                        msg("replication slot name \"%s\" is reserved", args![n]),
                        Some(msg(
                            "The name \"%s\" is reserved for the conflict detection slot.",
                            args!["pg_conflict_detection"],
                        )),
                    ));
                }
            }
        }
        ("output_plugin_libraries", Val::Str(Some(s))) => {
            split_guc_list(s, b',').ok_or_else(list_invalid)?;
        }
        ("log_destination", Val::Str(Some(s))) => {
            for t in split_identifier_string(s, b',', "UTF8").ok_or_else(list_invalid)? {
                if !["stderr", "csvlog", "jsonlog", "syslog"]
                    .contains(&t.to_ascii_lowercase().as_str())
                {
                    return Err(detail(msg("Unrecognized key word: \"%s\".", args![t])));
                }
            }
        }
        ("createrole_self_grant", Val::Str(Some(s))) => {
            // user.c check_createrole_self_grant
            for t in split_identifier_string(s, b',', "UTF8").ok_or_else(list_invalid)? {
                if !["set", "inherit"].contains(&t.to_ascii_lowercase().as_str()) {
                    return Err(detail(msg("Unrecognized key word: \"%s\".", args![t])));
                }
            }
        }
        ("restrict_nonsystem_relation_kind", Val::Str(Some(s))) => {
            // matches tcop/postgres.c check_restrict_nonsystem_relation_kind
            for t in split_identifier_string(s, b',', "UTF8").ok_or_else(list_invalid)? {
                if !["view", "foreign-table"].contains(&t.to_ascii_lowercase().as_str()) {
                    return Err(detail(msg("Unrecognized key word: \"%s\".", args![t])));
                }
            }
        }
        ("log_min_messages", Val::Str(Some(s))) => *s = log_min_messages(s)?,
        ("external_pid_file" | "log_directory", Val::Str(Some(s))) => *s = canonicalize_path(s),
        ("default_with_oids", Val::Bool(true)) => {
            return Err(errmsg(
                sqlstate::FEATURE_NOT_SUPPORTED,
                msg("tables declared WITH OIDS are not supported", vec![]),
            ));
        }
        ("standard_conforming_strings", Val::Bool(false)) => {
            return Err(errmsg(
                sqlstate::FEATURE_NOT_SUPPORTED,
                msg("non-standard string literals are not supported", vec![]),
            ));
        }
        // Ferrogres: classical crypto refused unless the flag is on. File and
        // command-line values are left to the startup check (server/main.rs).
        ("password_encryption", Val::Enum(e))
            if !matches!(
                source,
                Source::Default
                    | Source::DynamicDefault
                    | Source::EnvVar
                    | Source::File
                    | Source::Argv
                    | Source::Global
            ) =>
        {
            classical(g, *e)?
        }
        ("bonjour", Val::Bool(true)) => {
            return Err(errmsg(
                sqlstate::INVALID_PARAMETER_VALUE,
                msg("Bonjour is not supported by this build", vec![]),
            ));
        }
        ("log_parser_stats" | "log_planner_stats" | "log_executor_stats", Val::Bool(true))
            if g.bool("log_statement_stats") =>
        {
            return Err(detail(msg(
                "Cannot enable parameter when \"log_statement_stats\" is true.",
                vec![],
            )));
        }
        ("log_statement_stats", Val::Bool(true))
            if g.bool("log_parser_stats")
                || g.bool("log_planner_stats")
                || g.bool("log_executor_stats") =>
        {
            return Err(detail(msg(
                "Cannot enable \"log_statement_stats\" when \"log_parser_stats\", \"log_planner_stats\", or \"log_executor_stats\" is true.",
                vec![],
            )));
        }
        ("wal_buffers", Val::Int(n)) => {
            if *n == -1 {
                if g.int("wal_buffers") == -1 {
                    return Ok(());
                }
                // XLOGChooseNumBuffers: ~3% of shared_buffers, 8 .. one segment.
                *n = (g.int("shared_buffers") / 32)
                    .min(g.int("wal_segment_size") / 8192)
                    .max(8);
            }
            *n = (*n).max(4);
        }
        ("autovacuum_work_mem", Val::Int(n)) if *n != -1 => *n = (*n).max(64),
        (s, Val::Int(n)) if SLRU_BUFFERS.contains(&s) && *n % 16 != 0 => {
            return Err(detail(msg(
                "\"%s\" must be a multiple of %d.",
                args![s, 16],
            )));
        }
        ("vacuum_buffer_usage_limit", Val::Int(n))
            if *n != 0 && !(128..=16 * 1024 * 1024).contains(n) =>
        {
            return Err(detail(msg(
                "\"%s\" must be 0 or between %d kB and %d kB.",
                args!["vacuum_buffer_usage_limit", 128, 16 * 1024 * 1024],
            )));
        }
        ("wal_segment_size", Val::Int(n))
            if !(n.count_ones() == 1 && (1 << 20..=1 << 30).contains(n)) =>
        {
            return Err(detail(msg(
                "The WAL segment size must be a power of two between 1 MB and 1 GB.",
                vec![],
            )));
        }
        ("io_max_concurrency", Val::Int(0)) => {
            return Err(detail(msg(
                "Only -1 or values bigger than 0 are valid.",
                vec![],
            )));
        }
        ("huge_page_size", Val::Int(n)) if !linux && *n != 0 => {
            return Err(detail(msg(
                "\"huge_page_size\" must be 0 on this platform.",
                vec![],
            )));
        }
        // matches src/backend/replication/syncrep.c check_synchronous_standby_names
        ("synchronous_standby_names", Val::Str(Some(s))) if !s.is_empty() => {
            match crate::syncrep::parse(s) {
                Err(d) => {
                    return Err(HookErr {
                        code: sqlstate::SYNTAX_ERROR,
                        ..detail(msg("%s", args![d]))
                    });
                }
                Ok(c) if c.num_sync <= 0 => {
                    return Err(HookErr::msg(msg(
                        "number of synchronous standbys (%d) must be greater than zero",
                        args![c.num_sync],
                    )));
                }
                Ok(_) => {}
            }
        }
        // xlogrecovery.c check_recovery_target*
        ("recovery_target", Val::Str(Some(s))) if !s.is_empty() && s != "immediate" => {
            return Err(detail(msg(
                "The only allowed value is \"immediate\".",
                vec![],
            )));
        }
        ("recovery_target_lsn", Val::Str(Some(s)))
            if !s.is_empty() && types::pg_lsn::pg_lsn_in(s).is_err() =>
        {
            return Err(invalid());
        }
        ("recovery_target_name", Val::Str(Some(s))) if s.len() >= 64 => {
            return Err(detail(msg(
                "\"%s\" is too long (maximum %d characters).",
                args!["recovery_target_name", 63],
            )));
        }
        ("recovery_target_time", Val::Str(Some(s))) if !s.is_empty() => recovery_target_time(s)?,
        ("recovery_target_timeline", Val::Str(Some(s))) if s != "current" && s != "latest" => {
            match parse_strtou64(s) {
                None => {
                    return Err(detail(msg(
                        "\"%s\" is not a valid number.",
                        args!["recovery_target_timeline"],
                    )));
                }
                Some(t) if !(1..=u32::MAX as u64).contains(&t) => {
                    return Err(detail(msg(
                        "\"%s\" must be between %u and %u.",
                        args!["recovery_target_timeline", 1u32, u32::MAX],
                    )));
                }
                _ => {}
            }
        }
        ("recovery_target_xid", Val::Str(Some(s))) if !s.is_empty() => {
            let t = s.trim_start_matches(|c: char| c.is_ascii_whitespace());
            match parse_strtou64(t).filter(|_| !t.starts_with('-')) {
                None => {
                    return Err(detail(msg(
                        "\"%s\" is not a valid number.",
                        args!["recovery_target_xid"],
                    )));
                }
                Some(x) if (x as u32) < 3 => {
                    return Err(detail(msg(
                        "\"%s\" without epoch must be greater than or equal to %u.",
                        args!["recovery_target_xid", 3u32],
                    )));
                }
                _ => {}
            }
        }
        // RECOVERY_PREFETCH_ON is option index 1.
        ("recovery_prefetch", Val::Enum(1)) if !linux => {
            return Err(detail(msg(
                "\"recovery_prefetch\" is not supported on platforms that lack support for issuing read-ahead advice.",
                vec![],
            )));
        }
        _ => {}
    }
    Ok(())
}

/// The show hook for `name`, if it has one.
pub(crate) fn show(g: &Guc, name: &str) -> Option<String> {
    Some(match name {
        "archive_command" if g.enum_str("archive_mode") == "off" => "(disabled)".into(),
        "data_directory_mode" | "log_file_mode" | "unix_socket_permissions" => {
            format!("{:04o}", g.int(name))
        }
        // matches src/backend/access/transam/xlog.c show_effective_wal_level
        "effective_wal_level" => match (g.enum_str("wal_level"), g.effective_wal_logical) {
            ("minimal", _) => "minimal".into(),
            (_, Some(true)) => "logical".into(),
            (_, Some(false)) => "replica".into(),
            (l, None) => l.into(),
        },
        "seed" => "unavailable".into(),
        // pq_getkeepalives*: what the socket has (0 on a Unix socket).
        "tcp_keepalives_idle" => g.ka_shown[0].to_string(),
        "tcp_keepalives_interval" => g.ka_shown[1].to_string(),
        "tcp_keepalives_count" => g.ka_shown[2].to_string(),
        "tcp_user_timeout" => g.ka_shown[3].to_string(),
        "timing_clock_source" => match g.enum_str(name) {
            "auto" => "auto (system)".into(),
            s => s.into(),
        },
        "role" if g.str("role").is_empty() => "none".into(),
        // show_timezone: the canonical zone name.
        "TimeZone" => {
            let db = g.tzdb()?;
            types::datetime::check_timezone(g.str("TimeZone"), db)
                .ok()?
                .name()
                .to_string()
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitting() {
        let v = |x: &[&str]| Some(x.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            split_identifier_string(" a , \"B c\",D ", b',', "UTF8"),
            v(&["a", "B c", "d"])
        );
        assert_eq!(split_identifier_string("", b',', "UTF8"), v(&[]));
        assert_eq!(split_identifier_string("\"\"", b',', "UTF8"), v(&[""]));
        assert_eq!(
            split_identifier_string("a\"\"b", b',', "UTF8"),
            v(&["a\"\"b"])
        );
        assert_eq!(
            split_identifier_string("\"a\"\"b\"", b',', "UTF8"),
            v(&["a\"b"])
        );
        assert_eq!(split_identifier_string("a,", b',', "UTF8"), None);
        assert_eq!(split_identifier_string("a b", b',', "UTF8"), None);
        assert_eq!(split_guc_list("pgoutput,", b','), None);
        assert_eq!(split_guc_list("Foo", b','), v(&["Foo"]));
    }

    #[test]
    fn paths_and_ascii() {
        assert_eq!(canonicalize_path("log/"), "log");
        assert_eq!(canonicalize_path("/a//b/./c/../d/"), "/a/b/d");
        assert_eq!(canonicalize_path("../x"), "../x");
        assert_eq!(canonicalize_path("/.."), "/");
        assert_eq!(clean_ascii("héllo\t"), "h\\xc3\\xa9llo\\x09");
    }

    #[test]
    fn encodings() {
        assert_eq!(
            client_encoding("utf-8", "UTF8").ok().as_deref(),
            Some("UTF8")
        );
        assert_eq!(
            client_encoding("UNICODE", "UTF8").ok().as_deref(),
            Some("UNICODE")
        );
        assert_eq!(
            client_encoding("unicode", "UTF8").ok().as_deref(),
            Some("UTF8")
        );
        assert_eq!(
            client_encoding("latin1", "UTF8").ok().as_deref(),
            Some("LATIN1")
        );
        assert_eq!(
            client_encoding("SQL_ASCII", "UTF8").ok().as_deref(),
            Some("SQL_ASCII")
        );
        assert_eq!(client_encoding("nope", "UTF8"), Err(None));
        assert_eq!(client_encoding("win1252", "LATIN1"), Err(Some("WIN1252")));
        assert!(client_encoding("win1250", "LATIN2").is_ok());
        assert!(client_encoding("utf8", "LATIN2").is_ok());
    }
}
