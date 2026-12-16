//! The server log: `send_message_to_server_log` of elog.c (log_line_prefix,
//! log_error_verbosity, log_min_error_statement, the STATEMENT line), csvlog.c
//! and jsonlog.c, and the logging collector of postmaster/syslogger.c as a
//! thread fed by a channel (backends send whole messages, so lines never
//! interleave).
//!
//! The [`Logger`] is the process's stderr: one per process, set once by
//! [`init`], its settings replaced by [`reload`]. What identifies the
//! caller (user, database, pid, query, ...) is per thread ([`Ctx`]), set by
//! the session; a thread that sets nothing logs as the postmaster.

use errors::{PgError, Severity};
use guc::Guc;
use std::cell::RefCell;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use types::datetime::Tz;

const DEST_STDERR: u8 = 1;
const DEST_CSV: u8 = 2;
const DEST_JSON: u8 = 4;

/// `PGERROR_TERSE`, `PGERROR_DEFAULT`, `PGERROR_VERBOSE`.
const TERSE: u8 = 0;
const DEFAULT: u8 = 1;
const VERBOSE: u8 = 2;

/// postgresql.conf settings the log reads, as of the last reload.
struct Cfg {
    prefix: String,
    dest: u8,
    tz: Option<Arc<Tz>>,
    /// `log_min_messages` (a list of `[type:]level`).
    min_messages: String,
    verbosity: u8,
    min_error_statement: Severity,
    collector: bool,
    files: FileCfg,
}

#[derive(Clone)]
struct FileCfg {
    dir: String,
    filename: String,
    mode: u32,
    age_min: i32,
    size_kb: i32,
    truncate: bool,
    dest: u8,
    tz: Option<Arc<Tz>>,
}

enum Cmd {
    Write(u8, Vec<u8>),
    Rotate,
    Reconfig(FileCfg),
    Flush(Sender<()>),
}

/// The server's log: its settings and the collector's channel. One per
/// server, in `Shared`; [`Logger::init`] sets it up once the configuration
/// is read (before that messages go to stderr unformatted).
#[derive(Default)]
pub struct Logger {
    cfg: RwLock<Option<Arc<Cfg>>>,
    tx: Mutex<Option<Sender<Cmd>>>,
}

/// What a thread logs with: the server's [`Logger`] and who it is. A client
/// session's [`Log`] is shared (by `Rc`) between its connection and its
/// session; background threads make their own.
#[derive(Clone)]
pub struct Log {
    logger: Arc<Logger>,
    ctx: Rc<RefCell<Ctx>>,
}

/// What identifies the thread's messages (upstream's MyProcPort, MyProc,
/// MyProcPid, debug_query_string, ...).
#[derive(Clone)]
pub struct Ctx {
    pub backend: &'static str,
    pub pid: i32,
    /// A client session's login: user, database.
    pub login: Option<(String, String)>,
    /// `remote_host` ("[local]" on a Unix socket) and `remote_port`.
    pub remote: Option<(String, String)>,
    pub app: String,
    pub start: i64,
    pub xid: u32,
    pub vxid: Option<(u32, u32)>,
    pub query: Option<String>,
    pub ps: String,
    /// `errhidestmt(true)` for the message being logged.
    hide: bool,
    /// Bound portals: (statement name, `$n` values for the log).
    portals: std::collections::HashMap<String, (String, Bound)>,
    sampled: bool,
    /// Session overrides of log_error_verbosity, log_min_error_statement and
    /// log_min_messages.
    pub verbosity: Option<u8>,
    pub min_error_statement: Option<Severity>,
    pub min_messages: Option<String>,
    lines: [u64; 3],
}

impl Ctx {
    fn new() -> Ctx {
        Ctx {
            backend: "postmaster",
            pid: std::process::id() as i32,
            login: None,
            remote: None,
            app: String::new(),
            start: now().0,
            xid: 0,
            vxid: None,
            query: None,
            ps: String::new(),
            hide: false,
            portals: Default::default(),
            sampled: false,
            verbosity: None,
            min_error_statement: None,
            min_messages: None,
            lines: [0; 3],
        }
    }
}

impl Log {
    /// A thread of the given backend type.
    pub fn new(logger: Arc<Logger>, backend: &'static str) -> Log {
        let mut c = Ctx::new();
        c.backend = backend;
        Log {
            logger,
            ctx: Rc::new(RefCell::new(c)),
        }
    }

    /// Changes this log's [`Ctx`].
    pub fn with(&self, f: impl FnOnce(&mut Ctx)) {
        f(&mut self.ctx.borrow_mut());
    }

    /// Logs `e` without the STATEMENT line (`errhidestmt(true)`).
    pub fn log_hide(&self, e: &PgError) {
        self.with(|c| c.hide = true);
        self.log(e);
        self.with(|c| c.hide = false);
    }

    /// Remembers what a Bind message bound (for "Parameters:" in the log).
    pub fn set_portal(&self, portal: &str, stmt: &str, params: Bound) {
        self.with(|c| match c.portals.get_mut(portal) {
            Some(e) => {
                e.0.clear();
                e.0.push_str(stmt);
                e.1 = params;
            }
            None => {
                c.portals
                    .insert(portal.to_string(), (stmt.to_string(), params));
            }
        });
    }

    /// The statement name a portal was bound from.
    pub fn portal_stmt(&self, portal: &str) -> Option<String> {
        self.ctx.borrow().portals.get(portal).map(|p| p.0.clone())
    }

    /// The parameters a portal was bound with, as the log shows them.
    pub fn portal_params(&self, portal: &str) -> Option<String> {
        self.ctx.borrow().portals.get(portal).map(|p| {
            let b = &p.1;
            crate::stmtlog::param_string(&b.values, &b.formats, b.max)
        })
    }

    /// Decides, at the start of a transaction, whether it is logged
    /// (`log_transaction_sample_rate`).
    pub fn sample_xact(&self, rate: f64) {
        let s = rate != 0.0 && (rate == 1.0 || random() <= rate);
        self.with(|c| c.sampled = s);
    }

    pub fn xact_sampled(&self) -> bool {
        self.ctx.borrow().sampled
    }
}

/// A Bind message's parameter values, made into the log's string only
/// when a line shows them (`log_parameter_max_length` as of the Bind).
#[derive(Clone, Default)]
pub struct Bound {
    pub values: Vec<Option<Vec<u8>>>,
    pub formats: Vec<i16>,
    pub max: i32,
}

/// A uniform number in [0, 1].
pub fn random() -> f64 {
    let mut b = [0u8; 8];
    let _ = types::uuid::strong_random(&mut b);
    (u64::from_le_bytes(b) >> 11) as f64 / (1u64 << 53) as f64
}

/// (seconds, milliseconds) since the epoch.
fn now() -> (i64, i64) {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs() as i64, i64::from(d.subsec_millis()))
}

pub fn severity_of(s: &str) -> Severity {
    match s {
        "debug5" => Severity::Debug5,
        "debug4" => Severity::Debug4,
        "debug3" => Severity::Debug3,
        "debug2" => Severity::Debug2,
        "debug1" | "debug" => Severity::Debug1,
        "log" => Severity::Log,
        "info" => Severity::Info,
        "notice" => Severity::Notice,
        "warning" => Severity::Warning,
        "error" => Severity::Error,
        "fatal" => Severity::Fatal,
        _ => Severity::Panic,
    }
}

/// The `log_min_messages` level for a backend type.
fn min_for(list: &str, backend: &str) -> Severity {
    // guc.c process type names
    let ty = match backend {
        "client backend" => "backend",
        "autovacuum worker" | "autovacuum launcher" => "autovacuum",
        b => b,
    };
    let mut default = Severity::Warning;
    let mut specific = None;
    for e in list.split(',').map(str::trim) {
        match e.split_once(':') {
            Some((t, l)) if t.eq_ignore_ascii_case(ty) => {
                specific = Some(severity_of(&l.to_ascii_lowercase()))
            }
            Some(_) => {}
            None => default = severity_of(&e.to_ascii_lowercase()),
        }
    }
    specific.unwrap_or(default)
}

/// elog.c `is_log_level_output`.
pub fn is_log_level_output(elevel: Severity, min: Severity) -> bool {
    if elevel == Severity::Log {
        min == Severity::Log || min <= Severity::Error
    } else if min == Severity::Log {
        elevel >= Severity::Fatal
    } else {
        elevel >= min
    }
}

fn parse_dest(s: &str) -> u8 {
    let mut d = 0;
    for t in s.split(',').map(|t| t.trim().to_ascii_lowercase()) {
        d |= match t.as_str() {
            "stderr" => DEST_STDERR,
            "csvlog" => DEST_CSV,
            "jsonlog" => DEST_JSON,
            // ponytail: no syslog; it logs to stderr instead
            "syslog" => DEST_STDERR,
            _ => 0,
        };
    }
    d
}

pub fn verbosity_of(g: &Guc) -> u8 {
    match g.enum_str("log_error_verbosity") {
        "terse" => TERSE,
        "verbose" => VERBOSE,
        _ => DEFAULT,
    }
}

fn cfg_of(g: &Guc) -> Cfg {
    let tz = g.tzdb().and_then(|d| d.tzset(g.str("log_timezone")));
    let dest = parse_dest(g.str("log_destination"));
    Cfg {
        prefix: g.str("log_line_prefix").to_string(),
        dest,
        tz: tz.clone(),
        min_messages: g.str("log_min_messages").to_string(),
        verbosity: verbosity_of(g),
        min_error_statement: severity_of(g.enum_str("log_min_error_statement")),
        collector: g.bool("logging_collector"),
        files: FileCfg {
            dir: g.str("log_directory").to_string(),
            filename: g.str("log_filename").to_string(),
            mode: g.int("log_file_mode") as u32,
            age_min: g.int("log_rotation_age"),
            size_kb: g.int("log_rotation_size"),
            truncate: g.bool("log_truncate_on_rotation"),
            dest,
            tz,
        },
    }
}

impl Logger {
    /// Sets the logger up from the startup configuration, and starts the
    /// collector if `logging_collector` is on (`SysLogger_Start`). Calling
    /// it again does nothing.
    pub fn init(self: &Arc<Self>, g: &Guc, data_dir: &Path) -> Result<(), PgError> {
        if self.cfg.read().unwrap_or_else(|e| e.into_inner()).is_some() {
            return Ok(());
        }
        let cfg = cfg_of(g);
        if cfg.collector {
            // syslogger.c SysLogger_Start: said on stderr, before it is redirected
            Log::new(self.clone(), "postmaster").log(
                &errors::report!(
                    Log,
                    errors::sqlstate::SUCCESSFUL_COMPLETION,
                    "redirecting log output to logging collector process"
                )
                .hint(
                    "Future log output will appear in directory \"%s\".",
                    errors::args![g.str("log_directory")],
                ),
            );
            let collector = Collector::start(self.clone(), cfg.files.clone(), data_dir)?;
            let (t, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("logger".into())
                .spawn(move || collector.run(rx))
                .map_err(|e| {
                    errors::report!(
                        Fatal,
                        errors::sqlstate::SUCCESSFUL_COMPLETION,
                        "could not fork system logger: %s",
                        e.to_string()
                    )
                })?;
            *self.tx.lock().unwrap() = Some(t);
        }
        *self.cfg.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(cfg));
        Ok(())
    }

    /// Logs `e` as a thread of type `backend` that has no [`Log`] of its own
    /// (its `%l` line numbers start over with each message).
    pub fn log_as(self: &Arc<Self>, backend: &'static str, e: &PgError) {
        Log::new(self.clone(), backend).log(e);
    }

    /// A SIGHUP: the settings changed (the collector rereads its own).
    pub fn reload(&self, g: &Guc) {
        let Some(old) = self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone() else {
            return;
        };
        let mut cfg = cfg_of(g);
        // logging_collector can't change without a restart
        cfg.collector = old.collector;
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(Cmd::Reconfig(cfg.files.clone()));
        }
        *self.cfg.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(cfg));
    }

    /// pg_rotate_logfile / SIGUSR1: rotate every log file now. False
    /// without a collector.
    pub fn rotate(&self) -> bool {
        match self.tx.lock().unwrap().clone() {
            Some(tx) => tx.send(Cmd::Rotate).is_ok(),
            None => false,
        }
    }

    /// Waits until the collector has written everything sent so far.
    pub fn flush(&self) {
        if let Some(tx) = self.tx.lock().unwrap().clone() {
            let (a, b) = std::sync::mpsc::channel();
            if tx.send(Cmd::Flush(a)).is_ok() {
                let _ = b.recv_timeout(Duration::from_secs(5));
            }
        }
    }
}

// ---------------------------------------------------------------- format

/// `YYYY-MM-DD HH:MM:SS.mmm ZONE` (elog.c get_formatted_log_time) or
/// without the milliseconds (`%t`, session start).
fn timestamp(tz: Option<&Tz>, secs: i64, ms: Option<i64>) -> String {
    let tm = tz
        .and_then(|z| z.localtime(secs))
        .or_else(|| types::datetime::tz::gmtime(secs));
    let Some(t) = tm else { return String::new() };
    let frac = ms.map_or(String::new(), |m| format!(".{m:03}"));
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}{frac} {}",
        t.year + 1900,
        t.mon + 1,
        t.mday,
        t.hour,
        t.min,
        t.sec,
        t.zone.unwrap_or_default()
    )
}

fn pad(out: &mut String, s: &str, padding: i32) {
    if padding == 0 {
        out.push_str(s);
    } else {
        let w = padding.unsigned_abs() as usize;
        let n = s.chars().count();
        let fill = " ".repeat(w.saturating_sub(n));
        if padding > 0 {
            out.push_str(&fill);
            out.push_str(s);
        } else {
            out.push_str(s);
            out.push_str(&fill);
        }
    }
}

fn spaces(out: &mut String, padding: i32) {
    out.push_str(&" ".repeat(padding.unsigned_abs() as usize));
}

fn session_id(c: &Ctx) -> String {
    format!("{:x}.{:x}", c.start, c.pid)
}

/// elog.c `log_status_format`.
fn status_format(
    out: &mut String,
    format: &str,
    cfg: &Cfg,
    c: &mut Ctx,
    sqlstate: &str,
    (secs, ms): (i64, i64),
) {
    c.lines[0] += 1;
    let b: Vec<char> = format.chars().collect();
    let mut i = 0;
    while i < b.len() {
        if b[i] != '%' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        i += 1;
        if i >= b.len() {
            break;
        }
        if b[i] == '%' {
            out.push('%');
            i += 1;
            continue;
        }
        // process_log_prefix_padding
        let mut padding = 0i32;
        if b[i] <= '9' {
            let mut sign = 1;
            if b[i] == '-' {
                i += 1;
                if i >= b.len() {
                    break;
                }
                sign = -1;
            }
            while i < b.len() && b[i].is_ascii_digit() {
                padding = padding
                    .saturating_mul(10)
                    .saturating_add(b[i] as i32 - '0' as i32);
                i += 1;
            }
            if i >= b.len() {
                break;
            }
            padding *= sign;
        }
        let port = c.login.is_some();
        let unknown = |s: &str| {
            if s.is_empty() {
                "[unknown]".to_string()
            } else {
                s.to_string()
            }
        };
        match b[i] {
            'a' if port => pad(out, &unknown(&c.app), padding),
            'u' if port => pad(out, &unknown(&c.login.as_ref().unwrap().0), padding),
            'd' if port => pad(out, &unknown(&c.login.as_ref().unwrap().1), padding),
            'a' | 'u' | 'd' | 'i' | 'h' | 'r' if !(port || c.remote.is_some()) && padding != 0 => {
                spaces(out, padding)
            }
            'b' => pad(out, c.backend, padding),
            'c' => pad(out, &session_id(c), padding),
            'p' => pad(out, &c.pid.to_string(), padding),
            // no parallel workers
            'P' => spaces(out, padding),
            'l' => pad(out, &c.lines[0].to_string(), padding),
            'm' => pad(out, &timestamp(cfg.tz.as_deref(), secs, Some(ms)), padding),
            't' => pad(out, &timestamp(cfg.tz.as_deref(), secs, None), padding),
            'n' => pad(out, &format!("{secs}.{ms:03}"), padding),
            's' => pad(out, &timestamp(cfg.tz.as_deref(), c.start, None), padding),
            'i' if port => pad(out, &c.ps, padding),
            'L' => pad(out, if port { "[local]" } else { "[none]" }, padding),
            'r' if c.remote.is_some() => {
                let (h, p) = c.remote.as_ref().unwrap();
                let s = if p.is_empty() {
                    h.clone()
                } else {
                    format!("{h}({p})")
                };
                pad(out, &s, padding)
            }
            'h' if c.remote.is_some() => pad(out, &c.remote.as_ref().unwrap().0, padding),
            'q' => {
                if !port {
                    return;
                }
            }
            'v' => match c.vxid {
                Some((p, l)) => pad(out, &format!("{p}/{l}"), padding),
                None if padding != 0 => spaces(out, padding),
                None => {}
            },
            'x' => pad(out, &c.xid.to_string(), padding),
            'e' => pad(out, sqlstate, padding),
            // no query ids
            'Q' => pad(out, "0", padding),
            _ => {}
        }
        i += 1;
    }
}

/// elog.c `append_with_tabs`.
fn tabs(s: &str) -> String {
    s.replace('\n', "\n\t")
}

fn csv(out: &mut String, s: Option<&str>) {
    if let Some(s) = s {
        out.push('"');
        out.push_str(&s.replace('"', "\"\""));
        out.push('"');
    }
}

fn json_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '\u{8}' => o.push_str("\\b"),
            '\u{c}' => o.push_str("\\f"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// The parts of an error the log shows.
struct Fields {
    sev: &'static str,
    state: String,
    message: String,
    detail: Option<String>,
    hint: Option<String>,
    internal_query: Option<String>,
    internal_pos: u32,
    context: Option<String>,
    cursor_pos: u32,
}

fn fields(e: &PgError) -> Fields {
    Fields {
        sev: e.severity.name(),
        state: e.code.as_str().to_string(),
        message: e.message.render(),
        detail: e.detail.as_ref().map(|m| m.render()),
        hint: e.hint.as_ref().map(|m| m.render()),
        internal_query: e.internal_query.clone(),
        internal_pos: e.internal_position.unwrap_or(0),
        context: e.context.as_ref().map(|m| m.render()),
        cursor_pos: e.position.unwrap_or(0),
    }
}

/// Whether the statement is logged with the message (`check_log_of_query`).
fn log_of_query(e: &PgError, c: &Ctx, cfg: &Cfg) -> bool {
    let min = c.min_error_statement.unwrap_or(cfg.min_error_statement);
    !c.hide && is_log_level_output(e.severity, min) && c.query.is_some()
}

fn format_stderr(cfg: &Cfg, c: &mut Ctx, e: &PgError, f: &Fields, t: (i64, i64)) -> String {
    let verbosity = c.verbosity.unwrap_or(cfg.verbosity);
    let prefix =
        |out: &mut String, c: &mut Ctx| status_format(out, &cfg.prefix, cfg, c, &f.state, t);
    let mut out = String::new();
    prefix(&mut out, c);
    out += &format!("{}:  ", f.sev);
    if verbosity >= VERBOSE {
        out += &format!("{}: ", f.state);
    }
    out += &tabs(&f.message);
    if f.cursor_pos > 0 {
        out += &format!(" at character {}", f.cursor_pos);
    } else if f.internal_pos > 0 {
        out += &format!(" at character {}", f.internal_pos);
    }
    out.push('\n');
    if verbosity >= DEFAULT {
        for (label, m) in [
            ("DETAIL", &f.detail),
            ("HINT", &f.hint),
            ("QUERY", &f.internal_query),
            ("CONTEXT", &f.context),
        ] {
            if let Some(m) = m {
                prefix(&mut out, c);
                out += &format!("{label}:  {}\n", tabs(m));
            }
        }
    }
    if log_of_query(e, c, cfg) {
        prefix(&mut out, c);
        out += &format!("STATEMENT:  {}\n", tabs(c.query.as_deref().unwrap_or("")));
    }
    out
}

/// csvlog.c `write_csvlog`.
fn format_csv(cfg: &Cfg, c: &mut Ctx, e: &PgError, f: &Fields, (secs, ms): (i64, i64)) -> String {
    c.lines[1] += 1;
    let verbosity = c.verbosity.unwrap_or(cfg.verbosity);
    let mut o = String::new();
    o += &timestamp(cfg.tz.as_deref(), secs, Some(ms));
    o.push(',');
    csv(&mut o, c.login.as_ref().map(|l| l.0.as_str()));
    o.push(',');
    csv(&mut o, c.login.as_ref().map(|l| l.1.as_str()));
    o += &format!(",{},", c.pid);
    if let Some((h, p)) = &c.remote {
        o.push('"');
        o += h;
        if !p.is_empty() {
            o += &format!(":{p}");
        }
        o.push('"');
    }
    o += &format!(",{},{},", session_id(c), c.lines[1]);
    if c.login.is_some() {
        csv(&mut o, Some(&c.ps));
    }
    o.push(',');
    o += &timestamp(cfg.tz.as_deref(), c.start, None);
    o.push(',');
    if let Some((p, l)) = c.vxid {
        o += &format!("{p}/{l}");
    }
    o += &format!(",{},{},{},", c.xid, f.sev, f.state);
    csv(&mut o, Some(&f.message));
    o.push(',');
    csv(&mut o, f.detail.as_deref());
    o.push(',');
    csv(&mut o, f.hint.as_deref());
    o.push(',');
    csv(&mut o, f.internal_query.as_deref());
    o.push(',');
    if f.internal_pos > 0 && f.internal_query.is_some() {
        o += &f.internal_pos.to_string();
    }
    o.push(',');
    csv(&mut o, f.context.as_deref());
    o.push(',');
    let stmt = log_of_query(e, c, cfg);
    if stmt {
        csv(&mut o, c.query.as_deref());
    }
    o.push(',');
    if stmt && f.cursor_pos > 0 {
        o += &f.cursor_pos.to_string();
    }
    o.push(',');
    if verbosity >= VERBOSE {
        // no source locations
        csv(&mut o, Some(""));
    }
    o.push(',');
    csv(&mut o, Some(&c.app));
    o.push(',');
    csv(&mut o, Some(c.backend));
    o += ",,0\n";
    o
}

/// jsonlog.c `write_jsonlog`.
fn format_json(cfg: &Cfg, c: &mut Ctx, e: &PgError, f: &Fields, (secs, ms): (i64, i64)) -> String {
    c.lines[2] += 1;
    let mut o = String::from("{");
    let kv = |o: &mut String, k: &str, v: Option<&str>| {
        if let Some(v) = v {
            o.push_str(&format!(",\"{k}\":{}", json_escape(v)));
        }
    };
    o += &format!(
        "\"timestamp\":{}",
        json_escape(&timestamp(cfg.tz.as_deref(), secs, Some(ms)))
    );
    kv(&mut o, "user", c.login.as_ref().map(|l| l.0.as_str()));
    kv(&mut o, "dbname", c.login.as_ref().map(|l| l.1.as_str()));
    o += &format!(",\"pid\":{}", c.pid);
    if let Some((h, p)) = &c.remote {
        kv(&mut o, "remote_host", Some(h));
        if !p.is_empty() {
            o += &format!(",\"remote_port\":{p}");
        }
    }
    kv(&mut o, "session_id", Some(&session_id(c)));
    o += &format!(",\"line_num\":{}", c.lines[2]);
    if c.login.is_some() {
        kv(&mut o, "ps", Some(&c.ps));
    }
    kv(
        &mut o,
        "session_start",
        Some(&timestamp(cfg.tz.as_deref(), c.start, None)),
    );
    if let Some((p, l)) = c.vxid {
        kv(&mut o, "vxid", Some(&format!("{p}/{l}")));
    }
    o += &format!(",\"txid\":{}", c.xid);
    kv(&mut o, "error_severity", Some(f.sev));
    kv(&mut o, "state_code", Some(&f.state));
    kv(&mut o, "message", Some(&f.message));
    kv(&mut o, "detail", f.detail.as_deref());
    kv(&mut o, "hint", f.hint.as_deref());
    kv(&mut o, "internal_query", f.internal_query.as_deref());
    if f.internal_pos > 0 && f.internal_query.is_some() {
        o += &format!(",\"internal_position\":{}", f.internal_pos);
    }
    kv(&mut o, "context", f.context.as_deref());
    if log_of_query(e, c, cfg) {
        kv(&mut o, "statement", c.query.as_deref());
        if f.cursor_pos > 0 {
            o += &format!(",\"cursor_position\":{}", f.cursor_pos);
        }
    }
    if !c.app.is_empty() {
        kv(&mut o, "application_name", Some(&c.app.clone()));
    }
    kv(&mut o, "backend_type", Some(c.backend));
    o += ",\"query_id\":0}\n";
    o
}

/// `EmitErrorReport`'s server log half: `e` goes to the log if its severity
/// reaches `log_min_messages`.
impl Log {
    pub fn log(&self, e: &PgError) {
        let l = &*self.logger;
        let Some(cfg) = l.cfg.read().unwrap_or_else(|x| x.into_inner()).clone() else {
            // before the configuration is read: no prefix, like Log_line_prefix NULL
            let _ = write_stderr(&plain(e));
            return;
        };
        {
            let mut c = self.ctx.borrow_mut();
            let min = match &c.min_messages {
                Some(m) => min_for(m, c.backend),
                None => min_for(&cfg.min_messages, c.backend),
            };
            if !is_log_level_output(e.severity, min) {
                return;
            }
            let t = now();
            let f = fields(e);
            let tx = l.tx.lock().unwrap().clone();
            // csvlog and jsonlog need the collector; else they fall back to stderr
            let mut dest = cfg.dest;
            let mut to_stderr = dest & DEST_STDERR != 0;
            if tx.is_none() && dest & (DEST_CSV | DEST_JSON) != 0 {
                to_stderr = true;
                dest &= DEST_STDERR;
            }
            if dest == 0 {
                to_stderr = true;
            }
            if dest & DEST_CSV != 0 {
                let s = format_csv(&cfg, &mut c, e, &f, t);
                if let Some(tx) = &tx {
                    let _ = tx.send(Cmd::Write(DEST_CSV, s.into_bytes()));
                }
            }
            if dest & DEST_JSON != 0 {
                let s = format_json(&cfg, &mut c, e, &f, t);
                if let Some(tx) = &tx {
                    let _ = tx.send(Cmd::Write(DEST_JSON, s.into_bytes()));
                }
            }
            if to_stderr {
                let s = format_stderr(&cfg, &mut c, e, &f, t);
                match &tx {
                    Some(tx) => {
                        let _ = tx.send(Cmd::Write(DEST_STDERR, s.into_bytes()));
                    }
                    None => {
                        let _ = write_stderr(&s);
                    }
                }
            }
        }
    }
}

/// A message before any configuration: severity, message, DETAIL, HINT, CONTEXT.
fn plain(e: &PgError) -> String {
    let f = fields(e);
    let mut out = format!("{}:  {}\n", f.sev, tabs(&f.message));
    for (label, m) in [
        ("DETAIL", &f.detail),
        ("HINT", &f.hint),
        ("CONTEXT", &f.context),
    ] {
        if let Some(m) = m {
            out += &format!("{label}:  {}\n", tabs(m));
        }
    }
    out
}

fn write_stderr(s: &str) -> std::io::Result<()> {
    std::io::stderr().lock().write_all(s.as_bytes())
}

// ------------------------------------------------------------- strftime

/// `pg_strftime` for the conversions log_filename uses.
pub fn strftime(fmt: &str, secs: i64, tz: Option<&Tz>) -> String {
    let tm = tz
        .and_then(|z| z.localtime(secs))
        .or_else(|| types::datetime::tz::gmtime(secs));
    let Some(t) = tm else { return fmt.to_string() };
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let year = t.year + 1900;
    let h12 = if t.hour % 12 == 0 { 12 } else { t.hour % 12 };
    let mut o = String::new();
    let mut it = fmt.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            o.push(c);
            continue;
        }
        let Some(mut s) = it.next() else { break };
        // E and O modifiers
        if matches!(s, 'E' | 'O') {
            let Some(n) = it.next() else { break };
            s = n;
        }
        match s {
            'a' => o += &DAYS[t.wday as usize % 7][..3],
            'A' => o += DAYS[t.wday as usize % 7],
            'b' | 'h' => o += &MONS[t.mon as usize % 12][..3],
            'B' => o += MONS[t.mon as usize % 12],
            'C' => o += &format!("{:02}", year / 100),
            'd' => o += &format!("{:02}", t.mday),
            'D' => o += &format!("{:02}/{:02}/{:02}", t.mon + 1, t.mday, year % 100),
            'e' => o += &format!("{:2}", t.mday),
            'F' => o += &format!("{year}-{:02}-{:02}", t.mon + 1, t.mday),
            'H' => o += &format!("{:02}", t.hour),
            'I' => o += &format!("{h12:02}"),
            'j' => o += &format!("{:03}", t.yday + 1),
            'k' => o += &format!("{:2}", t.hour),
            'l' => o += &format!("{h12:2}"),
            'm' => o += &format!("{:02}", t.mon + 1),
            'M' => o += &format!("{:02}", t.min),
            'n' => o.push('\n'),
            'p' => o += if t.hour >= 12 { "PM" } else { "AM" },
            'R' => o += &format!("{:02}:{:02}", t.hour, t.min),
            'S' => o += &format!("{:02}", t.sec),
            't' => o.push('\t'),
            'T' | 'X' => o += &format!("{:02}:{:02}:{:02}", t.hour, t.min, t.sec),
            'u' => o += &(if t.wday == 0 { 7 } else { t.wday }).to_string(),
            'w' => o += &t.wday.to_string(),
            'y' => o += &format!("{:02}", year % 100),
            'Y' => o += &year.to_string(),
            'z' => {
                let (sign, g) = if t.gmtoff < 0 {
                    ('-', -t.gmtoff)
                } else {
                    ('+', t.gmtoff)
                };
                o += &format!("{sign}{:02}{:02}", g / 3600, g / 60 % 60);
            }
            'Z' => o += t.zone.as_deref().unwrap_or(""),
            '%' => o.push('%'),
            'c' => o += &strftime("%a %b %e %H:%M:%S %Y", secs, tz),
            'x' => o += &strftime("%m/%d/%y", secs, tz),
            'r' => o += &strftime("%I:%M:%S %p", secs, tz),
            'v' => o += &strftime("%e-%b-%Y", secs, tz),
            // strftime.c: an unknown conversion is copied without the '%'
            c => o.push(c),
        }
    }
    o
}

// ------------------------------------------------------------- collector

struct Out {
    file: Option<File>,
    name: Option<String>,
    size: u64,
}

struct Collector {
    logger: Arc<Logger>,
    cfg: FileCfg,
    data_dir: PathBuf,
    out: [Out; 3],
    next_rotation: Option<i64>,
    disabled: bool,
}

const DESTS: [u8; 3] = [DEST_STDERR, DEST_CSV, DEST_JSON];

impl Collector {
    /// Opens the log files (syslogger.c SysLogger_Start).
    fn start(logger: Arc<Logger>, cfg: FileCfg, data_dir: &Path) -> Result<Collector, PgError> {
        let out = || Out {
            file: None,
            name: None,
            size: 0,
        };
        let mut c = Collector {
            logger,
            cfg,
            data_dir: data_dir.to_path_buf(),
            out: [out(), out(), out()],
            next_rotation: None,
            disabled: false,
        };
        if let Err(e) = std::fs::create_dir_all(c.dir()) {
            let (code, m) = storage::smgr::file_error(&e);
            return Err(PgError::new(
                Severity::Fatal,
                code,
                "could not create log directory \"%s\": %m",
                errors::args![c.cfg.dir.clone(), m],
            ));
        }
        if !c.rotate(false, 0b111) {
            return Err(errors::report!(
                Fatal,
                errors::sqlstate::SUCCESSFUL_COMPLETION,
                "could not open log file"
            ));
        }
        Ok(c)
    }

    fn dir(&self) -> PathBuf {
        self.data_dir.join(&self.cfg.dir)
    }

    fn run(mut self, rx: Receiver<Cmd>) {
        loop {
            let timeout = match self.next_rotation {
                Some(t) if !self.disabled => Duration::from_secs((t - now().0).max(0) as u64),
                _ => Duration::from_secs(3600),
            };
            match rx.recv_timeout(timeout) {
                Ok(Cmd::Write(d, bytes)) => {
                    let i = DESTS.iter().position(|x| *x == d).unwrap_or(0);
                    self.write(i, &bytes);
                }
                Ok(Cmd::Rotate) => {
                    self.rotate(false, 0b111);
                }
                Ok(Cmd::Reconfig(cfg)) => {
                    let changed = cfg.age_min != self.cfg.age_min;
                    self.cfg = cfg;
                    // SIGHUP re-enables rotation and rereads the settings
                    self.disabled = false;
                    if changed || self.next_rotation.is_none() {
                        self.set_next_rotation();
                    }
                    // the file name or destinations may have changed
                    self.rotate(false, 0b111);
                }
                Ok(Cmd::Flush(a)) => {
                    let _ = a.send(());
                }
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(t) = self.next_rotation
                        && !self.disabled
                        && now().0 >= t
                    {
                        self.rotate(true, 0b111);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn write(&mut self, i: usize, bytes: &[u8]) {
        let o = &mut self.out[i];
        let Some(f) = o.file.as_mut() else { return };
        if f.write_all(bytes).is_err() {
            return;
        }
        o.size += bytes.len() as u64;
        // size-based rotation
        if self.cfg.size_kb > 0 && !self.disabled && o.size >= self.cfg.size_kb as u64 * 1024 {
            self.rotate(false, 1 << i);
        }
        // time-based rotation, once a message is late for it
        if let Some(t) = self.next_rotation
            && !self.disabled
            && now().0 >= t
        {
            self.rotate(true, 0b111);
        }
    }

    /// syslogger.c `logfile_getname`.
    fn name(&self, secs: i64, suffix: Option<&str>) -> String {
        let mut n = format!(
            "{}/{}",
            self.cfg.dir,
            strftime(&self.cfg.filename, secs, self.cfg.tz.as_deref())
        );
        if let Some(s) = suffix {
            if n.len() > 4 && n.ends_with(".log") {
                n.truncate(n.len() - 4);
            }
            n += s;
        }
        n
    }

    /// `logfile_rotate`: `which` is a bit per destination (size-based
    /// rotations name one); a time-based one takes all.
    fn rotate(&mut self, time_based: bool, which: u8) -> bool {
        let fntime = if time_based {
            self.next_rotation.unwrap_or_else(|| now().0)
        } else {
            now().0
        };
        for (i, d) in DESTS.iter().enumerate() {
            let o = &mut self.out[i];
            if self.cfg.dest & d == 0 && *d != DEST_STDERR {
                o.file = None;
                o.name = None;
                continue;
            }
            if which & (1 << i) == 0 {
                continue;
            }
            let suffix = [None, Some(".csv"), Some(".json")][i];
            let name = self.name(fntime, suffix);
            let o = &mut self.out[i];
            let truncate =
                self.cfg.truncate && time_based && o.name.as_ref().is_some_and(|n| *n != name);
            let mut opts = std::fs::OpenOptions::new();
            if truncate {
                opts.write(true).create(true).truncate(true);
            } else {
                opts.append(true).create(true);
            }
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(self.cfg.mode);
            }
            match opts.open(self.data_dir.join(&name)) {
                Ok(f) => {
                    o.size = f.metadata().map_or(0, |m| m.len());
                    o.file = Some(f);
                    o.name = Some(name);
                }
                Err(e) => {
                    let (code, m) = storage::smgr::file_error(&e);
                    // syslogger.c logfile_open
                    Log::new(self.logger.clone(), "logger").log(&PgError::new(
                        Severity::Log,
                        code,
                        "could not open log file \"%s\": %m",
                        errors::args![name, m],
                    ));
                    self.disabled = true;
                    Log::new(self.logger.clone(), "logger").log(&errors::report!(
                        Log,
                        errors::sqlstate::SUCCESSFUL_COMPLETION,
                        "disabling automatic rotation (use SIGHUP to re-enable)"
                    ));
                    return false;
                }
            }
        }
        self.update_metainfo();
        self.set_next_rotation();
        true
    }

    /// `set_next_rotation_time`.
    fn set_next_rotation(&mut self) {
        if self.cfg.age_min <= 0 {
            self.next_rotation = None;
            return;
        }
        let interval = i64::from(self.cfg.age_min) * 60;
        let n = now().0;
        let off = self
            .cfg
            .tz
            .as_deref()
            .and_then(|z| z.localtime(n))
            .map_or(0, |t| t.gmtoff);
        let mut t = n + off;
        t -= t % interval;
        t += interval;
        self.next_rotation = Some(t - off);
    }

    /// `update_metainfo_datafile`: current_logfiles.
    fn update_metainfo(&mut self) {
        let path = self.data_dir.join("current_logfiles");
        if self.cfg.dest == 0 {
            let _ = std::fs::remove_file(&path);
            return;
        }
        let mut s = String::new();
        for (i, (label, d)) in [
            ("stderr", DEST_STDERR),
            ("csvlog", DEST_CSV),
            ("jsonlog", DEST_JSON),
        ]
        .iter()
        .enumerate()
        {
            if let (Some(n), true) = (&self.out[i].name, self.cfg.dest & d != 0) {
                s += &format!("{label} {n}\n");
            }
        }
        let tmp = self.data_dir.join("current_logfiles.tmp");
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strftime_name() {
        assert_eq!(
            strftime("postgresql-%Y-%m-%d_%H%M%S.log", 0, None),
            "postgresql-1970-01-01_000000.log"
        );
    }

    #[test]
    fn log_levels() {
        assert!(is_log_level_output(Severity::Log, Severity::Warning));
        assert!(!is_log_level_output(Severity::Notice, Severity::Warning));
        assert!(is_log_level_output(Severity::Fatal, Severity::Log));
        assert_eq!(
            min_for("warning, autovacuum:debug1", "autovacuum worker"),
            Severity::Debug1
        );
    }
}
