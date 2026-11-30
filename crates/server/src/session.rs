//! One client connection: startup handshake, then the command loop.
//!
//! Startup matches `src/backend/tcop/backend_startup.c` (`ProcessSSLStartup`,
//! `ProcessStartupPacket`), `libpq/auth.c` (trust only) and `InitPostgres`;
//! the loop matches `src/backend/tcop/postgres.c` `PostgresMain`.

use crate::{Flags, Handle, Shared};
use errors::{PgError, Severity, report, sqlstate};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use wire::{
    Authentication, BackendMessage as B, FrontendMessage as F, PROTOCOL_3_2, PROTOCOL_LATEST,
    Startup, TransactionStatus,
};

/// Who may set a parameter (a subset of upstream's `GucContext`).
#[derive(Clone, Copy, PartialEq)]
pub enum Ctx {
    /// PGC_INTERNAL: nobody.
    Internal,
    /// PGC_POSTMASTER: only the server command line.
    Postmaster,
    /// Anyone (PGC_USERSET and friends).
    User,
}

/// The parameters we know so far, with boot values for a UTF8 database
/// (`guc_parameters.dat`). The first [`REPORTED`] entries are the GUC_REPORT
/// ones, in the order stock Postgres 20 sends them at startup (its GUC hash
/// order, checked against a stock server).
pub const GUCS: &[(&str, &str, Ctx)] = &[
    ("IntervalStyle", "postgres", Ctx::User),
    ("search_path", "\"$user\", public", Ctx::User),
    ("is_superuser", "on", Ctx::Internal),
    ("standard_conforming_strings", "on", Ctx::User),
    ("session_authorization", "", Ctx::User),
    ("client_encoding", "UTF8", Ctx::User),
    ("server_version", env!("PG_VERSION"), Ctx::Internal),
    ("server_encoding", "UTF8", Ctx::Internal),
    ("in_hot_standby", "off", Ctx::Internal),
    ("integer_datetimes", "on", Ctx::Internal),
    // Boot value. initdb writes the host's zone into postgresql.conf, which
    // we don't read yet: pass `-c TimeZone=...` to match a stock cluster.
    ("TimeZone", "GMT", Ctx::User),
    ("application_name", "", Ctx::User),
    ("default_transaction_read_only", "off", Ctx::User),
    ("scram_iterations", "4096", Ctx::User),
    ("DateStyle", "ISO, MDY", Ctx::User),
    // Not reported.
    ("port", "5432", Ctx::Postmaster),
    ("listen_addresses", "localhost", Ctx::Postmaster),
    ("unix_socket_directories", "/tmp", Ctx::Postmaster),
];
pub const REPORTED: usize = 15;

/// GUC values by lower-cased name: (name as spelled in [`GUCS`], value).
pub type Gucs = HashMap<String, (String, String)>;

pub fn boot_gucs() -> Gucs {
    GUCS.iter()
        .map(|&(n, v, _)| (n.to_ascii_lowercase(), (n.into(), v.into())))
        .collect()
}

/// Sets a parameter (guc.c `set_config_with_handle`, value checks aside).
/// `client`: from a startup packet rather than the server command line.
pub fn set_guc(gucs: &mut Gucs, name: &str, value: &str, client: bool) -> Result<(), PgError> {
    let known = GUCS.iter().find(|g| g.0.eq_ignore_ascii_case(name));
    match known.map(|g| g.2) {
        Some(Ctx::Internal) => {
            return Err(report!(
                Fatal,
                sqlstate::CANT_CHANGE_RUNTIME_PARAM,
                "parameter \"%s\" cannot be changed",
                name
            ));
        }
        Some(Ctx::Postmaster) if client => {
            return Err(report!(
                Fatal,
                sqlstate::CANT_CHANGE_RUNTIME_PARAM,
                "parameter \"%s\" cannot be changed without restarting the server",
                name
            ));
        }
        _ => {}
    }
    // ponytail: unknown names and bad values are accepted (upstream:
    // "unrecognized configuration parameter", check hooks that canonicalize
    // e.g. DateStyle). The real GUC table comes with SET/SHOW (P1-8).
    let canon = known.map_or(name, |g| g.0);
    gucs.insert(name.to_ascii_lowercase(), (canon.into(), value.into()));
    Ok(())
}

/// Per-connection state.
#[allow(dead_code)] // user and database are for the query glue (P1-8)
pub struct Session {
    pub pid: i32,
    pub user: String,
    pub database: String,
    pub gucs: Gucs,
    /// Set by a cancel request; whoever runs a query checks it.
    pub flags: Arc<Flags>,
}

impl Session {
    pub fn guc(&self, name: &str) -> &str {
        self.gucs
            .get(&name.to_ascii_lowercase())
            .map_or("", |(_, v)| v)
    }
}

struct Conn<S> {
    r: BufReader<S>,
    out: Vec<u8>,
    /// `FrontendProtocol`: decides the error format and cancel key length.
    proto: u32,
}

impl<S: Read + Write> Conn<S> {
    fn send(&mut self, m: B) {
        m.encode(&mut self.out);
    }
    fn flush(&mut self) -> io::Result<()> {
        let w = self.r.get_mut();
        w.write_all(&self.out)?;
        self.out.clear();
        w.flush()
    }
    /// Sends an error or notice right away, like elog.c does.
    fn report(&mut self, e: &PgError) -> io::Result<()> {
        if e.severity >= Severity::Fatal {
            log(e);
        }
        if self.proto >> 16 < 3 {
            wire::encode_error_v2(e, &mut self.out);
        } else {
            self.send(B::from_error(e));
        }
        self.flush()
    }
}

pub fn log(e: &PgError) {
    // ponytail: plain stderr, English, no log_line_prefix; a real logger later.
    eprintln!("{e}");
}

/// Serves one connection until it ends. `wake` unblocks a pending read.
pub fn serve<S: Read + Write>(stream: S, wake: Box<dyn Fn() + Send + Sync>, shared: &Shared) {
    let mut c = Conn {
        r: BufReader::new(stream),
        out: Vec::new(),
        proto: PROTOCOL_LATEST,
    };
    let Some((version, params)) = startup(&mut c, shared) else {
        return;
    };
    let _ = run(&mut c, version, params, wake, shared);
}

/// Reads the startup packet. `None`: the connection is done (cancel
/// request, refusal, or error already reported).
fn startup<S: Read + Write>(c: &mut Conn<S>, shared: &Shared) -> Option<(u32, wire::Params)> {
    // ProcessSSLStartup: a TLS ClientHello (direct SSL) starts with 0x16.
    // We have no TLS, so drop it without a word, as a build without SSL does.
    match c.r.fill_buf() {
        Ok(b) if b.first().is_some_and(|&b| b != 0x16) => {}
        _ => return None,
    }
    let (mut ssl_done, mut gss_done) = (false, false);
    loop {
        let pkt = match wire::read_startup(&mut c.r) {
            Ok(p) => p,
            Err(e) => {
                fail(c, e);
                return None;
            }
        };
        let (version, params) = match pkt {
            Startup::Cancel { pid, key } => {
                cancel(shared, pid, &key);
                return None;
            }
            // Refuse encryption; the client may go on unencrypted.
            Startup::SslRequest if !ssl_done => {
                ssl_done = true;
                c.out.push(b'N');
                c.flush().ok()?;
                continue;
            }
            Startup::GssEncRequest if !gss_done => {
                gss_done = true;
                c.out.push(b'N');
                c.flush().ok()?;
                continue;
            }
            // A repeated request is read as a bogus protocol version.
            Startup::SslRequest => (wire::NEGOTIATE_SSL_CODE, vec![]),
            Startup::GssEncRequest => (wire::NEGOTIATE_GSS_CODE, vec![]),
            Startup::Message { version, params } => (version, params),
        };
        c.proto = version.min(PROTOCOL_LATEST);
        if let Err(e) = wire::check_protocol_version(version) {
            let _ = c.report(&e);
            return None;
        }
        return Some((version, params));
    }
}

fn fail<S: Read + Write>(c: &mut Conn<S>, e: wire::Error) {
    match e {
        wire::Error::Comm(e) => log(&e),
        wire::Error::Report(e) => {
            let _ = c.report(&e);
        }
        wire::Error::Eof | wire::Error::Io(_) => {}
    }
}

/// procsignal.c `SendCancelRequest`: the key must match in full.
fn cancel(shared: &Shared, pid: i32, key: &[u8]) {
    let sessions = shared.sessions.lock().unwrap();
    match sessions.get(&pid) {
        // Constant time, like upstream's timingsafe_bcmp.
        Some(h)
            if h.key.len() == key.len()
                && h.key.iter().zip(key).fold(0, |a, (x, y)| a | (x ^ y)) == 0 =>
        {
            h.flags.cancel.store(true, Ordering::SeqCst);
        }
        Some(_) => log(&report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "wrong key in cancel request for process %d",
            pid
        )),
        None => log(&report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "PID %d in cancel request did not match any process",
            pid
        )),
    }
}

/// Removes the session from the shared map however its thread ends.
struct Registered<'a>(&'a Shared, i32);

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        self.0.sessions.lock().unwrap().remove(&self.1);
    }
}

fn run<S: Read + Write>(
    c: &mut Conn<S>,
    version: u32,
    params: wire::Params,
    wake: Box<dyn Fn() + Send + Sync>,
    shared: &Shared,
) -> io::Result<()> {
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    let (mut user, mut database) = (String::new(), String::new());
    let mut options = Vec::new();
    let mut unrecognized = Vec::new();
    for (k, v) in params {
        match &k[..] {
            b"user" => user = text(&v),
            b"database" => database = text(&v),
            // ponytail: no walsender, no `options` (backend switches) yet.
            b"replication" | b"options" => {}
            k if k.starts_with(b"_pq_.") => unrecognized.push(k.to_vec()),
            _ => options.push((text(&k), text(&v))),
        }
    }
    // No `_pq_` options are defined yet, so all of them are unrecognized.
    if version & 0xffff > PROTOCOL_LATEST & 0xffff || !unrecognized.is_empty() {
        c.send(B::NegotiateProtocolVersion {
            newest_minor: c.proto, // upstream sends the whole version word
            unrecognized,
        });
    }
    if user.is_empty() {
        return c.report(&report!(
            Fatal,
            sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
            "no PostgreSQL user name specified in startup packet"
        ));
    }
    if database.is_empty() {
        database = user.clone();
    }
    truncate_name(&mut user);
    truncate_name(&mut database);

    // ponytail: trust for everyone, every role is a superuser and every
    // database exists, until there's a catalog and pg_hba.conf.
    c.send(B::Authentication(Authentication::Ok));

    let mut gucs = shared.gucs.clone();
    gucs.insert(
        "session_authorization".into(),
        ("session_authorization".into(), user.clone()),
    );
    for (k, v) in &options {
        if let Err(e) = set_guc(&mut gucs, k, v, true) {
            return c.report(&e);
        }
    }
    let flags = Arc::new(Flags::default());
    let sess = Session {
        pid: shared.next_pid.fetch_add(1, Ordering::SeqCst),
        user,
        database,
        gucs,
        flags: flags.clone(),
    };
    // 4-byte key before protocol 3.2; 3.2 servers send 32 bytes.
    let key = random_bytes(if c.proto >= PROTOCOL_3_2 { 32 } else { 4 })?;
    shared.sessions.lock().unwrap().insert(
        sess.pid,
        Handle {
            key: key.clone(),
            flags,
            wake,
        },
    );
    let _registered = Registered(shared, sess.pid);

    for &(name, ..) in &GUCS[..REPORTED] {
        c.send(B::ParameterStatus {
            name: name.into(),
            value: sess.guc(name).into(),
        });
    }
    c.send(B::BackendKeyData { pid: sess.pid, key });
    command_loop(c, &sess)
}

/// NAMEDATALEN - 1 bytes, as upstream truncates user and database names.
fn truncate_name(s: &mut String) {
    let mut n = s.len().min(63);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    s.truncate(n);
}

fn random_bytes(n: usize) -> io::Result<Vec<u8>> {
    // ponytail: Unix only; WASM needs another source.
    let mut b = vec![0; n];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}

/// The not-implemented-yet answer to every query.
fn not_implemented() -> PgError {
    // Our own msgid: nothing upstream says this.
    report!(
        Error,
        sqlstate::FEATURE_NOT_SUPPORTED,
        "query execution is not implemented yet"
    )
}

/// `PostgresMain`'s loop.
fn command_loop<S: Read + Write>(c: &mut Conn<S>, sess: &Session) -> io::Result<()> {
    let mut send_ready = true;
    // After an error in an extended-protocol message, skip until Sync.
    let mut ignore_till_sync = false;
    loop {
        if send_ready {
            c.send(B::ReadyForQuery(TransactionStatus::Idle));
            c.flush()?;
            send_ready = false;
        }
        // The type byte decides whether an error starts skip-till-Sync.
        let tag = match c.r.fill_buf() {
            Ok(b) => b.first().copied(),
            Err(_) => None,
        };
        let extended = matches!(tag, Some(b'P' | b'B' | b'C' | b'D' | b'E' | b'H'));
        let msg = match wire::read_frontend(&mut c.r) {
            Ok(m) => m,
            Err(wire::Error::Report(e)) if e.severity < Severity::Fatal => {
                if !ignore_till_sync {
                    c.report(&e)?;
                    if extended {
                        ignore_till_sync = true;
                    } else {
                        send_ready = true;
                    }
                }
                continue;
            }
            Err(e) => {
                if sess.flags.terminate.load(Ordering::SeqCst) {
                    return c.report(&report!(
                        Fatal,
                        sqlstate::ADMIN_SHUTDOWN,
                        "terminating connection due to administrator command"
                    ));
                }
                fail(c, e);
                return Ok(());
            }
        };
        if ignore_till_sync && !matches!(msg, F::Sync | F::Terminate) {
            continue;
        }
        match msg {
            F::Query(q) => {
                sess.flags.cancel.store(false, Ordering::SeqCst);
                // ponytail: comment-only strings are empty too; the parser
                // decides that once it exists (P1-8).
                if q.iter().all(|b| b.is_ascii_whitespace() || *b == b';') {
                    c.send(B::EmptyQueryResponse);
                } else {
                    c.report(&not_implemented())?;
                }
                send_ready = true;
            }
            F::FunctionCall { .. } => {
                c.report(&not_implemented())?;
                send_ready = true;
            }
            F::Parse { .. } | F::Bind { .. } | F::Describe(..) | F::Execute { .. } => {
                c.report(&not_implemented())?;
                ignore_till_sync = true;
            }
            // Closing something that doesn't exist is not an error.
            F::Close(..) => c.send(B::CloseComplete),
            F::Flush => c.flush()?,
            F::Sync => {
                ignore_till_sync = false;
                send_ready = true;
            }
            F::Terminate => return Ok(()),
            // Leftovers from a failed COPY: ignored, per protocol.
            F::CopyData(_) | F::CopyDone | F::CopyFail(_) => {}
            F::AuthResponse(_) => {
                return c.report(&report!(
                    Fatal,
                    sqlstate::PROTOCOL_VIOLATION,
                    "invalid frontend message type %d",
                    b'p'
                ));
            }
        }
    }
}
