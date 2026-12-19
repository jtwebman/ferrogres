//! One client connection: startup handshake, then the command loop.
//!
//! Startup matches `src/backend/tcop/backend_startup.c` (`ProcessSSLStartup`,
//! `ProcessStartupPacket`), authentication (auth.rs) and `InitPostgres`;
//! the loop matches `src/backend/tcop/postgres.c` `PostgresMain`.

use crate::stmtlog::Kind;
use crate::xact::Xact;
use crate::{Flags, Handle, Shared, tcop};
use catalog::{CatalogSnapshot, SearchPath};
use errors::{PgError, Severity, error, report, sqlstate};
use guc::Guc;
use std::cell::{Cell, RefCell};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use wire::{BackendMessage as B, FrontendMessage as F, PROTOCOL_3_2, PROTOCOL_LATEST, Startup};

/// Per-connection state.
pub struct Session {
    pub pid: i32,
    /// `pg_authid.rolsuper` of the login role.
    pub superuser: bool,
    /// The authenticated (login) user's name.
    pub auth_user: String,
    /// `role` and `session_authorization` as of the last statement's
    /// start, and the catalogs `superuser` was then looked up in
    /// ([`Session::role_in_sync`]).
    pub(crate) role_synced: Option<(String, String, Arc<CatalogSnapshot>)>,
    /// This session's `pg_stat_activity` slot ([`Session::set_backend`]).
    stat_slot: std::cell::OnceCell<Arc<std::sync::Mutex<query::pgstat::Backend>>>,
    pub catalog: Arc<CatalogSnapshot>,
    /// The search path and the (`search_path`, current user) it was
    /// computed for; recomputed when either changes.
    pub search_path: Option<(String, String, SearchPath)>,
    pub guc: Guc,
    /// The settings each statement reads, as of `guc`'s values ([`Session::hot`]).
    pub(crate) hot: RefCell<Option<Rc<tcop::Hot>>>,
    pub xact: Xact,
    /// `xact_started` in postgres.c: a transaction command is open.
    pub xact_started: bool,
    /// The running message's dispatch set the statement start
    /// ([`crate::xact::Xact::stmt_start`]): its first
    /// `start_xact_command` keeps it.
    pub stmt_start_set: bool,
    /// The running utility statement takes no snapshot
    /// (`PlannedStmtRequiresSnapshot` false).
    pub no_snapshot: bool,
    /// The running EXECUTE keeps its snapshot when a lock wait restarts it
    /// (`Some(None)`: none taken yet).
    pub kept_snapshot: Option<Option<storage::Snapshot>>,
    /// What the transaction's lock wait settings were made for: its
    /// [`crate::xact::Xact::serial`], the catalogs, the settings ([`guc::Guc::changes`]).
    pub lock_wait_for: Option<(u64, Arc<catalog::CatalogSnapshot>, u64)>,
    /// Prepared statements by name (the unnamed one under `b""`).
    pub prepared: storage::FastMap<Vec<u8>, tcop::Prepared>,
    pub portals: storage::FastMap<Vec<u8>, tcop::Portal>,
    /// A COPY FROM STDIN stopped at a message that wasn't COPY's: postgres
    /// has read only its type byte, so the connection can't go on
    /// (`pq_is_reading_msg`).
    pub lost_sync: bool,
    /// The protocol portal running a utility statement (DISCARD ALL keeps it).
    pub active_portal: Option<Vec<u8>>,
    /// NOTICEs and WARNINGs not sent yet.
    pub notices: Vec<PgError>,
    /// Set by a cancel request; whoever runs a query checks it.
    pub flags: Arc<Flags>,
    /// The query crate's per-session state (`random()`'s seed, ...).
    pub query: query::Session,
    /// What all sessions share (other sessions, for DROP DATABASE).
    pub shared: Arc<Shared>,
    /// The armed `statement_timeout`.
    pub stmt_timer: Option<crate::timer::Key>,
    /// The client socket's keepalive state (TCP clients only).
    pub ka: Option<Ka>,
    /// The client socket, and the armed `client_connection_check_interval`
    /// poll (set to stop it).
    pub conn_fd: RawFd,
    pub conn_check: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// `transaction_timeout`: the transaction it belongs to
    /// ([`crate::xact::Xact::live`]), its timer (`None`: not armed or
    /// disabled by an error), and the setting as last seen.
    pub xact_timer: (Option<u64>, Rc<Cell<Option<crate::timer::Key>>>, i32),
    /// The date/time settings statements run with, and the settings
    /// ([`guc::Guc::changes`]) they were read for.
    pub(crate) dt: Option<(u64, types::DateTimeConfig)>,
    /// The catalog snapshot `dt`'s database settings (case mapping,
    /// encoding) were read from (weak: its address is not reused).
    pub(crate) dt_catalog: std::sync::Weak<CatalogSnapshot>,
    /// The loaded `timezone_abbreviations` set and its name.
    pub abbrevs: Option<(String, Arc<types::datetime::AbbrevTable>)>,
    /// The `lc_monetary`, `lc_numeric`, `lc_time` values the cached locale data was read for.
    pub locale: Option<([String; 3], Arc<types::locale::Locale>)>,
    /// temp_buffers as last handed to the local buffers.
    pub temp_buffers: i32,
    /// A second handle on the client socket, for notices sent while a
    /// statement blocks (elog.c `send_message_to_frontend` + `pq_flush`).
    pub sock: Option<Rc<RefCell<Box<dyn Write>>>>,
    /// Output a running statement has produced but not sent: what the
    /// socket must get before a notice does.
    pub shadow: Rc<RefCell<Vec<u8>>>,
    /// The config reload ([`Shared::reloads`]) `guc` has seen.
    pub reloads: u64,
    /// The session's server log context (the connection's).
    pub log: crate::elog::Log,
    /// A `replication=database` session's walsender state.
    pub(crate) walsender: Option<Box<crate::walsender::Sender>>,
    /// The session's wait event (its cluster handle's, shown in its
    /// `pg_stat_activity` row).
    pub(crate) wait: storage::wait_event::WaitSlot,
}

impl Session {
    /// `pgstat_report_activity`'s update of this session's slot: kept, so
    /// a statement doesn't take the slot map's lock (shared by all).
    pub(crate) fn set_backend(&self, f: impl FnOnce(&mut query::pgstat::Backend)) {
        let slot = self
            .stat_slot
            .get_or_init(|| self.shared.stats.backend(self.pid));
        f(&mut slot.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// `InitPostgres`' tail, once the login checks passed: the session of
    /// `pid` (proc number `proc`) in the database of `catalog` as `user`,
    /// with no client socket yet. Client backends and autovacuum workers.
    pub fn new(
        shared: &Arc<Shared>,
        (pid, proc): (i32, u32),
        (catalog, dbname): (Arc<CatalogSnapshot>, &str),
        (user, superuser): (&str, bool),
        guc: Guc,
        flags: Arc<Flags>,
    ) -> Session {
        let db = catalog.db.oid;
        let mut query = query::Session::new(pid);
        query.proc_number = proc;
        let f = flags.clone();
        query.set_cancel_check(Arc::new(move || f.cancel.load(Ordering::Relaxed)));
        query
            .auth_role
            .set(catalog.authid_by_name(user).map_or(0, |a| a.oid));
        query.hub = Some(shared.hub.clone());
        query.ext_shared = shared.ext_shared.clone();
        query.stats_hub = Some(shared.stats.clone());
        query.stats.borrow_mut().hub = Some(shared.stats.clone());
        let sh = shared.clone();
        query.signal = Some(Arc::new(move |pid, sig| {
            if sig == query::Sig::Reload {
                let seen = sh.reloads.load(Ordering::SeqCst);
                crate::signals::raise(crate::signals::SIGHUP);
                // Stock's postmaster takes the signal before it forks the
                // next backend; here a new session could start from the old
                // settings, so wait (bounded) for the reload to finish.
                for _ in 0..2000 {
                    if sh.reloads.load(Ordering::SeqCst) != seen {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                return true;
            }
            if sig == query::Sig::RotateLog {
                return sh.logger.rotate();
            }
            if let query::Sig::Kill(signo) = sig {
                // a killed backend: the postmaster's HandleChildCrash
                let found = cfg!(feature = "injection-points")
                    && sh.sessions.lock().unwrap().contains_key(&pid);
                if found {
                    crate::crash_by(&sh, "server process", pid, signo);
                }
                return found;
            }
            let s = sh.sessions.lock().unwrap();
            let Some(h) = s.get(&pid) else {
                // a physical walsender (not a session): SIGTERM ends it
                // ponytail: SIGINT is ignored (it streams, no statement to cancel)
                let cluster = sh.cluster();
                if !cluster.walsnds.list().iter().any(|w| w.pid == pid) {
                    return false;
                }
                if sig == query::Sig::Terminate {
                    cluster.walsnds.update(pid, |w| w.terminate = true);
                    cluster.wal_wakeup().wake();
                }
                return true;
            };
            if sig != query::Sig::Exists {
                if sig == query::Sig::Terminate {
                    h.flags.terminate.store(true, Ordering::SeqCst);
                }
                h.flags.cancel.store(true, Ordering::SeqCst);
                if sig == query::Sig::Terminate {
                    (h.wake)();
                }
            }
            true
        }));
        let sh = shared.clone();
        query.av_scores = Some(Arc::new(move |db, cat| {
            crate::autovacuum::all_scores(&sh, db, cat)
        }));
        query.stats.borrow_mut().db = db;
        let xact_key = Rc::new(Cell::new(None));
        query.xact_end = Some(std::rc::Rc::new(crate::EndHook {
            timer: shared.timer.clone(),
            hub: shared.hub.clone(),
            pid,
            flags: flags.clone(),
            key: xact_key.clone(),
            catalogs: shared.catalogs(),
            db,
            dbname: dbname.into(),
            last: Default::default(),
        }));
        let cluster = Arc::new(shared.cluster().session());
        let _ = flags.io.set(cluster.io.clone());
        let wait = cluster.io.wait.clone();
        let mut sess = Session {
            pid,
            superuser,
            auth_user: user.into(),
            role_synced: None,
            stat_slot: Default::default(),
            catalog,
            search_path: None,
            guc,
            hot: Default::default(),
            xact: Xact::new(Some(crate::xact::Storage {
                cluster,
                catalogs: shared.catalogs(),
                db,
                dbname: dbname.into(),
                pid,
                last: Default::default(),
            })),
            xact_started: false,
            stmt_start_set: false,
            no_snapshot: false,
            kept_snapshot: None,
            lock_wait_for: None,
            prepared: Default::default(),
            lost_sync: false,
            portals: Default::default(),
            active_portal: None,
            notices: Vec::new(),
            flags,
            query,
            shared: shared.clone(),
            stmt_timer: None,
            ka: None,
            conn_fd: -1,
            conn_check: None,
            xact_timer: (None, xact_key, 0),
            dt: None,
            dt_catalog: std::sync::Weak::new(),
            abbrevs: None,
            locale: None,
            temp_buffers: 0,
            sock: None,
            shadow: Default::default(),
            reloads: shared.reloads.load(Ordering::SeqCst),
            log: crate::elog::Log::new(shared.logger.clone(), "client backend"),
            walsender: None,
            wait,
        };
        sess.xact.stats = Some((sess.query.stats.clone(), shared.stats.clone()));
        if shared.binary_upgrade {
            sess.xact.binary_upgrade = Some(std::rc::Rc::default());
        }
        sess.xact.ext_state = Some((sess.query.ext_state.clone(), shared.libraries.clone()));
        sess.xact.exported = sess.query.exported_snapshots.clone();
        sess.xact.notify = Some((
            sess.query.notify.clone(),
            shared.hub.clone(),
            sess.query.backend_pid,
        ));
        sess
    }
}

pub(crate) struct Conn<S> {
    pub(crate) r: BufReader<S>,
    pub(crate) out: Vec<u8>,
    /// `FrontendProtocol`: decides the error format and cancel key length.
    pub(crate) proto: u32,
    sock: Option<Rc<RefCell<Box<dyn Write>>>>,
    /// The client socket, and the read end of the session's wake pipe
    /// (its latch): waited on together while idle.
    pub(crate) fd: RawFd,
    wake_rx: Option<UnixStream>,
    /// The idle wait on `fd` and `wake_rx`, made at the first wait.
    waiter: Option<crate::signals::ReadWaiter>,
    /// The session id (its "process id"), and whether it ended with a FATAL
    /// (exit code 1).
    pub(crate) pid: i32,
    pub(crate) fatal: bool,
    /// The proc number claimed when the connection began (`InitProcess`
    /// runs before the startup packet is read); None: no free slot.
    proc: Option<u32>,
    /// TLS in use (`port->ssl_in_use`): what the handshake gave, and the
    /// connection (for bytes decrypted but not read yet).
    pub(crate) ssl: Option<crate::tls::Info>,
    tls: Option<crate::tls::Conn>,
    /// The connection's server log context (shared with its session).
    pub(crate) log: crate::elog::Log,
}

impl<S: Read + Write> Conn<S> {
    pub(crate) fn send(&mut self, m: B) {
        m.encode(&mut self.out);
    }
    /// Sends `out`. On an error (a walsender's send timeout) what was
    /// not sent stays in `out`, so the flush can be retried.
    pub(crate) fn flush(&mut self) -> io::Result<()> {
        let w = self.r.get_mut();
        let mut done = 0;
        let r = loop {
            if done == self.out.len() {
                break Ok(());
            }
            match w.write(&self.out[done..]) {
                Ok(0) => break Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => break Err(e),
            }
        };
        self.out.drain(..done);
        r?;
        w.flush()
    }
    /// Sends an error or notice right away, like elog.c does.
    pub(crate) fn report(&mut self, e: &PgError) -> io::Result<()> {
        if e.severity >= Severity::Fatal {
            self.fatal = true;
            self.log.log(e);
        }
        if self.proto >> 16 < 3 {
            wire::encode_error_v2(e, &mut self.out);
        } else {
            self.send(B::from_error(e));
        }
        self.flush()
    }
}

/// `ROLE_PG_USE_RESERVED_CONNECTIONS` (pg_authid.dat).
const ROLE_PG_USE_RESERVED_CONNECTIONS: u32 = 4550;

/// Serves one connection until it ends. `wake` unblocks a pending read.
/// `client`, `server`: the TCP peer and the local address it connected to, `None` on a Unix socket.
pub fn serve<S: Read + Write + AsRawFd>(
    stream: S,
    client: Option<std::net::SocketAddr>,
    server: Option<std::net::SocketAddr>,
    sock: Box<dyn Write>,
    wake: Box<dyn Fn() + Send + Sync>,
    kill: Box<dyn Fn() + Send + Sync>,
    shared: Arc<Shared>,
) {
    if client.is_some() {
        // StreamConnection: SO_KEEPALIVE on every TCP connection.
        let _ = crate::sockopt::enable_keepalive(stream.as_raw_fd());
    }
    let mut c = Conn {
        fd: stream.as_raw_fd(),
        wake_rx: None,
        waiter: None,
        r: BufReader::new(crate::tls::Stream::new(stream)),
        out: Vec::new(),
        proto: PROTOCOL_LATEST,
        sock: Some(Rc::new(RefCell::new(sock))),
        pid: shared.next_pid.fetch_add(1, Ordering::SeqCst),
        fatal: false,
        proc: None,
        ssl: None,
        tls: None,
        log: crate::elog::Log::new(shared.logger.clone(), "client backend"),
    };
    let start = Instant::now();
    c.log.with(|x| {
        x.pid = c.pid;
        x.remote = Some(client.map_or(("[local]".into(), String::new()), |a| {
            (a.ip().to_string(), a.port().to_string())
        }));
    });
    let debug2 = matches!(
        shared.guc().str("log_min_messages"),
        "debug2" | "debug3" | "debug4" | "debug5"
    );
    if debug2 {
        c.log.log(&report!(
            Debug2,
            sqlstate::SUCCESSFUL_COMPLETION,
            "forked new %s, pid=%d socket=%d",
            "client backend",
            c.pid,
            c.fd
        ));
    }
    crate::auth::log_receipt(&shared, client);
    // pmchild.c: 2 * (MaxConnections + max_wal_senders) backend slots;
    // past them a dead-end child reads the startup packet, then refuses
    // (BackendStartup's CAC_TOOMANY).
    let child = Child::claim(&shared);
    let g = shared.guc();
    let dead_end = child.0 > 2 * (g.int("max_connections") + g.int("max_wal_senders")) as usize;
    drop(g);
    let kill: Arc<dyn Fn() + Send + Sync> = Arc::from(kill);
    // backend_startup.c STARTUP_PACKET_TIMEOUT: a client that doesn't send
    // its startup packet in time is dropped without a word.
    let t = AuthTimer::arm(&shared, kill.clone());
    let startup = startup(&mut c, &shared, client.is_some());
    // always disarm: the armed closure holds a clone of the socket
    let fired = t.disarm();
    if let Some(startup) = startup.filter(|_| !fired) {
        if dead_end {
            let _ = c.report(&too_many_clients());
            return;
        }
        // InitProcess: a PGPROC only once the startup packet is in, so
        // half-open connections don't use up max_connections
        c.proc = shared.procs.lock().unwrap().pop_front();
        let _proc = c.proc.map(|p| ProcSlot(&shared, p));
        let _ = run(
            &mut c,
            startup,
            (client, server, start),
            wake,
            kill,
            &shared,
        );
    }
    // postmaster.c LogChildExit (DEBUG2 for exit code 0 and 1)
    if debug2 {
        c.log.log(&report!(
            Debug2,
            sqlstate::SUCCESSFUL_COMPLETION,
            "%s (PID %d) exited with exit code %d",
            "client backend",
            c.pid,
            i32::from(c.fatal)
        ));
    }
}

/// canAcceptConnections' CAC_RECOVERY: a crash restart is under way.
fn in_recovery() -> PgError {
    report!(
        Fatal,
        sqlstate::CANNOT_CONNECT_NOW,
        "the database system is in recovery mode"
    )
}

/// postgres.c quickdie's PMQUIT_FOR_CRASH (sent to the client only), or
/// ProcessInterrupts' ProcDiePending: how a terminated session ends.
fn terminated(shared: &Shared) -> PgError {
    if shared.quit.load(Ordering::SeqCst) {
        // PMQUIT_FOR_STOP
        return report!(
            Warning,
            sqlstate::ADMIN_SHUTDOWN,
            "terminating connection due to immediate shutdown command"
        );
    }
    if shared.crashed.load(Ordering::SeqCst) {
        return report!(
            Warning,
            sqlstate::CRASH_SHUTDOWN,
            "terminating connection because of crash of another server process"
        )
        .detail(
            "The postmaster has commanded this server process to roll back the current transaction and exit, because another server process exited abnormally and possibly corrupted shared memory.",
            vec![],
        )
        .hint(
            "In a moment you should be able to reconnect to the database and repeat your command.",
            vec![],
        );
    }
    report!(
        Fatal,
        sqlstate::ADMIN_SHUTDOWN,
        "terminating connection due to administrator command"
    )
}

/// Reads the startup packet. `None`: the connection is done (cancel
/// request, refusal, or error already reported). `tcp`: not a Unix
/// socket (TLS is only offered there).
fn startup<S: Read + Write>(
    c: &mut Conn<crate::tls::Stream<S>>,
    shared: &Shared,
    tcp: bool,
) -> Option<(u32, wire::Params)> {
    let trace = shared.guc().bool("trace_connection_negotiation");
    let tlog = c.log.clone();
    let trace_log = |m: &'static str| {
        if trace {
            tlog.log(&PgError::new(
                Severity::Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                m,
                vec![],
            ));
        }
    };
    // ProcessSSLStartup: a TLS ClientHello (direct SSL) starts with 0x16.
    match c.r.fill_buf() {
        Ok(b) if b.first() == Some(&0x16) => {
            let Some(cfg) = shared.tls().filter(|_| tcp) else {
                trace_log("direct SSL connection rejected");
                return None;
            };
            let initial = c.r.buffer().to_vec();
            c.r.consume(initial.len());
            if open_server(c, &cfg, &initial).is_none() {
                trace_log("direct SSL connection rejected");
                return None;
            }
            if !c.ssl.as_ref().is_some_and(|s| s.alpn) {
                c.log.log(&report!(
                    Log,
                    sqlstate::PROTOCOL_VIOLATION,
                    "received direct SSL connection request without ALPN protocol negotiation extension"
                ));
                trace_log("direct SSL connection rejected");
                return None;
            }
            trace_log("direct SSL connection accepted");
        }
        Ok(b) if !b.is_empty() => {}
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
            // No SSL on Unix sockets, when off, or once in use (direct).
            Startup::SslRequest if !ssl_done => {
                ssl_done = true;
                let cfg = shared.tls().filter(|_| tcp && c.ssl.is_none());
                trace_log(match cfg {
                    Some(_) => "SSLRequest accepted",
                    None => "SSLRequest rejected",
                });
                c.out.push(if cfg.is_some() { b'S' } else { b'N' });
                c.flush().ok()?;
                if let Some(cfg) = cfg {
                    // bytes after the request came unencrypted
                    let injected = !c.r.buffer().is_empty();
                    open_server(c, &cfg, &[])?;
                    if injected {
                        let _ = c.report(
                            &report!(
                                Fatal,
                                sqlstate::PROTOCOL_VIOLATION,
                                "received unencrypted data after SSL request"
                            )
                            .detail(
                                "This could be either a client-software bug or evidence of an attempted man-in-the-middle attack.",
                                vec![],
                            ),
                        );
                        return None;
                    }
                    gss_done = true;
                }
                continue;
            }
            Startup::GssEncRequest if !gss_done => {
                gss_done = true;
                trace_log("GSSENCRequest rejected");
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

/// `secure_open_server`: the TLS handshake (after `initial`, bytes of it
/// already read); from here the stream and the lock-wait notice writer
/// go through TLS. `None`: it failed (logged).
#[cfg_attr(not(feature = "tls"), allow(unreachable_code, unused_variables))]
fn open_server<S: Read + Write>(
    c: &mut Conn<crate::tls::Stream<S>>,
    cfg: &crate::tls::Config,
    initial: &[u8],
) -> Option<()> {
    match crate::tls::accept(cfg, c.r.get_mut(), initial) {
        Ok((conn, info)) => {
            if let Some(w) = &c.sock {
                let sock = std::mem::replace(&mut *w.borrow_mut(), Box::new(io::sink()));
                *w.borrow_mut() = Box::new(crate::tls::Writer {
                    tls: conn.clone(),
                    sock,
                });
            }
            c.ssl = Some(info);
            c.tls = Some(conn);
            Some(())
        }
        Err((e, detail)) => {
            let mut err = report!(
                Log,
                sqlstate::PROTOCOL_VIOLATION,
                "could not accept SSL connection: %s",
                e
            );
            if let Some(d) = detail {
                err = err.detail("%s", errors::args![d]);
            }
            c.log.log(&err);
            None
        }
    }
}

fn fail<S: Read + Write>(c: &mut Conn<S>, e: wire::Error) {
    match e {
        wire::Error::Comm(e) => c.log.log(&e),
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
        Some(_) => shared.logger.log_as(
            "postmaster",
            &report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "wrong key in cancel request for process %d",
                pid
            ),
        ),
        None => shared.logger.log_as(
            "postmaster",
            &report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "PID %d in cancel request did not match any process",
                pid
            ),
        ),
    }
}

/// `authentication_timeout`: closes the connection at the deadline unless
/// disarmed first (the startup packet's STARTUP_PACKET_TIMEOUT, then
/// PerformAuthentication's).
struct AuthTimer<'a> {
    shared: &'a Shared,
    key: crate::timer::Key,
    /// Fired, or disarmed: whichever came first.
    state: Arc<std::sync::Mutex<Option<bool>>>,
}

impl<'a> AuthTimer<'a> {
    fn arm(shared: &'a Shared, kill: Arc<dyn Fn() + Send + Sync>) -> AuthTimer<'a> {
        let state = Arc::new(std::sync::Mutex::new(None));
        let st = state.clone();
        let secs = shared.guc().int("authentication_timeout").max(1);
        let key = shared.timer.arm(secs.saturating_mul(1000), move || {
            let mut s = st.lock().unwrap_or_else(|e| e.into_inner());
            if s.is_none() {
                *s = Some(true);
                kill();
            }
        });
        AuthTimer { shared, key, state }
    }

    /// Whether it fired.
    fn disarm(self) -> bool {
        self.shared.timer.cancel(self.key);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *s.get_or_insert(false)
    }
}

fn too_many_clients() -> PgError {
    report!(
        Fatal,
        sqlstate::TOO_MANY_CONNECTIONS,
        "sorry, too many clients already"
    )
}

/// A connection thread counted in `Shared::children` while it lives
/// (with its number, counting itself).
struct Child<'a>(usize, &'a Shared);

impl<'a> Child<'a> {
    fn claim(shared: &'a Shared) -> Child<'a> {
        Child(shared.children.fetch_add(1, Ordering::SeqCst) + 1, shared)
    }
}

impl Drop for Child<'_> {
    fn drop(&mut self) {
        self.1.children.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Gives the proc number back however the thread ends (`ProcKill`).
pub(crate) struct ProcSlot<'a>(pub &'a Shared, pub u32);

impl Drop for ProcSlot<'_> {
    fn drop(&mut self) {
        self.0.cluster().drop_local_buffers(self.1);
        self.0.procs.lock().unwrap().push_back(self.1);
    }
}

/// Drops the session's LISTENs however its thread ends.
struct Unlisten<'a>(&'a Shared, i32);

impl Drop for Unlisten<'_> {
    fn drop(&mut self) {
        self.0.hub.unlisten(self.1, None);
        self.0.hub.set_waker(self.1, None);
    }
}

/// Removes the session from the shared map however its thread ends.
pub(crate) struct Registered<'a>(pub &'a Shared, pub i32);

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        // injection_points_cleanup (before_shmem_exit): the session's local
        // points, before the session looks gone (regress wait_pid)
        self.0.cluster().injection_points().session_exit(self.1);
        self.0.sessions.lock().unwrap().remove(&self.1);
        self.0.stats.remove_backend(self.1);
        // ReplicationSlotCleanup: temporary slots go with the session
        {
            let c = self.0.cluster();
            c.slots.cleanup(&c.smgr, self.1);
            // ReplicationOriginExitCleanup
            c.origins.release_all(self.1);
        }
    }
}

fn run<S: Read + Write>(
    c: &mut Conn<crate::tls::Stream<S>>,
    (version, params): (u32, wire::Params),
    (client, server, start): (
        Option<std::net::SocketAddr>,
        Option<std::net::SocketAddr>,
        Instant,
    ),
    wake: Box<dyn Fn() + Send + Sync>,
    kill: Arc<dyn Fn() + Send + Sync>,
    shared: &Arc<Shared>,
) -> io::Result<()> {
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    // user and database names are raw bytes compared with the shared
    // catalogs' (stock): those are in the cluster encoding (P9-45)
    let enc = storage::dbenc::of(&shared.cluster(), 0);
    let name = |b: &[u8]| {
        types::mb::from_server(enc, b)
            .ok()
            .and_then(|u| String::from_utf8(u).ok())
            .unwrap_or_else(|| text(b))
    };
    let (mut user, mut database) = (String::new(), String::new());
    let mut options = Vec::new();
    let mut switches = Vec::new();
    let mut unrecognized = Vec::new();
    let mut walsender = None;
    for (k, v) in params {
        match &k[..] {
            b"user" => user = name(&v),
            b"database" => database = name(&v),
            b"replication" => match crate::walsender::replication_param(&text(&v)) {
                Ok(w) => walsender = w,
                Err(e) => return c.report(&e),
            },
            b"options" => match startup_switches(&text(&v)) {
                Ok(o) => switches = o,
                Err(e) => return c.report(&e),
            },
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
    // canAcceptConnections' CAC_RECOVERY, before authentication.
    let catalogs = shared.catalogs();
    if shared.crashed.load(Ordering::SeqCst) {
        return c.report(&in_recovery());
    }
    if let Some(e) = crate::walreceiver::refuse_connection(shared) {
        return c.report(&e);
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
    // a physical walsender connects to no database
    if walsender == Some(false) {
        database.clear();
    }
    // Switches from `options` come before the other settings.
    switches.append(&mut options);
    let options = switches;
    truncate_name(&mut user, enc);
    c.log
        .with(|x| x.login = Some((user.clone(), database.clone())));
    truncate_name(&mut database, enc);

    // InitProcess (claimed in `serve`): before authentication, so a full
    // server says "too many clients" even for an unknown role
    let Some(proc) = c.proc else {
        return c.report(&too_many_clients());
    };

    let cat = match catalogs.shared() {
        Ok(c) => c,
        Err(mut e) => {
            e.severity = Severity::Fatal;
            return c.report(&e);
        }
    };
    // PerformAuthentication
    let auth_start = Instant::now();
    let port = crate::auth::Port {
        client,
        server,
        fd: c.fd,
        user: &user,
        database: &database,
    };
    let t = AuthTimer::arm(shared, kill.clone());
    let authn = crate::auth::client_authentication(c, shared, &cat, &port);
    if t.disarm() {
        // postgres.c ProcessInterrupts with ClientAuthInProgress: logged
        // only, the client isn't told
        c.log.log(&report!(
            Fatal,
            sqlstate::QUERY_CANCELED,
            "canceling authentication due to timeout"
        ));
        return Ok(());
    }
    let Some(authn) = authn else {
        return Ok(());
    };
    let auth_time = auth_start.elapsed();
    let app = options.iter().rev().find(|(k, _)| k == "application_name");
    crate::auth::log_authorized(shared, &user, &database, app.map(|(_, v)| v.as_str()));

    // InitPostgres: the role (InitializeSessionUserId), then the database
    // (GetDatabaseTuple, CheckMyDatabase).
    let fatal = |code, msg: &'static str, name: &str| {
        PgError::new(Severity::Fatal, code, msg, errors::args![name.to_string()])
    };
    let Some(role) = cat.authid_by_name(&user) else {
        return c.report(&fatal(
            sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
            "role \"%s\" does not exist",
            &user,
        ));
    };
    if !role.rolcanlogin {
        return c.report(&fatal(
            sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
            "role \"%s\" is not permitted to log in",
            &user,
        ));
    }
    if walsender == Some(false) {
        let r = (user.as_str(), role.oid, role.rolsuper, role.rolreplication);
        return crate::walsender::run(c, shared, r, &options, client);
    }
    // InitPostgres: a database walsender needs REPLICATION too
    if walsender == Some(true) && !role.rolsuper && !role.rolreplication {
        return c.report(
            &report!(
                Fatal,
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to start WAL sender"
            )
            .detail(
                "Only roles with the %s attribute may start a WAL sender process.",
                errors::args!["REPLICATION"],
            ),
        );
    }
    // client backends per role and database, this one not yet counted
    // (CountUserBackends / CountDBConnections count it)
    let others = |f: &dyn Fn(&query::pgstat::Backend) -> bool| {
        (shared.stats.backends().iter())
            .filter(|(_, b)| b.aux.is_empty() && f(b))
            .count() as i32
    };
    if role.rolconnlimit >= 0
        && !role.rolsuper
        && others(&|b| b.user == role.oid) >= role.rolconnlimit
    {
        return c.report(&fatal(
            sqlstate::TOO_MANY_CONNECTIONS,
            "too many connections for role \"%s\"",
            &user,
        ));
    }
    let Some(db) = cat.database_by_name(&database) else {
        return c.report(&fatal(
            sqlstate::UNDEFINED_DATABASE,
            "database \"%s\" does not exist",
            &database,
        ));
    };
    // database_is_invalid_form (an interrupted DROP DATABASE)
    if db.datconnlimit == -2 {
        return c.report(
            &fatal(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot connect to invalid database \"%s\"",
                &database,
            )
            .hint(
                "Use DROP DATABASE to drop invalid databases.",
                errors::args![],
            ),
        );
    }
    if !db.datallowconn {
        return c.report(&fatal(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "database \"%s\" is not currently accepting connections",
            &database,
        ));
    }
    // CheckMyDatabase
    if !role.rolsuper
        && !cat.object_aclcheck(
            catalog::PG_DATABASE_RELID,
            db.oid,
            role.oid,
            catalog::ACL_CONNECT,
        )
    {
        return c.report(
            &fatal(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied for database \"%s\"",
                &database,
            )
            .detail("User does not have CONNECT privilege.", vec![]),
        );
    }
    if db.datconnlimit >= 0 && !role.rolsuper && others(&|b| b.db == db.oid) >= db.datconnlimit {
        return c.report(&fatal(
            sqlstate::TOO_MANY_CONNECTIONS,
            "too many connections for database \"%s\"",
            &database,
        ));
    }
    let superuser = role.rolsuper;
    let encoding = encoding_name(db.encoding);
    let catalog = match catalogs.get(db.oid, &database) {
        Ok(c) => c,
        Err(mut e) => {
            e.severity = Severity::Fatal;
            return c.report(&e);
        }
    };

    let reloads = shared.reloads.load(Ordering::SeqCst);
    let mut guc = (*shared.guc()).clone();
    // check_role / check_session_authorization of the client's options
    for (n, v) in &options {
        if let Err(mut e) = query::varcmds::check_role_setting(&catalog, role.oid, &user, n, v) {
            e.severity = Severity::Fatal;
            return c.report(&e);
        }
    }
    if let Err(mut e) = guc.start_backend(&user, superuser, &options, encoding) {
        e.severity = Severity::Fatal;
        return c.report(&e);
    }
    let login_warnings = apply_settings(&mut guc, &catalog, db.oid, role.oid);
    // process_shared_preload_libraries / process_session_preload_libraries
    // ponytail: shared_preload_libraries are loaded per session, not in
    // the postmaster (no module here needs shared memory set up first).
    for p in ["shared_preload_libraries", "session_preload_libraries"] {
        for lib in guc::split_guc_list(guc.str(p), b',').unwrap_or_default() {
            if query::funccmds::library_loadable(&shared.libraries, &lib) {
                query::modules::load(&shared.libraries, &mut guc, &lib);
            }
        }
    }
    let flags = Arc::new(Flags::default());
    let pid = c.pid;
    if shared.binary_upgrade && !superuser {
        return c.report(&report!(
            Fatal,
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to connect in binary upgrade mode"
        ));
    }
    // matches postinit.c InitPostgres: the last connection slots are for
    // superusers and pg_use_reserved_connections members
    let (su_reserved, reserved) = (
        guc.int("superuser_reserved_connections") as usize,
        guc.int("reserved_connections") as usize,
    );
    let nfree = shared.procs.lock().unwrap().len();
    if !superuser && su_reserved + reserved > 0 && nfree < su_reserved + reserved {
        if nfree < su_reserved {
            return c.report(&report!(
                Fatal,
                sqlstate::TOO_MANY_CONNECTIONS,
                "remaining connection slots are reserved for roles with the %s attribute",
                "SUPERUSER"
            ));
        }
        if !catalog.has_privs_of_role(role.oid, ROLE_PG_USE_RESERVED_CONNECTIONS) {
            return c.report(&report!(
                Fatal,
                sqlstate::TOO_MANY_CONNECTIONS,
                "remaining connection slots are reserved for roles with privileges of the \"%s\" role",
                "pg_use_reserved_connections"
            ));
        }
    }
    let _listener = Unlisten(shared, pid);
    // A NOTIFY for us writes a byte here (SendProcSignal + SetLatch).
    let (tx, rx) = UnixStream::pair()?;
    tx.set_nonblocking(true)?;
    rx.set_nonblocking(true)?;
    shared.hub.set_waker(
        pid,
        Some(Box::new(move || {
            // Full means a wake is already pending.
            let _ = (&tx).write(&[0]);
        })),
    );
    c.wake_rx = Some(rx);
    // 4-byte key before protocol 3.2; 3.2 servers send 32 bytes.
    let key = random_bytes(if c.proto >= PROTOCOL_3_2 { 32 } else { 4 })?;
    shared.sessions.lock().unwrap().insert(
        pid,
        Handle {
            key: key.clone(),
            flags: flags.clone(),
            wake,
            kill: Box::new(move || kill()),
            db: db.oid,
            user: user.clone(),
            superuser,
            autovacuum: false,
        },
    );
    // Before `sess`, so dropped after it: a shutdown waiting for the map
    // to empty then finds no transaction of ours still open.
    let _registered = Registered(shared, pid);
    // canAcceptConnections' CAC_SHUTDOWN. Checked after registering: the
    // shutdown sets the flag before it flags every registered session.
    if shared.shutting_down.load(Ordering::SeqCst) {
        return c.report(&report!(
            Fatal,
            sqlstate::CANNOT_CONNECT_NOW,
            "the database system is shutting down"
        ));
    }
    // A crash restart began (or ended, and what we loaded is from before).
    if shared.crashed.load(Ordering::SeqCst) || !Arc::ptr_eq(&catalogs, &shared.catalogs()) {
        return c.report(&in_recovery());
    }
    let mut sess = Session::new(
        shared,
        (pid, proc),
        (catalog, &database),
        (&user, superuser),
        guc,
        flags,
    );
    sess.sock = c.sock.clone();
    sess.conn_fd = c.fd;
    sess.notices.extend(login_warnings);
    if walsender == Some(true) {
        match crate::walsender::db_sender(shared, &sess, &database) {
            Ok(w) => sess.walsender = Some(w),
            Err(e) => return c.report(&e),
        }
    }
    if client.is_some() {
        sess.ka = Some(Ka::new(c.fd));
        sess.sync_keepalives();
    }
    sess.log = c.log.clone();
    c.r.get_mut().wait = sess.wait.clone();
    sess.reloads = reloads;
    // pgstat_bestart, pgstat_report_connect
    let now = types::datetime::current_timestamp();
    sess.query.start_time = now;
    shared.stats.set_backend(sess.pid, |b| {
        b.db = db.oid;
        b.user = role.oid;
        b.application_name = sess.guc.str("application_name").to_string();
        b.backend_start = now;
        b.proc_number = sess.query.proc_number;
        b.wait = sess.wait.clone();
        b.state = "idle";
        b.state_change = now;
        b.client = client.map(|a| (a.ip().to_string(), a.port() as i32));
        b.server = server.map(|a| (a.ip().to_string(), a.port() as i32));
        b.ssl = c.ssl.as_ref().map(|i| query::pgstat::SslStatus {
            version: i.version,
            cipher: i.cipher.clone(),
            bits: i.bits,
            client_dn: i.peer.as_ref().map(|p| p.subject.clone()),
            client_serial: i.peer.as_ref().map(|p| p.serial.clone()),
            issuer_dn: i.peer.as_ref().map(|p| p.issuer.clone()),
        });
    });
    // EmitConnectionWarnings
    let md5_warnings = sess.guc.bool("md5_password_warnings");
    for (w, md5) in authn.warnings.iter().cloned() {
        if !md5 || md5_warnings {
            sess.notices.push(w);
        }
    }
    sess.query.system_user = authn.system_user();
    shared.stats.store().dbs.entry(db.oid).or_default().sessions += 1;

    sess.send_notices_or_ascii(&mut c.out);
    if shared.cluster().in_recovery() {
        use guc::{Action, Context, Source};
        let on = Some("on");
        let _ = (sess.guc).set(
            "in_hot_standby",
            on,
            Context::Internal,
            Source::DynamicDefault,
            Action::Set,
        );
    }
    let conv = sess.conv();
    for (name, value) in sess.guc.begin_reporting() {
        c.send(conv.backend_or_ascii(B::ParameterStatus {
            name: name.into(),
            value: value.into(),
        }));
    }
    c.send(B::BackendKeyData { pid: sess.pid, key });
    if let Err(mut e) = sess.login_event_triggers() {
        // an error before the first command ends the connection
        e.severity = Severity::Fatal;
        sess.send_notices_or_ascii(&mut c.out);
        c.send(sess.conv().error(&e, sess.client_catalog().as_deref()));
        sess.end_session();
        return c.flush();
    }
    sess.send_notices_or_ascii(&mut c.out);
    if crate::auth::log_connections(sess.guc.str("log_connections"))
        & crate::auth::LOG_SETUP_DURATIONS
        != 0
    {
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        c.log.log(&report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "connection ready: setup total=%.3f ms, fork=%.3f ms, authentication=%.3f ms",
            ms(start.elapsed()),
            0.0,
            ms(auth_time)
        ));
    }
    let r = command_loop(c, &mut sess);
    sess.end_session();
    // postgres.c log_disconnections
    if sess.guc.bool("log_disconnections") {
        let secs = start.elapsed().as_secs();
        let (host, port) = client.map_or(("[local]".to_string(), String::new()), |a| {
            (a.ip().to_string(), a.port().to_string())
        });
        c.log.log(&report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "disconnection: session time: %d:%02d:%02d.%03d user=%s database=%s host=%s%s%s",
            secs / 3600,
            secs / 60 % 60,
            secs % 60,
            start.elapsed().subsec_millis(),
            user.as_str(),
            database.as_str(),
            host,
            if port.is_empty() { "" } else { " port=" },
            port
        ));
    }
    // pgstat_shutdown_hook
    sess.query.stats.borrow_mut().report(&shared.stats, true);
    // Abort an open transaction before leaving the session list, so
    // shutdown finds none running.
    drop(sess);
    r
}

/// The `options` startup parameter (postinit.c `pg_split_opts`, then
/// `process_postgres_switches`): `-c name=value` and `--name=value`.
// ponytail: the single-letter switches (-B, -e, -F, -S, ...) are rejected.
fn startup_switches(s: &str) -> Result<Vec<(String, String)>, PgError> {
    // pg_split_opts: words split at unescaped blanks, backslash escapes.
    let mut words = Vec::new();
    let mut cur = String::new();
    let (mut escape, mut any) = (false, false);
    for ch in s.chars() {
        if ch.is_ascii_whitespace() && !escape {
            if any {
                words.push(std::mem::take(&mut cur));
            }
            any = false;
            continue;
        }
        any = true;
        if !escape && ch == '\\' {
            escape = true;
        } else {
            escape = false;
            cur.push(ch);
        }
    }
    if any {
        words.push(cur);
    }
    let fatal = |msg: &'static str, arg: String| {
        PgError::new(
            Severity::Fatal,
            sqlstate::SYNTAX_ERROR,
            msg,
            errors::args![arg],
        )
    };
    let mut out = Vec::new();
    let mut it = words.into_iter();
    while let Some(w) = it.next() {
        let (opt, long) = if let Some(l) = w.strip_prefix("--") {
            (l.to_string(), true)
        } else if let Some(c) = w.strip_prefix("-c") {
            let v = match c {
                "" => it.next().ok_or_else(|| {
                    fatal(
                        "invalid command-line argument for server process: %s",
                        w.clone(),
                    )
                    .hint(
                        "Try \"%s --help\" for more information.",
                        errors::args!["postgres"],
                    )
                })?,
                c => c.to_string(),
            };
            (v, false)
        } else {
            return Err(
                fatal("invalid command-line argument for server process: %s", w).hint(
                    "Try \"%s --help\" for more information.",
                    errors::args!["postgres"],
                ),
            );
        };
        match crate::dbcommands::parse_long_option(&opt) {
            (name, Some(v)) => out.push((name, v.to_string())),
            (name, None) if long => return Err(fatal("--%s requires a value", name)),
            (name, None) => return Err(fatal("-c %s requires a value", name)),
        }
    }
    Ok(out)
}

/// postinit.c `process_settings`: ALTER DATABASE/ROLE SET values, each
/// source ranked below the client's options (bad ones are WARNINGs, which
/// the caller sends to the client and the log).
fn apply_settings(
    guc: &mut Guc,
    cat: &CatalogSnapshot,
    db: storage::Oid,
    role: storage::Oid,
) -> Vec<PgError> {
    use guc::{Action, Context, Source};
    let mut warnings = Vec::new();
    const SOURCES: [Source; 4] = [
        Source::DatabaseUser,
        Source::User,
        Source::Database,
        Source::Global,
    ];
    for (rank, items) in cat.login_settings(db, role) {
        for item in items {
            match crate::dbcommands::parse_long_option(item) {
                (name, Some(v)) => {
                    let session = guc.str("session_authorization").to_string();
                    let r = query::varcmds::check_role_setting(cat, role, &session, &name, v)
                        .and_then(|()| {
                            guc.set(&name, Some(v), Context::Suset, SOURCES[rank], Action::Set)
                        });
                    if let Err(mut e) = r {
                        e.severity = Severity::Warning;
                        warnings.push(e);
                    }
                }
                (name, None) => warnings.push(report!(
                    Warning,
                    sqlstate::SYNTAX_ERROR,
                    "could not parse setting for parameter \"%s\"",
                    name
                )),
            }
        }
    }
    warnings
}

/// `pg_database.encoding` as a name (common/encnames.c `pg_enc2name_tbl`,
/// server encodings only).
pub(crate) fn encoding_name(enc: i32) -> &'static str {
    const NAMES: [&str; 35] = [
        "SQL_ASCII",
        "EUC_JP",
        "EUC_CN",
        "EUC_KR",
        "EUC_TW",
        "EUC_JIS_2004",
        "UTF8",
        "MULE_INTERNAL",
        "LATIN1",
        "LATIN2",
        "LATIN3",
        "LATIN4",
        "LATIN5",
        "LATIN6",
        "LATIN7",
        "LATIN8",
        "LATIN9",
        "LATIN10",
        "WIN1256",
        "WIN1258",
        "WIN866",
        "WIN874",
        "KOI8R",
        "WIN1251",
        "WIN1252",
        "ISO_8859_5",
        "ISO_8859_6",
        "ISO_8859_7",
        "ISO_8859_8",
        "WIN1250",
        "WIN1253",
        "WIN1254",
        "WIN1255",
        "WIN1257",
        "KOI8U",
    ];
    usize::try_from(enc)
        .ok()
        .and_then(|i| NAMES.get(i))
        .unwrap_or(&"SQL_ASCII")
}

/// NAMEDATALEN - 1 bytes (of encoding `enc`), as upstream truncates user
/// and database names.
fn truncate_name(s: &mut String, enc: &str) {
    let n = types::mb::clip_stored(s, 63, enc).0.len();
    s.truncate(n);
}

pub(crate) fn random_bytes(n: usize) -> io::Result<Vec<u8>> {
    // ponytail: Unix only; WASM needs another source.
    let mut b = vec![0; n];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}

/// Sends the NotificationResponses waiting for an idle session; whether
/// there were any.
fn deliver_notifies<S: Read + Write>(c: &mut Conn<S>, sess: &Session) -> bool {
    // ProcessNotifyInterrupt: not while a transaction is open.
    if sess.xact.status() != wire::TransactionStatus::Idle || sess.xact_started {
        return false;
    }
    let conv = sess.conv();
    let n = sess.query.take_notifies();
    let sent = !n.is_empty();
    for (pid, channel, payload) in n {
        c.send(conv.backend_or_ascii(B::NotificationResponse {
            pid,
            channel: channel.into_bytes(),
            payload: payload.into_bytes(),
        }));
    }
    sent
}

/// Waits for the next client message; notifications that arrive
/// meanwhile go out right away (ProcessClientReadInterrupt). Only
/// between messages: bytes already buffered mean one is under way.
/// `Some(FATAL)`: `idle`'s timeout (its deadline and error) or
/// `transaction_timeout` ended the wait.
fn wait_for_message<S: Read + Write>(
    c: &mut Conn<S>,
    sess: &Session,
    mut idle: Option<(Instant, PgError)>,
) -> io::Result<Option<PgError>> {
    let fired = || sess.flags.xact_timeout.load(Ordering::SeqCst);
    let Some(rx) = c.wake_rx.as_ref().map(|r| r.as_raw_fd()) else {
        return Ok(None);
    };
    let decrypted = c.tls.as_ref().is_some_and(crate::tls::pending);
    if (!c.r.buffer().is_empty() || decrypted) && !fired() {
        return Ok(None);
    }
    loop {
        if fired() {
            return Ok(Some(xact_timeout()));
        }
        if let Some(e) = idle_conflict(sess) {
            return Ok(Some(e));
        }
        let ms = match &idle {
            Some((at, _)) => {
                let left = at.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(idle.take().map(|i| i.1));
                }
                left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32
            }
            None => -1,
        };
        // (each round: a notify sent below ends it)
        let w = sess.wait.start(storage::wait_event::CLIENT_READ);
        if c.waiter.as_ref().is_none_or(|w| w.fds() != (c.fd, rx)) {
            c.waiter = Some(crate::signals::ReadWaiter::new(c.fd, rx));
        }
        let (msg, woken) = c.waiter.as_ref().unwrap().wait(ms)?;
        drop(w);
        if woken {
            let mut b = [0; 64];
            while matches!(c.wake_rx.as_ref().map(|mut r| r.read(&mut b)), Some(Ok(n)) if n > 0) {}
            if deliver_notifies(c, sess) {
                c.flush()?;
            }
        }
        if msg {
            return Ok(None);
        }
    }
}

/// ProcessRecoveryConflictInterrupts while reading a command
/// (`DoingCommandRead`): an open transaction holding up replay ends the
/// session; with none (or a failed one) a lock, snapshot or tablespace
/// conflict has nothing left to give up.
// matches src/backend/tcop/postgres.c ProcessRecoveryConflictInterrupt,
// report_recovery_conflict
fn idle_conflict(sess: &Session) -> Option<PgError> {
    use storage::standby as sb;
    use wire::TransactionStatus::{Failed, InBlock};
    let pending = sess.flags.conflict.swap(0, Ordering::SeqCst);
    if pending == 0 {
        return None;
    }
    sess.flags.cancel.store(false, Ordering::SeqCst);
    let reason = pending.trailing_zeros();
    let st = sess.xact.status();
    let act = match reason {
        sb::CONFLICT_DATABASE => true,
        sb::CONFLICT_LOGICALSLOT => st != Failed,
        // no lock wait while idle: no deadlock
        sb::CONFLICT_STARTUP_DEADLOCK | sb::CONFLICT_BUFFERPIN_DEADLOCK => false,
        // in a transaction (pins too live in one); an aborted one has
        // nothing left to give up unless a subtransaction failed
        _ => st == InBlock || (st == Failed && sess.xact.is_sub()),
    };
    act.then(|| sess.recovery_conflict(reason, true))
}

/// ProcessInterrupts' TransactionTimeoutPending.
fn xact_timeout() -> PgError {
    report!(
        Fatal,
        sqlstate::TRANSACTION_TIMEOUT,
        "terminating connection due to transaction timeout"
    )
}

/// The idle timeout PostgresMain arms before ReadyForQuery: its
/// deadline and the FATAL it ends the session with.
fn idle_timeout(sess: &Session, status: wire::TransactionStatus) -> Option<(Instant, PgError)> {
    let hot = sess.hot();
    let tt = hot.stmt.transaction_timeout;
    let in_xact = status != wire::TransactionStatus::Idle;
    let ms = match in_xact {
        true => hot.idle_in_transaction_timeout,
        false => hot.idle_session_timeout,
    };
    if ms <= 0 || (in_xact && tt > 0 && ms >= tt) {
        return None;
    }
    let e = match in_xact {
        true => report!(
            Fatal,
            sqlstate::IDLE_IN_TRANSACTION_SESSION_TIMEOUT,
            "terminating connection due to idle-in-transaction timeout"
        ),
        false => report!(
            Fatal,
            sqlstate::IDLE_SESSION_TIMEOUT,
            "terminating connection due to idle-session timeout"
        ),
    };
    Some((Instant::now() + Duration::from_millis(ms as u64), e))
}

/// `PostgresMain`'s loop.
/// `SetCurrentStatementStartTimestamp` at the message's dispatch, then
/// `pgstat_report_activity(STATE_RUNNING, query)`: `query_start` is the
/// statement's start (`statement_timestamp()`), a new transaction's too.
fn report_active(sess: &mut Session, q: &str) {
    let now = types::datetime::current_timestamp();
    sess.xact.stmt_start = now;
    sess.stmt_start_set = true;
    let idle = sess.xact.status() == wire::TransactionStatus::Idle;
    let hot = sess.hot();
    let app = hot.application_name.as_str();
    sess.query.stats.borrow_mut().no_track = !hot.track_counts;
    sess.set_backend(|b| {
        b.state = "active";
        b.query.clear();
        b.query.push_str(q);
        b.query_start = now;
        b.state_change = now;
        if b.application_name != app {
            b.application_name = app.to_string();
        }
        if idle || b.xact_start == 0 {
            b.xact_start = now;
        }
    });
}

/// The statement errors are logged with (`debug_query_string`) and the
/// `%i` display.
fn set_log_query(log: &crate::elog::Log, q: &str) {
    log.with(|x| {
        x.query = Some(q.to_string());
        // ps display: the first word of the command, like a command tag
        // ponytail: not the real tag (CREATE TABLE shows CREATE)
        // (its buffer reused: per statement)
        let word = q.split_whitespace().next().unwrap_or("");
        x.ps.clear();
        if word.is_ascii() {
            x.ps.push_str(word);
            x.ps.make_ascii_uppercase();
        } else {
            x.ps.push_str(&word.to_uppercase());
        }
    });
}

/// What the log shows of the session: the settings that may be changed
/// per session, the application name and the transaction ids.
pub(crate) fn refresh_log(sess: &Session, new_command: bool) {
    let g = &sess.guc;
    let xid = sess.xact.tx_opt().and_then(|t| t.top_xid_if_any());
    let idle = sess.xact.status() == wire::TransactionStatus::Idle;
    // xact.c StartTransaction (VirtualXactLockTableInsert): a transaction's
    // first command takes the next local xid; report_idle gives it up.
    let mut lxid = 0;
    sess.set_backend(|b| {
        if !b.vxid_active {
            b.vxid_active = true;
            b.lxid = b.lxid.wrapping_add(1).max(1);
        }
        lxid = b.lxid;
    });
    // (per protocol message: read once until a setting changes)
    struct Settings {
        app: String,
        verbosity: u8,
        min_error_statement: Severity,
        min_messages: String,
        sample_rate: f64,
    }
    let m = g.memo(|g| {
        Arc::new(Settings {
            app: g.str("application_name").to_string(),
            verbosity: crate::elog::verbosity_of(g),
            min_error_statement: crate::elog::severity_of(g.enum_str("log_min_error_statement")),
            min_messages: g.str("log_min_messages").to_string(),
            sample_rate: g.real("log_transaction_sample_rate"),
        })
    });
    sess.log.with(|x| {
        if x.app != m.app {
            x.app = m.app.clone();
        }
        x.verbosity = Some(m.verbosity);
        x.min_error_statement = Some(m.min_error_statement);
        if x.min_messages.as_deref() != Some(m.min_messages.as_str()) {
            x.min_messages = Some(m.min_messages.clone());
        }
        x.xid = xid.unwrap_or(0);
        x.vxid = Some((sess.query.proc_number, lxid));
    });
    // the start of a transaction decides whether it is sampled
    if idle && new_command {
        sess.log.sample_xact(m.sample_rate);
    }
}

/// `pgstat_report_activity(STATE_IDLE...)` before ReadyForQuery.
fn report_idle(sess: &Session, status: wire::TransactionStatus) {
    let now = types::datetime::current_timestamp();
    sess.set_backend(|b| {
        b.state = match status {
            wire::TransactionStatus::Idle => "idle",
            wire::TransactionStatus::InBlock => "idle in transaction",
            _ => "idle in transaction (aborted)",
        };
        b.state_change = now;
        if status == wire::TransactionStatus::Idle {
            b.vxid_active = false;
            b.xact_start = 0;
        }
    });
}

fn command_loop<S: Read + Write>(c: &mut Conn<S>, sess: &mut Session) -> io::Result<()> {
    let mut send_ready = true;
    // After an error in an extended-protocol message, skip until Sync.
    let mut ignore_till_sync = false;
    let mut idle = None;
    loop {
        if send_ready {
            // The assign hooks of role and session_authorization report
            // is_superuser; a changed pg_authid row does not. Role settings
            // that a rollback gave back are assigned again; ones code set
            // and then reverted (SET LOCAL ROLE) put the old value back.
            if !sess.role_in_sync(false) {
                if let Ok(Some(c)) = sess.xact.catalog()
                    && !Arc::ptr_eq(&c, &sess.catalog)
                {
                    sess.catalog = c;
                    sess.search_path = None;
                }
                sess.sync_role();
                sess.mark_role_synced();
            } else if sess.hot().is_superuser != sess.superuser {
                sess.sync_is_superuser();
            }
            let conv = sess.conv();
            for (name, value) in sess.guc.take_reports() {
                c.send(conv.backend_or_ascii(B::ParameterStatus {
                    name: name.into(),
                    value: value.into(),
                }));
            }
            // ProcessCompletedNotifies / ProcessNotifyInterrupt
            sess.xact.aborted = false;
            let status = sess.xact.status();
            if status == wire::TransactionStatus::Idle {
                // pgstat_report_stat(false)
                (sess.query.stats.borrow_mut()).report(&sess.shared.stats, false);
            }
            deliver_notifies(c, sess);
            report_idle(sess, status);
            idle = idle_timeout(sess, status);
            c.send(B::ReadyForQuery(status));
            c.flush()?;
            send_ready = false;
        }
        c.log.with(|x| x.query = None);
        sess.stmt_start_set = false;
        if let Some(e) = wait_for_message(c, sess, idle.take())? {
            return c.report(&e);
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
                    sess.error(&mut c.out, e);
                    c.flush()?;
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
                    return c.report(&terminated(&sess.shared));
                }
                fail(c, e);
                return Ok(());
            }
        };
        refresh_log(sess, true);
        // postgres.c (6): ConfigReloadPending
        let reloads = sess.shared.reloads.load(Ordering::SeqCst);
        if sess.reloads != reloads {
            sess.reloads = reloads;
            // a backend's reload messages are DEBUG2 (the postmaster logs them)
            let _ = sess.guc.process_config_file(guc::Context::Sighup);
            sess.guc.take_messages();
        }
        if ignore_till_sync && !matches!(msg, F::Sync | F::Terminate) {
            continue;
        }
        let msg = match sess.conv().frontend(msg) {
            Ok(m) => m,
            Err(e) => {
                sess.error(&mut c.out, e);
                c.flush()?;
                if extended {
                    ignore_till_sync = true;
                } else {
                    send_ready = true;
                }
                continue;
            }
        };
        // ProcessNotifyInterrupt: what arrived while idle comes first.
        deliver_notifies(c, sess);
        // a database walsender's replication commands
        if matches!(msg, F::Query(_)) {
            crate::walsender::clear_export(sess);
        }
        let repl = match &msg {
            F::Query(q) if sess.walsender.is_some() => {
                let q = String::from_utf8_lossy(q).into_owned();
                crate::repl_gram::is_replication_command(&q).then_some(q)
            }
            _ => None,
        };
        if let Some(q) = repl {
            report_active(sess, &q);
            set_log_query(&sess.log, &q);
            sess.flags.cancel.store(false, Ordering::SeqCst);
            send_ready = true;
            match crate::walsender::db_command(c, sess, &q) {
                Ok(true) => continue,
                Ok(false) => return c.flush(),
                Err(e) if e.severity >= Severity::Fatal => return c.report(&e),
                Err(e) => {
                    sess.error(&mut c.out, e);
                    c.flush()?;
                    continue;
                }
            }
        }
        let out = &mut c.out;
        let r = match msg {
            F::Flush => {
                c.flush()?;
                Ok(())
            }
            F::Terminate => return Ok(()),
            F::AuthResponse(_) => {
                return c.report(&report!(
                    Fatal,
                    sqlstate::PROTOCOL_VIOLATION,
                    "invalid frontend message type %d",
                    b'p'
                ));
            }
            // A panic in query processing is an ERROR for this session
            // (XX000), not the end of the connection thread.
            msg => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match msg {
                F::Query(q) => {
                    // (valid UTF-8, as nearly always: the bytes become the
                    // text, no copy and no per-character lossy scan)
                    let (sql, bad) = match String::from_utf8(q) {
                        Ok(s) => (s, None),
                        Err(e) => {
                            let b = e.into_bytes();
                            (String::from_utf8_lossy(&b).into_owned(), Some(b))
                        }
                    };
                    let q = bad.as_deref().unwrap_or(sql.as_bytes());
                    report_active(sess, &sql);
                    set_log_query(&sess.log, &sql);
                    sess.flags.cancel.store(false, Ordering::SeqCst);
                    sess.flags.timeout.store(false, Ordering::SeqCst);
                    send_ready = true;
                    let logged = crate::stmtlog::statement(sess, &sql);
                    let u = stats_start(sess);
                    let r = sess.simple_query(out, &mut c.r, q);
                    if r.is_ok() {
                        crate::stmtlog::duration(sess, logged, Kind::Statement(&sql));
                        stats_show(sess, u, "QUERY STATISTICS");
                    }
                    r
                }
                F::FunctionCall {
                    oid,
                    arg_formats,
                    args,
                    result_format,
                } => {
                    send_ready = true;
                    sess.function_call(out, &mut c.r, oid, &arg_formats, &args, result_format)
                }
                F::Parse {
                    name,
                    query,
                    param_types,
                } => {
                    let sql = String::from_utf8_lossy(&query).into_owned();
                    set_log_query(&sess.log, &sql);
                    let stmt = String::from_utf8_lossy(&name).into_owned();
                    let u = stats_start(sess);
                    let r = sess.parse_message(out, name, &query, param_types);
                    if r.is_ok() {
                        crate::stmtlog::duration(sess, false, Kind::Parse(&stmt, &sql));
                        stats_show(sess, u, "PARSE MESSAGE STATISTICS");
                    }
                    r
                }
                F::Bind {
                    portal,
                    statement,
                    param_formats,
                    params,
                    result_formats,
                } => {
                    let (pn, sn) = (
                        String::from_utf8_lossy(&portal).into_owned(),
                        String::from_utf8_lossy(&statement).into_owned(),
                    );
                    let sql = sess.prepared(&statement).map(|p| p.sql.to_string());
                    let u = stats_start(sess);
                    let r = sess.bind_message(
                        out,
                        portal,
                        &statement,
                        &param_formats,
                        &params,
                        result_formats,
                    );
                    if let (Ok(()), Ok(sql)) = (&r, &sql) {
                        let max = sess.guc.int("log_parameter_max_length");
                        let b = crate::elog::Bound {
                            values: params,
                            formats: param_formats,
                            max,
                        };
                        sess.log.set_portal(&pn, &sn, b);
                        crate::stmtlog::duration(sess, false, Kind::Bind(&sn, &pn, sql));
                    }
                    if r.is_ok() {
                        stats_show(sess, u, "BIND MESSAGE STATISTICS");
                    }
                    r
                }
                F::Describe(t, name) => sess.describe_message(out, t, &name),
                F::Execute { portal, max_rows } => {
                    let q = sess.portal_query(&portal);
                    report_active(sess, &q);
                    set_log_query(&sess.log, &q);
                    let pn = String::from_utf8_lossy(&portal).into_owned();
                    let sn = sess.log.portal_stmt(&pn).unwrap_or_default();
                    let logged = crate::stmtlog::execute(sess, &sn, &pn, &q);
                    let u = stats_start(sess);
                    let r = sess.execute_message(out, &mut c.r, &portal, max_rows);
                    if r.is_ok() {
                        crate::stmtlog::duration(sess, logged, Kind::Execute(&sn, &pn, &q));
                        stats_show(sess, u, "EXECUTE MESSAGE STATISTICS");
                    }
                    r
                }
                // Closing something that doesn't exist is not an error.
                F::Close(t, name) => {
                    sess.close_message(t, &name);
                    B::CloseComplete.encode(out);
                    Ok(())
                }
                F::Sync => {
                    ignore_till_sync = false;
                    send_ready = true;
                    sess.sync_message()
                }
                // Leftovers from a failed COPY: ignored, per protocol.
                F::CopyData(_) | F::CopyDone | F::CopyFail(_) => Ok(()),
                F::Flush | F::Terminate | F::AuthResponse(_) => unreachable!(),
            }))
            .unwrap_or_else(|p| Err(panic_error(&*p))),
        };
        if let Err(e) = r {
            // ProcessInterrupts' ProcDiePending: a shutdown (or DROP
            // DATABASE FORCE) also cancels the running statement, which
            // then ends the session with this FATAL, not the cancel ERROR.
            if e.code == sqlstate::QUERY_CANCELED && sess.flags.terminate.load(Ordering::SeqCst) {
                return c.report(&terminated(&sess.shared));
            }
            // a dropped database's conflict, or one in a subtransaction,
            // ends the session
            if e.code == sqlstate::QUERY_CANCELED
                && let Some(f) = sess.fatal_conflict()
            {
                return c.report(&f);
            }
            // ProcessInterrupts' ClientConnectionLost: nobody to tell; the
            // session ends and its locks go with it.
            if e.code == sqlstate::QUERY_CANCELED && sess.flags.client_gone.load(Ordering::SeqCst) {
                return c.report(&report!(
                    Fatal,
                    sqlstate::CONNECTION_FAILURE,
                    "connection to client lost"
                ));
            }
            if e.code == sqlstate::QUERY_CANCELED && sess.flags.xact_timeout.load(Ordering::SeqCst)
            {
                // raised where the statement was (a lock wait's CONTEXT, the
                // LINE of its query)
                let mut f = xact_timeout();
                (f.position, f.context) = (e.position, e.context.clone());
                return c.report(&f);
            }
            // errfinish's PANIC: the client gets it, then the process
            // aborts and the postmaster restarts into crash recovery.
            if e.severity == Severity::Panic {
                crate::crash(&sess.shared, "server process", sess.pid);
                return c.report(&e);
            }
            sess.error(&mut c.out, e);
            // elog.c send_message_to_frontend flushes every error, so a
            // pipelining client sees it before its Sync (psql's \getresults).
            c.flush()?;
            // PostgresMain: after an error while reading a message
            if sess.lost_sync {
                return c.report(&report!(
                    Fatal,
                    sqlstate::PROTOCOL_VIOLATION,
                    "terminating connection because protocol synchronization was lost"
                ));
            }
            if extended {
                ignore_till_sync = true;
            }
        }
    }
}

/// A caught panic as the ERROR a failed `elog(ERROR, ...)` would send.
pub(crate) fn panic_error(p: &(dyn std::any::Any + Send)) -> PgError {
    // `check_stack_depth_unwind`
    if let Some(e) = p.downcast_ref::<PgError>() {
        return e.clone();
    }
    let msg = p
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    error!(sqlstate::INTERNAL_ERROR, "%s", msg)
}

/// The keepalive state of a TCP client socket (pqcomm.c `Port`'s
/// `keepalives_*`, `default_keepalives_*`, `tcp_user_timeout`).
pub struct Ka {
    fd: RawFd,
    /// What was set (0: the system default stands); the GUC values last applied.
    seen: [i32; 4],
    want: [i32; 4],
    /// The system default of each, read on demand (0: not read, -1: unknown).
    default: [i32; 4],
}

impl Ka {
    pub fn new(fd: RawFd) -> Ka {
        Ka {
            fd,
            seen: [0; 4],
            want: [-1; 4],
            default: [0; 4],
        }
    }

    fn log_err(log: &mut Vec<PgError>, i: usize, how: &str, e: Option<io::Error>) {
        let name = crate::sockopt::OPT_NAMES[i];
        log.push(match e {
            Some(e) => report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "%s(%s) failed: %m",
                how,
                name,
                crate::auth::strerror(&e)
            ),
            None => report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "%s(%s) not supported",
                how,
                name
            ),
        });
    }

    /// pq_getkeepalives*: the value the socket has now.
    fn get(&mut self, i: usize, log: &mut Vec<PgError>) -> i32 {
        if !crate::sockopt::supported(i) {
            return 0;
        }
        if self.seen[i] != 0 {
            return self.seen[i];
        }
        if self.default[i] == 0 {
            self.default[i] = crate::sockopt::get(self.fd, i).unwrap_or_else(|e| {
                Self::log_err(log, i, "getsockopt", Some(e));
                -1
            });
        }
        self.default[i]
    }

    /// pq_setkeepalives*; a failure is logged.
    fn set(&mut self, i: usize, v: i32, log: &mut Vec<PgError>) {
        if v == self.seen[i] {
            return;
        }
        if !crate::sockopt::supported(i) {
            return Self::log_err(log, i, "setsockopt", None);
        }
        if self.default[i] <= 0 && self.get(i, log) < 0 {
            return;
        }
        let v = if v == 0 { self.default[i] } else { v };
        match crate::sockopt::set(self.fd, i, v) {
            Ok(()) => self.seen[i] = v,
            Err(e) => Self::log_err(log, i, "setsockopt", Some(e)),
        }
    }
}

impl Session {
    /// `assign_tcp_keepalives_*` / `assign_tcp_user_timeout`: apply the four
    /// settings to the client socket when they changed, and keep what SHOW
    /// reports current. Runs at statement starts (like
    /// [`Self::sync_xact_timeout`]: guc has no assign hooks to reach the socket).
    pub(crate) fn sync_keepalives(&mut self) {
        let Some(mut ka) = self.ka.take() else { return };
        let want = self.stmt_settings().keepalives;
        if want != ka.want {
            let mut log = Vec::new();
            for (i, v) in want.into_iter().enumerate() {
                ka.set(i, v, &mut log);
            }
            ka.want = want;
            self.guc.ka_shown = [0, 1, 2, 3].map(|i| ka.get(i, &mut log));
            for e in &log {
                self.log.log(e);
            }
        }
        self.ka = Some(ka);
    }
}

/// `log_statement_stats` read before the message runs (postgres.c
/// save_log_statement_stats + ResetUsage).
fn stats_start(sess: &Session) -> Option<crate::rusage::Usage> {
    sess.stmt_settings()
        .log_statement_stats
        .then(crate::rusage::Usage::now)
}

/// `ShowUsage(title)` when [`stats_start`] took a snapshot.
fn stats_show(sess: &Session, u: Option<crate::rusage::Usage>, title: &str) {
    if let Some(u) = u {
        sess.log.log(&u.show(title));
    }
}

#[cfg(test)]
mod tests {
    /// pq_setkeepalives*: the values reach the socket (getsockopt), 0 puts
    /// the system default back, an option the OS lacks is refused.
    #[test]
    fn keepalive_options_reach_the_socket() {
        use crate::sockopt;
        use std::os::fd::AsRawFd;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let fd = c.as_raw_fd();
        let mut ka = super::Ka::new(fd);
        let mut log = Vec::new();
        let defaults = [0, 1, 2].map(|i| ka.get(i, &mut log));
        for (i, v) in [(0, 61), (1, 7), (2, 4)] {
            ka.set(i, v, &mut log);
            assert_eq!(sockopt::get(fd, i).unwrap(), v);
            assert_eq!(ka.get(i, &mut log), v);
        }
        for (i, d) in defaults.into_iter().enumerate() {
            ka.set(i, 0, &mut log);
            assert_eq!(sockopt::get(fd, i).unwrap(), d);
            assert_eq!(ka.get(i, &mut log), d);
        }
        ka.set(3, 5000, &mut log);
        if cfg!(target_os = "linux") {
            assert_eq!(sockopt::get(fd, 3).unwrap(), 5000);
            assert!(log.is_empty());
        } else {
            assert_eq!(ka.get(3, &mut log), 0);
            assert_eq!(log.len(), 1);
        }
    }

    #[test]
    fn panic_becomes_internal_error() {
        let p = std::panic::catch_unwind(|| panic!("boom")).unwrap_err();
        let e = super::panic_error(&*p);
        assert_eq!(e.code, super::sqlstate::INTERNAL_ERROR);
    }
}
