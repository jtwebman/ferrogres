//! The WAL sender for physical replication (replication/walsender.c): a
//! connection with `replication=true` runs replication commands
//! ([`crate::repl_gram`]) instead of SQL, and START_REPLICATION streams
//! WAL from `pg_wal` as it is flushed (CopyBoth: XLogData `w` and
//! keepalives `k` out; standby status `r` and hot standby feedback `h` in).
//!
//! The sender's latch is a pipe: the WAL writes a byte after each flush
//! ([`storage::slot::WalSndWakeup`]), so a caught-up sender sleeps in
//! `poll` on the client socket and that pipe until there is more to send.
//!
//! On a standby (cascading replication) it sends what was replayed, or
//! flushed by the walreceiver on the replay timeline
//! ([`Cluster::standby_flush`]), woken by replay and the walreceiver; when
//! that timeline ends (promotion, or replay moved on to a newer one) it
//! ends the stream there and names the next timeline.
//!
//! Synchronous replication: each standby reply may release commits
//! waiting for it ([`storage::syncrep`]).
//!
//! A `replication=database` connection is a normal session that also
//! takes replication commands ([`db_command`]); logical slots are created
//! and streamed there: START_REPLICATION ... LOGICAL sends the output
//! plugin's rows as XLogData, each batch of WAL decoded in a transaction
//! of the session (catalog access), the client's flush position moving
//! the slot's `confirmed_flush`.
//!
//! ponytail: no exported or used snapshot for CREATE_REPLICATION_SLOT
//! (SNAPSHOT 'export' / 'use'); no logical decoding on a standby.

use crate::Shared;
use crate::repl_gram::{self, Command, OptVal};
use crate::session::Conn;
use errors::{PgError, Severity, error, report, sqlstate};
use guc::Guc;
use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{self, BufRead, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use storage::Cluster;
use storage::wait_event::{self, WaitEvent, WaitSlot};
use storage::xlog::Lsn;
use wire::{BackendMessage as B, FieldDescription, FrontendMessage as F};

/// `MAX_SEND_SIZE`: XLogData payload at most 16 WAL pages.
const MAX_SEND_SIZE: u64 = 8192 * 16;
const TEXTOID: u32 = 25;
const INT8OID: u32 = 20;

/// `WalSndCtl` shutdown requests ([`storage::slot::WalSnds::stop`]).
pub const STOP_INIT: u8 = 1;
pub const STOP_DONE: u8 = 2;
pub const STOP_NOW: u8 = 3;

/// The startup packet's `replication` value: `None` for no walsender,
/// `Some(false)` physical, `Some(true)` connected to a database (logical).
pub fn replication_param(v: &str) -> Result<Option<bool>, PgError> {
    if v == "database" {
        return Ok(Some(true));
    }
    let b = types::parse_bool(v).ok_or_else(|| {
        report!(
            Fatal,
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid value for parameter \"%s\": \"%s\"",
            "replication",
            v
        )
        .hint(
            "Valid values are: \"false\", 0, \"true\", 1, \"database\".",
            vec![],
        )
    })?;
    Ok(b.then_some(false))
}

fn lsn_text(l: Lsn) -> String {
    format!("{:X}/{:08X}", l >> 32, l as u32)
}

fn col(name: &str, ty: u32) -> FieldDescription {
    FieldDescription {
        name: name.as_bytes().to_vec(),
        table_oid: 0,
        column: 0,
        type_oid: ty,
        type_size: if ty == INT8OID { 8 } else { -1 },
        type_modifier: -1,
        format: 0,
    }
}

/// `DestRemoteSimple`: a one-row result set.
fn send_row<S: Read + Write>(c: &mut Conn<S>, cols: &[(&str, u32)], vals: Vec<Option<String>>) {
    c.send(B::RowDescription(
        cols.iter().map(|(n, t)| col(n, *t)).collect(),
    ));
    c.send(B::DataRow(
        vals.into_iter()
            .map(|v| v.map(String::into_bytes))
            .collect(),
    ));
}

fn complete<S: Read + Write>(c: &mut Conn<S>, tag: &str) {
    c.send(B::CommandComplete(tag.as_bytes().to_vec()));
}

/// `GetFlushRecPtr` on a primary, `GetStandbyFlushRecPtr` on a standby
/// (`am_cascading_walsender`): `(position, timeline, cascading)`.
fn flush_ptr(cluster: &Cluster) -> Result<(Lsn, u32, bool), PgError> {
    if cluster.in_recovery() {
        let (l, t) = cluster.standby_flush();
        return Ok((l, t, true));
    }
    let (l, t, ..) = cluster.wal_flush_info()?;
    Ok((l, t, false))
}

/// The walsender's state, removed from the shared tables however it ends
/// (`WalSndKill`, `ReplicationSlotShmemExit`).
pub(crate) struct Sender {
    shared: Arc<Shared>,
    cluster: Arc<Cluster>,
    pid: i32,
    /// The session user's pg_authid oid.
    role: u32,
    guc: Guc,
    wake_rx: UnixStream,
    /// The config reload ([`Shared::reloads`]) `guc` has seen.
    reloads: u64,
    /// A database walsender's session flags (terminate) and database name.
    flags: Option<Arc<crate::Flags>>,
    dbname: Option<String>,
    /// CREATE_REPLICATION_SLOT's exported snapshot until the next command:
    /// the transaction holding its xmin and its file.
    export: Option<(storage::Transaction, String)>,
    /// Its wait event (a database walsender's is its session's).
    wait: WaitSlot,
    /// `shutdown_request_timestamp` (0: none yet), whether the final
    /// `COPY 0` was queued (`shutdown_stream_done_queued`), and whether
    /// `wal_sender_shutdown_timeout` ended streaming (the connection
    /// then ends without another message).
    shutdown_at: Cell<i64>,
    done_queued: Cell<bool>,
    forced: Cell<bool>,
}

impl Sender {
    /// snapbuild.c `SnapBuildClearExportedSnapshot`.
    fn clear_export(&mut self) {
        if let Some((tx, file)) = self.export.take() {
            drop(tx);
            let _ = self.cluster.smgr.remove_file(&file);
        }
    }
}

/// A database walsender's next command arrived: an exported snapshot goes
/// (`exec_replication_command`, SQL commands too).
pub(crate) fn clear_export(sess: &mut crate::session::Session) {
    if let Some(s) = sess.walsender.as_mut() {
        s.clear_export();
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.clear_export();
        self.cluster.wal_wakeup().unregister(self.pid);
        self.cluster.slots.cleanup(&self.cluster.smgr, self.pid);
        self.cluster.walsnds.remove(self.pid);
        self.shared.stats.remove_backend(self.pid);
    }
}

/// `PostgresMain` for a physical walsender, after authentication:
/// `InitPostgres`' walsender checks, then replication commands until the
/// client leaves.
pub(crate) fn run<S: Read + Write>(
    c: &mut Conn<S>,
    shared: &Arc<Shared>,
    (user, role, superuser, rolreplication): (&str, u32, bool, bool),
    options: &[(String, String)],
    client: Option<std::net::SocketAddr>,
) -> io::Result<()> {
    c.log.with(|x| x.backend = "walsender");
    let fatal = |c: &mut Conn<S>, e: PgError| {
        let mut e = e;
        e.severity = Severity::Fatal;
        c.report(&e)
    };
    if !superuser && !rolreplication {
        return fatal(
            c,
            error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to start WAL sender"
            )
            .detail(
                "Only roles with the %s attribute may start a WAL sender process.",
                errors::args!["REPLICATION"],
            ),
        );
    }
    let reloads = shared.reloads.load(Ordering::SeqCst);
    let mut guc = (*shared.guc()).clone();
    if let Err(e) = guc.start_backend(user, superuser, options, "SQL_ASCII") {
        return fatal(c, e);
    }
    let cluster = shared.cluster();
    let pid = c.pid;
    // InitWalSenderSlot (proc.c InitProcess for a walsender)
    let max = guc.int("max_wal_senders").max(0) as usize;
    if !cluster.walsnds.add(pid, max) {
        return fatal(
            c,
            error!(
                sqlstate::TOO_MANY_CONNECTIONS,
                "number of requested standby connections exceeds \"max_wal_senders\" (currently %d)",
                max as i32
            ),
        );
    }
    let rx = wal_latch(&cluster, pid)?;
    let mut s = Sender {
        shared: shared.clone(),
        cluster,
        pid,
        role,
        guc,
        wake_rx: rx,
        reloads,
        flags: None,
        dbname: None,
        export: None,
        wait: WaitSlot::default(),
        shutdown_at: Cell::new(0),
        done_queued: Cell::new(false),
        forced: Cell::new(false),
    };
    if shared.shutting_down.load(Ordering::SeqCst)
        || s.cluster.walsnds.stop.load(Ordering::SeqCst) > 0
    {
        return c.report(&report!(
            Fatal,
            sqlstate::CANNOT_CONNECT_NOW,
            "the database system is shutting down"
        ));
    }
    // pgstat_bestart
    let now = types::datetime::current_timestamp();
    shared.stats.set_backend(pid, |b| {
        b.user = role;
        b.application_name = s.guc.str("application_name").to_string();
        b.backend_start = now;
        b.state = "idle";
        b.state_change = now;
        b.client = client.map(|a| (a.ip().to_string(), a.port() as i32));
        b.aux = "walsender";
        b.wait = s.wait.clone();
    });
    for (name, value) in s.guc.begin_reporting() {
        c.send(B::ParameterStatus {
            name: name.into(),
            value: value.into(),
        });
    }
    let key = crate::session::random_bytes(if c.proto >= wire::PROTOCOL_3_2 { 32 } else { 4 })?;
    c.send(B::BackendKeyData { pid, key });
    command_loop(c, &mut s)
}

/// The read end of a pipe the WAL writes to after each flush.
fn wal_latch(cluster: &Cluster, pid: i32) -> io::Result<UnixStream> {
    let (tx, rx) = UnixStream::pair()?;
    tx.set_nonblocking(true)?;
    rx.set_nonblocking(true)?;
    cluster.wal_wakeup().register(
        pid,
        Box::new(move || {
            let _ = (&tx).write(&[0]);
        }),
    );
    Ok(rx)
}

/// `InitWalSenderSlot` and `InitPostgres`' walsender check for a
/// `replication=database` session.
pub(crate) fn db_sender(
    shared: &Arc<Shared>,
    sess: &crate::session::Session,
    dbname: &str,
) -> Result<Box<Sender>, PgError> {
    let cluster = shared.cluster();
    let max = sess.guc.int("max_wal_senders").max(0) as usize;
    if !cluster.walsnds.add(sess.pid, max) {
        return Err(report!(
            Fatal,
            sqlstate::TOO_MANY_CONNECTIONS,
            "number of requested standby connections exceeds \"max_wal_senders\" (currently %d)",
            max as i32
        ));
    }
    let wake_rx = wal_latch(&cluster, sess.pid).map_err(io_err)?;
    shared.stats.set_backend(sess.pid, |b| b.aux = "walsender");
    let role = sess
        .catalog
        .authid_by_name(&sess.auth_user)
        .map_or(0, |a| a.oid);
    Ok(Box::new(Sender {
        shared: shared.clone(),
        cluster,
        pid: sess.pid,
        role,
        guc: sess.guc.clone(),
        wake_rx,
        reloads: sess.reloads,
        flags: Some(sess.flags.clone()),
        dbname: Some(dbname.to_string()),
        export: None,
        wait: sess.wait.clone(),
        shutdown_at: Cell::new(0),
        done_queued: Cell::new(false),
        forced: Cell::new(false),
    }))
}

/// A replication command of a `replication=database` session
/// (`exec_replication_command`). `Ok(false)`: the connection is over.
pub(crate) fn db_command<S: Read + Write>(
    c: &mut Conn<S>,
    sess: &mut crate::session::Session,
    q: &str,
) -> Result<bool, PgError> {
    let Some(mut s) = sess.walsender.take() else {
        return Ok(true);
    };
    s.guc = sess.guc.clone();
    let r = exec_command(c, &mut s, Some(&mut *sess), q);
    sess.walsender = Some(s);
    Ok(matches!(r?, Flow::Continue))
}

/// `f` in a transaction of the session (started and committed here
/// unless a transaction block is open).
fn in_xact<R>(
    sess: &mut crate::session::Session,
    f: impl FnOnce(&query::exec::typeio::IoCx) -> Result<R, PgError>,
) -> Result<R, PgError> {
    sess.start_xact_command();
    let r = sess.with_query_ctx(|ctx| f(&query::io_cx(ctx)));
    if r.is_ok() {
        sess.finish_xact_command()?;
    }
    r
}

fn terminating() -> PgError {
    report!(
        Fatal,
        sqlstate::ADMIN_SHUTDOWN,
        "terminating connection due to administrator command"
    )
}

/// Waits for a client message or the latch, showing wait event `ev`;
/// `false`: the latch.
fn wait<S: Read + Write>(c: &Conn<S>, s: &Sender, ms: i32, ev: WaitEvent) -> io::Result<bool> {
    if !c.r.buffer().is_empty() {
        return Ok(true);
    }
    let _w = (ms != 0).then(|| s.wait.start(ev));
    let (msg, woken) = crate::signals::wait_readable(c.fd, s.wake_rx.as_raw_fd(), ms)?;
    // (a poll for replies leaves the latch set: the loop's sleep sees it,
    // after rereading the shutdown request it may stand for)
    if woken && ms != 0 {
        let mut b = [0; 64];
        while matches!((&s.wake_rx).read(&mut b), Ok(n) if n > 0) {}
    }
    Ok(msg)
}

fn command_loop<S: Read + Write>(c: &mut Conn<S>, s: &mut Sender) -> io::Result<()> {
    let mut ignore_till_sync = false;
    let mut ready = true;
    loop {
        if ready {
            report_idle(s);
            c.send(B::ReadyForQuery(wire::TransactionStatus::Idle));
            c.flush()?;
            ready = false;
        }
        // HandleWalSndInitStopping: an idle walsender is told to go
        loop {
            let stop = s.cluster.walsnds.stop.load(Ordering::SeqCst);
            if stop > 0 || s.shared.quit.load(Ordering::SeqCst) {
                return c.report(&report!(
                    Fatal,
                    sqlstate::ADMIN_SHUTDOWN,
                    "terminating connection due to administrator command"
                ));
            }
            if wait(c, s, -1, wait_event::CLIENT_READ)? {
                break;
            }
        }
        let msg = match wire::read_frontend(&mut c.r) {
            Ok(m) => m,
            Err(wire::Error::Report(e)) if e.severity < Severity::Fatal => {
                error_reply(c, &e);
                ready = true;
                continue;
            }
            Err(wire::Error::Report(e)) => return c.report(&e),
            Err(_) => return Ok(()),
        };
        match msg {
            F::Query(q) => {
                let q = String::from_utf8_lossy(&q).into_owned();
                match exec_command(c, s, None, &q) {
                    Ok(Flow::Continue) => {}
                    Ok(Flow::Exit) => return c.flush(),
                    Err(e) if e.severity >= Severity::Fatal => return c.report(&e),
                    Err(e) => error_reply(c, &e),
                }
                ready = true;
            }
            F::Terminate => return Ok(()),
            F::Sync => {
                ignore_till_sync = false;
                ready = true;
            }
            F::Flush => c.flush()?,
            F::CopyData(_) | F::CopyDone | F::CopyFail(_) => {}
            F::FunctionCall { .. } => {
                error_reply(
                    c,
                    &error!(
                        sqlstate::PROTOCOL_VIOLATION,
                        "fastpath function calls not supported in a replication connection"
                    ),
                );
                ready = true;
            }
            _ => {
                if !ignore_till_sync {
                    error_reply(
                        c,
                        &error!(
                            sqlstate::PROTOCOL_VIOLATION,
                            "extended query protocol not supported in a replication connection"
                        ),
                    );
                    c.flush()?;
                }
                ignore_till_sync = true;
            }
        }
    }
}

fn error_reply<S: Read + Write>(c: &mut Conn<S>, e: &PgError) {
    c.log.log(e);
    c.send(B::from_error(e));
}

fn report_idle(s: &Sender) {
    let now = types::datetime::current_timestamp();
    s.shared.stats.set_backend(s.pid, |b| {
        b.state = "idle";
        b.state_change = now;
    });
}

enum Flow {
    Continue,
    Exit,
}

/// `exec_replication_command` (`sess`: a database walsender's session).
fn exec_command<S: Read + Write>(
    c: &mut Conn<S>,
    s: &mut Sender,
    sess: Option<&mut crate::session::Session>,
    q: &str,
) -> Result<Flow, PgError> {
    if s.cluster.walsnds.stop.load(Ordering::SeqCst) > 0 {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot execute new commands while WAL sender is in stopping mode"
        ));
    }
    if !repl_gram::is_replication_command(q) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot execute SQL commands in WAL sender for physical replication"
        ));
    }
    let cmd = repl_gram::parse(q)?;
    let now = types::datetime::current_timestamp();
    s.shared.stats.set_backend(s.pid, |b| {
        b.state = "active";
        b.query = q.to_string();
        b.query_start = now;
        b.state_change = now;
    });
    if s.guc.bool("log_replication_commands") {
        c.log.log(&report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "received replication command: %s",
            q
        ));
    }
    let tag = match cmd {
        Command::IdentifySystem => {
            let (flush, tli, _) = flush_ptr(&s.cluster)?;
            send_row(
                c,
                &[
                    ("systemid", TEXTOID),
                    ("timeline", INT8OID),
                    ("xlogpos", TEXTOID),
                    ("dbname", TEXTOID),
                ],
                vec![
                    Some(s.cluster.control.system_identifier.to_string()),
                    Some(tli.to_string()),
                    Some(lsn_text(flush)),
                    s.dbname.clone(),
                ],
            );
            "IDENTIFY_SYSTEM"
        }
        Command::ReadReplicationSlot(name) => {
            let slot = s
                .cluster
                .slots
                .list()
                .into_iter()
                .find(|x| x.name() == name);
            let mut vals = vec![None, None, None];
            if let Some(sl) = slot {
                if sl.database() != 0 {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot use %s with a logical replication slot", "READ_REPLICATION_SLOT"
                    ));
                }
                vals[0] = Some("physical".to_string());
                if sl.restart_lsn() != 0 {
                    // tliOfPointInHistory of the slot's position
                    let (_, tli, _) = flush_ptr(&s.cluster)?;
                    let at = sl.restart_lsn();
                    let hist = storage::standby::read_history(&s.cluster.smgr, tli);
                    let tli = hist.iter().find(|h| at < h.1).map_or(tli, |h| h.0);
                    vals[1] = Some(lsn_text(at));
                    vals[2] = Some(tli.to_string());
                }
            }
            send_row(
                c,
                &[
                    ("slot_type", TEXTOID),
                    ("restart_lsn", TEXTOID),
                    ("restart_tli", INT8OID),
                ],
                vals,
            );
            "READ_REPLICATION_SLOT"
        }
        Command::Show(name) if name.eq_ignore_ascii_case("all") => {
            // ShowAllGUCConfig
            let cat = s.shared.catalogs().shared()?;
            let read_all = cat.has_privs_of_role(s.role, catalog::ROLE_PG_READ_ALL_SETTINGS);
            c.send(B::RowDescription(
                ["name", "setting", "description"]
                    .iter()
                    .map(|n| col(n, TEXTOID))
                    .collect(),
            ));
            for (n, v, d) in s.guc.show_all(read_all) {
                c.send(B::DataRow(vec![
                    Some(n.as_bytes().to_vec()),
                    Some(v.into_bytes()),
                    Some(d.as_bytes().to_vec()),
                ]));
            }
            "SHOW"
        }
        Command::Show(name) => {
            let (name, value) = s.guc.show(&name)?;
            send_row(c, &[(&name, TEXTOID)], vec![Some(value)]);
            "SHOW"
        }
        Command::TimelineHistory(tli) => {
            let name = format!("{tli:08X}.history");
            let path = format!("pg_wal/{name}");
            let smgr = &s.cluster.smgr;
            let len = smgr.stat_len(&path).unwrap_or(0) as usize;
            let content = smgr.read_file(&path, len)?;
            c.send(B::RowDescription(vec![
                col("filename", TEXTOID),
                col("content", TEXTOID),
            ]));
            c.send(B::DataRow(vec![Some(name.into_bytes()), Some(content)]));
            "TIMELINE_HISTORY"
        }
        Command::CreateSlot {
            name,
            temporary,
            plugin,
            options,
        } => {
            let o = create_slot_options(&options, plugin.is_some())?;
            if let Some(plugin) = plugin {
                create_logical(c, s, sess, (&name, temporary, &plugin), o)?;
                return Ok(Flow::Continue);
            }
            let reserve = o.reserve_wal;
            query::exec::slotfuncs::check_slot_requirements(&s.guc)?;
            // ReplicationSlotReserveWal: a standby's replay position
            let redo = match reserve {
                true if s.cluster.in_recovery() => Some(s.cluster.standby_flush().0),
                true => Some(s.cluster.wal_flush_info()?.3),
                false => None,
            };
            let max = s.guc.int("max_replication_slots").max(0) as usize;
            let smgr = &s.cluster.smgr;
            (s.cluster.slots).create(smgr, (&name, temporary), max, redo, s.pid)?;
            if !temporary {
                s.cluster.slots.release(&name, s.pid);
            }
            send_row(
                c,
                &[
                    ("slot_name", TEXTOID),
                    ("consistent_point", TEXTOID),
                    ("snapshot_name", TEXTOID),
                    ("output_plugin", TEXTOID),
                ],
                vec![Some(name), Some(lsn_text(0)), None, None],
            );
            "CREATE_REPLICATION_SLOT"
        }
        Command::DropSlot { name, wait } => {
            // ReplicationSlotDrop(name, !wait): WAIT waits for an active
            // slot to be released
            loop {
                match s.cluster.slots.drop_slot(&s.cluster.smgr, &name, s.pid) {
                    Err(e) if wait && e.code == sqlstate::OBJECT_IN_USE => {
                        if s.flags.as_ref().is_some_and(|f| {
                            f.cancel.load(Ordering::SeqCst) || f.terminate.load(Ordering::SeqCst)
                        }) {
                            return Err(error!(
                                sqlstate::QUERY_CANCELED,
                                "canceling statement due to user request"
                            ));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    r => break r?,
                }
            }
            if let Some(h) = (sess.as_ref()).and_then(|x| x.query.stats_hub.clone()) {
                h.reset_slot(&name, false);
            }
            "DROP_REPLICATION_SLOT"
        }
        Command::AlterSlot(name, options) => {
            alter_slot(s, &name, &options)?;
            "ALTER_REPLICATION_SLOT"
        }
        Command::BaseBackup(options) => {
            // SendBaseBackup: not with pg_backup_start's backup running
            if sess
                .as_ref()
                .is_some_and(|x| x.query.backup.borrow().is_some())
            {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "a backup is already in progress in this session"
                ));
            }
            // bbsink_server_new's check, for TARGET 'server'
            let may_write = || {
                let cat = s.shared.catalogs().shared()?;
                Ok(cat.has_privs_of_role(s.role, catalog::ROLE_PG_WRITE_SERVER_FILES))
            };
            let canceled = || (s.flags.as_ref()).is_some_and(|f| f.cancel.load(Ordering::SeqCst));
            crate::basebackup::base_backup(
                c,
                &s.cluster,
                &s.guc,
                s.pid,
                &s.shared.stats,
                &canceled,
                &options,
                &may_write,
            )?;
            s.cluster.walsnds.update(s.pid, |w| w.state = "startup");
            "BASE_BACKUP"
        }
        Command::UploadManifest => return Err(not_yet("UPLOAD_MANIFEST")),
        Command::StartReplication {
            logical: true,
            slot,
            start,
            options,
            ..
        } => {
            let Some(sess) = sess else {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "logical decoding requires a database connection"
                ));
            };
            let slot = slot.unwrap_or_default();
            let r = start_logical(c, s, sess, &slot, start, &options);
            s.cluster.slots.release(&slot, s.pid);
            s.cluster.walsnds.update(s.pid, |w| w.state = "startup");
            if s.forced.get() {
                return Ok(Flow::Exit);
            }
            match r? {
                Flow::Exit => return Ok(Flow::Exit),
                Flow::Continue => {}
            }
            // "dupe, but necessary per libpqrcv_endstreaming"
            "START_REPLICATION"
        }
        Command::StartReplication {
            slot,
            start,
            timeline,
            ..
        } => {
            if let Some(n) = &slot {
                let sl = s.cluster.slots.acquire_valid(n, s.pid)?;
                if sl.database() != 0 {
                    s.cluster.slots.release(n, s.pid);
                    return Err(error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "cannot use a logical replication slot for physical replication"
                    ));
                }
                log_acquired(c, s, false, n);
            }
            let r = start_replication(c, s, slot.as_deref(), start, timeline);
            if let Some(n) = &slot {
                s.cluster.slots.release(n, s.pid);
            }
            s.cluster.walsnds.update(s.pid, |w| w.state = "startup");
            if s.forced.get() {
                return Ok(Flow::Exit);
            }
            match r? {
                Flow::Exit => return Ok(Flow::Exit),
                Flow::Continue => {}
            }
            // "dupe, but necessary per libpqrcv_endstreaming"
            "START_REPLICATION"
        }
    };
    complete(c, tag);
    Ok(Flow::Continue)
}

// ponytail: no stock msgid says "not implemented"; this follows the
// project's "function %s is not implemented yet".
fn not_yet(what: &str) -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "function %s is not implemented yet",
        what.to_string()
    )
}

/// CREATE_REPLICATION_SLOT's options.
#[derive(Default)]
struct SlotOptions {
    reserve_wal: bool,
    /// "export" (the default), "use" or "nothing".
    snapshot: Option<String>,
    two_phase: bool,
    failover: bool,
}

/// `defGetBoolean`.
fn opt_bool(name: &str, v: &OptVal) -> Result<bool, PgError> {
    let b = match v {
        OptVal::None => Some(true),
        OptVal::Int(n) if *n <= 1 => Some(*n == 1),
        OptVal::Str(s) => types::parse_bool(s),
        OptVal::Int(_) => None,
    };
    b.ok_or_else(|| {
        error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a Boolean value",
            name.to_string()
        )
    })
}

/// `parseCreateReplSlotOptions`.
fn create_slot_options(
    options: &[(String, OptVal)],
    logical: bool,
) -> Result<SlotOptions, PgError> {
    let mut o = SlotOptions::default();
    let mut given = [false; 4];
    for (name, v) in options {
        let dup = || error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options");
        let (i, ok) = match name.as_str() {
            "snapshot" => (0, logical),
            "reserve_wal" => (1, !logical),
            "two_phase" => (2, logical),
            "failover" => (3, logical),
            _ => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized option: %s",
                    name.clone()
                ));
            }
        };
        if given[i] || !ok {
            return Err(dup());
        }
        given[i] = true;
        match i {
            0 => {
                let action = match v {
                    OptVal::Str(s) => s.clone(),
                    OptVal::Int(n) => n.to_string(),
                    OptVal::None => {
                        return Err(error!(
                            sqlstate::SYNTAX_ERROR,
                            "%s requires a parameter",
                            name.clone()
                        ));
                    }
                };
                if !matches!(action.as_str(), "export" | "nothing" | "use") {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "unrecognized value for %s option \"%s\": \"%s\"",
                        "CREATE_REPLICATION_SLOT",
                        name.clone(),
                        action
                    ));
                }
                o.snapshot = Some(action);
            }
            1 => o.reserve_wal = opt_bool(name, v)?,
            2 => o.two_phase = opt_bool(name, v)?,
            _ => o.failover = opt_bool(name, v)?,
        }
    }
    Ok(o)
}

/// CREATE_REPLICATION_SLOT ... LOGICAL (`CreateReplicationSlot`'s
/// logical branch) and its result row.
fn create_logical<S: Read + Write>(
    c: &mut Conn<S>,
    s: &mut Sender,
    sess: Option<&mut crate::session::Session>,
    (name, temporary, plugin): (&str, bool, &str),
    o: SlotOptions,
) -> Result<(), PgError> {
    query::exec::slotfuncs::check_slot_requirements(&s.guc)?;
    let Some(sess) = sess else {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "logical decoding requires a database connection"
        ));
    };
    let in_block = sess.xact.is_block();
    match o.snapshot.as_deref().unwrap_or("export") {
        "export" if in_block => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "%s must not be called inside a transaction",
                "CREATE_REPLICATION_SLOT ... (SNAPSHOT 'export')"
            ));
        }
        "use" if !in_block => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "%s must be called inside a transaction",
                "CREATE_REPLICATION_SLOT ... (SNAPSHOT 'use')"
            ));
        }
        "use" => {
            let what = "CREATE_REPLICATION_SLOT ... (SNAPSHOT 'use')";
            let fail = |m: &'static str| {
                Err(errors::PgError::new(
                    errors::Severity::Error,
                    sqlstate::INTERNAL_ERROR,
                    m,
                    errors::args![what],
                ))
            };
            if sess.guc.enum_str("transaction_isolation") != "repeatable read" {
                return fail("%s must be called in REPEATABLE READ isolation mode transaction");
            }
            if !sess.guc.bool("transaction_read_only") {
                return fail("%s must be called in a read-only transaction");
            }
            if sess.xact.snapshot_set() {
                return fail("%s must be called before any query");
            }
            if sess.xact.is_sub() {
                return fail("%s must not be called in a subtransaction");
            }
        }
        _ => {}
    }
    let flags = (temporary, o.two_phase, o.failover);
    let (at, snap) = in_xact(sess, |io| {
        query::exec::logicalfuncs::create_logical_slot(io, name, plugin, flags)
    })?;
    let mut snapshot_name = None;
    match o.snapshot.as_deref().unwrap_or("export") {
        "use" => sess.xact.import_snapshot(snap)?,
        "export" => snapshot_name = Some(export_snapshot(c, s, sess, &snap)?),
        _ => {}
    }
    send_row(
        c,
        &[
            ("slot_name", TEXTOID),
            ("consistent_point", TEXTOID),
            ("snapshot_name", TEXTOID),
            ("output_plugin", TEXTOID),
        ],
        vec![
            Some(name.to_string()),
            Some(lsn_text(at)),
            snapshot_name,
            Some(plugin.to_string()),
        ],
    );
    complete(c, "CREATE_REPLICATION_SLOT");
    Ok(())
}

/// snapbuild.c `SnapBuildExportSnapshot`: `snap` exported from a
/// REPEATABLE READ READ ONLY transaction kept until the next command.
fn export_snapshot<S: Read + Write>(
    c: &Conn<S>,
    s: &mut Sender,
    sess: &crate::session::Session,
    snap: &storage::Snapshot,
) -> Result<String, PgError> {
    let tx = storage::Transaction::start_at(&s.cluster, types::datetime::current_timestamp());
    tx.set_pid(s.pid);
    tx.set_database(sess.catalog.db.oid);
    tx.import_snapshot(snap);
    let files = std::cell::RefCell::new(Vec::new());
    let who = (s.pid, sess.catalog.db.oid, 2, true);
    let name = query::snapmgr::export(&tx, snap, who, &files)?;
    s.export = files.into_inner().pop().map(|f| (tx, f));
    let n = snap.xip.len() as u64;
    let mut e = report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "exported logical decoding snapshot"
    );
    e.message = errors::Msg::plural(
        "exported logical decoding snapshot: \"%s\" with %u transaction ID",
        "exported logical decoding snapshot: \"%s\" with %u transaction IDs",
        n,
        errors::args![name.clone(), n as u32],
    );
    c.log.log(&e);
    Ok(name)
}

/// `AlterReplicationSlot` / `ReplicationSlotAlter`.
fn alter_slot(s: &Sender, name: &str, options: &[(String, OptVal)]) -> Result<(), PgError> {
    let (mut failover, mut two_phase) = (None, None);
    for (n, v) in options {
        let slot = match n.as_str() {
            "failover" => &mut failover,
            "two_phase" => &mut two_phase,
            _ => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized option: %s",
                    n.clone()
                ));
            }
        };
        if slot.is_some() {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "conflicting or redundant options"
            ));
        }
        *slot = Some(opt_bool(n, v)?);
    }
    // ReplicationSlotAcquire(nowait = false): a slot in use (its walsender
    // still ending after the subscription was disabled) is waited for
    // ponytail: polled every 10 ms, no condition variable
    let sl = loop {
        match s.cluster.slots.acquire(name, s.pid) {
            Err(e)
                if e.code == sqlstate::OBJECT_IN_USE
                    && !s.flags.as_ref().is_some_and(|f| {
                        f.terminate.load(Ordering::SeqCst) || f.cancel.load(Ordering::SeqCst)
                    }) =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            r => break r?,
        }
    };
    let r = (|| {
        if sl.database() == 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot use %s with a physical replication slot", "ALTER_REPLICATION_SLOT"
            ));
        }
        if failover == Some(true) && sl.temporary() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot enable failover for a temporary replication slot"
            ));
        }
        (s.cluster.slots).alter(&s.cluster.smgr, name, failover, two_phase)
    })();
    s.cluster.slots.release(name, s.pid);
    r
}

/// slot.c `ReplicationSlotAcquire`'s report in a walsender.
fn log_acquired<S: Read + Write>(c: &Conn<S>, s: &Sender, logical: bool, name: &str) {
    let mut e = match logical {
        true => report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "acquired logical replication slot \"%s\"",
            name
        ),
        false => report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "acquired physical replication slot \"%s\"",
            name
        ),
    };
    if !s.guc.bool("log_replication_commands") {
        e.severity = errors::Severity::Debug1;
    }
    c.log.log(&e);
}

/// `StartLogicalReplication`: the slot's plugin output as XLogData from
/// `start` (or its `confirmed_flush`) on, until the client ends the copy.
fn start_logical<S: Read + Write>(
    c: &mut Conn<S>,
    s: &mut Sender,
    sess: &mut crate::session::Session,
    slot: &str,
    start: Lsn,
    options: &[(String, Option<String>)],
) -> Result<Flow, PgError> {
    query::exec::slotfuncs::check_slot_requirements(&s.guc)?;
    let sl = s.cluster.slots.acquire_valid(slot, s.pid)?;
    if sl.database() == 0 {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot use physical replication slot for logical decoding"
        ));
    }
    log_acquired(c, s, true, slot);
    if sl.database() != sess.catalog.db.oid {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "replication slot \"%s\" was not created in this database", slot
        ));
    }
    if s.cluster.in_recovery() {
        return Err(not_yet("logical decoding on a standby"));
    }
    // CreateDecodingContext
    let confirmed = sl.confirmed_flush();
    if start != 0 && start < confirmed {
        c.log.log(&report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "%X/%08X has been already streamed, forwarding to %X/%08X",
            (start >> 32) as u32,
            start as u32,
            (confirmed >> 32) as u32,
            confirmed as u32
        ));
    }
    let mut d = in_xact(sess, |io| {
        query::exec::logicalfuncs::Decoding::new(io, &sl, Some(options))
    })?;
    d.set_start(start);
    let restart = sl.restart_lsn();
    c.log.log(
        &report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "starting logical decoding for slot \"%s\"",
            slot
        )
        .detail(
            "Streaming transactions committing after %X/%08X, reading WAL from %X/%08X.",
            errors::args![
                (confirmed.max(start) >> 32) as u32,
                confirmed.max(start) as u32,
                (restart >> 32) as u32,
                restart as u32
            ],
        ),
    );
    let app = s.guc.str("application_name").to_string();
    s.cluster.walsnds.update(s.pid, |w| {
        w.state = "catchup";
        w.sent = restart;
        w.application_name = app;
    });
    c.send(B::CopyBothResponse(wire::CopyResponse {
        format: 0,
        column_formats: vec![],
    }));
    c.flush().map_err(io_err)?;
    let mut st = Stream {
        slot: Some(slot),
        logical: true,
        db: sess.catalog.db.oid,
        cascading: false,
        tli: 0,
        seg_size: s.cluster.seg_size(),
        sent: confirmed,
        valid_upto: None,
        done_sending: false,
        done_receiving: false,
        caught_up: false,
        last_reply: 0,
        last_processing: 0,
        waiting_for_ping: false,
        lag: Lag::default(),
        prev: (0, 0, 0),
        write: 0,
        flush: 0,
        announce: true,
    };
    let mut acked = confirmed;
    let mut standby_warned = false;
    let r = stream_loop(c, s, &mut st, &mut |c, s, st, stop| {
        if stop >= STOP_INIT {
            s.cluster.walsnds.update(s.pid, |w| w.state = "stopping");
        }
        // LogicalConfirmReceivedLocation. Not saved once a shutdown
        // began: the shutdown checkpoint writes the slot before its
        // record, so confirmed_flush on disk stays the checkpoint's
        // location (CheckPointReplicationSlots is_shutdown) even though
        // the client then confirms the record too
        if st.flush > acked {
            d.confirm(&s.cluster, st.flush, stop == 0)?;
            acked = st.flush;
        }
        // WalSndWaitForWal: before reading more, a ping with where we
        // are, so an idle client replies (pg_recvlogical stops at its
        // --endpos on it)
        if st.flush < st.sent && st.write < st.sent && !st.waiting_for_ping {
            keepalive(c, st, false);
        }
        let (flushed, ..) = s.cluster.wal_flush_info()?;
        // NeedToWaitForStandbys: a failover slot's changes wait until the
        // standbys of synchronized_standby_slots have the WAL
        if d.next_lsn() < flushed
            && sl.failover()
            && !standby_slots_caught_up(c, s, flushed, &mut standby_warned)
        {
            // WAIT_FOR_STANDBY_CONFIRMATION: sleep till the next flush,
            // reply or timeout
            // ponytail: a standby's progress doesn't wake us (stock's
            // wal_confirm_rcv_cv); the next WAL flush or 10 s does
            st.caught_up = true;
            return Ok(());
        }
        if d.next_lsn() < flushed {
            // XLogSendLogical, a batch at a time between client replies
            let t0 = std::time::Instant::now();
            let mut write = |rows: Vec<(Lsn, u32, Vec<u8>)>| -> Result<(), PgError> {
                for (lsn, _, data) in rows {
                    // WalSndPrepareWrite + WalSndWriteData
                    let mut m = Vec::with_capacity(25 + data.len());
                    m.push(b'w');
                    m.extend_from_slice(&lsn.to_be_bytes());
                    m.extend_from_slice(&lsn.to_be_bytes());
                    m.extend_from_slice(&types::datetime::current_timestamp().to_be_bytes());
                    m.extend_from_slice(&data);
                    c.send(B::CopyData(m));
                    if c.out.len() >= 64 * 1024 {
                        flush(c, s)?;
                    }
                }
                Ok(())
            };
            let end = in_xact(sess, |io| {
                let end = d.run_with(
                    io,
                    flushed,
                    &mut |_, _| t0.elapsed().as_millis() >= 100,
                    Some(&mut write),
                );
                // UpdateDecodingStats
                d.report_stats(io);
                end
            })?;
            let reads = std::mem::take(&mut d.wal_reads);
            (s.cluster.walsnds.wal_reads).fetch_add(reads, Ordering::Relaxed);
            write(d.out.take())?;
            // the output plugin's reports (elog in a walsender: the log)
            for n in sess.query.notices.borrow_mut().drain(..) {
                c.log.log(&n);
            }
            st.sent = st.sent.max(end);
            let sent = st.sent;
            s.cluster.walsnds.update(s.pid, |w| w.sent = sent);
            st.lag.write(sent, types::datetime::current_timestamp());
        }
        st.caught_up = d.next_lsn() >= flushed;
        // WalSndWaitForWal pings before it sleeps too: a batch that sent
        // nothing (no published change) still moves the client's position
        if st.caught_up && st.flush < st.sent && st.write < st.sent && !st.waiting_for_ping {
            keepalive(c, st, false);
        }
        Ok(())
    });
    // the client's last reply may have come with its CopyDone
    if st.flush > acked {
        let stop = s.cluster.walsnds.stop.load(Ordering::SeqCst);
        d.confirm(&s.cluster, st.flush, stop == 0)?;
    }
    in_xact(sess, |io| {
        d.finish(io);
        Ok(())
    })?;
    match r? {
        Flow::Exit => return Ok(Flow::Exit),
        Flow::Continue => {}
    }
    complete(c, "COPY 0");
    Ok(Flow::Continue)
}

/// `StandbySlotsHaveCaughtup(lsn, WARNING)`: every physical slot named in
/// synchronized_standby_slots has `lsn`. Why not is logged when the wait
/// starts (`warned`), not each round.
// matches src/backend/replication/slot.c StandbySlotsHaveCaughtup
// ponytail: no ss_oldest_flush_lsn cache, no ERROR once stopping
fn standby_slots_caught_up<S: Read + Write>(
    c: &Conn<S>,
    s: &Sender,
    lsn: Lsn,
    warned: &mut bool,
) -> bool {
    let v = s.guc.str("synchronized_standby_slots");
    if v.is_empty() || s.cluster.in_recovery() {
        return true;
    }
    let slots = s.cluster.slots.list();
    const WAITING: &str =
        "Logical replication is waiting on the standby associated with replication slot \"%s\".";
    // (message, detail, hint) of the first slot not there yet; no message:
    // its standby is connected, only behind
    let mut behind = None;
    for name in v.split(',').map(|n| n.trim().trim_matches('"')) {
        let sl = slots.iter().find(|x| x.name() == name);
        let why = match sl {
            None => Some((
                sqlstate::INVALID_PARAMETER_VALUE,
                "replication slot \"%s\" specified in parameter \"%s\" does not exist",
                WAITING,
                "Create the replication slot \"%s\" or amend parameter \"%s\".",
            )),
            Some(sl) if sl.database() != 0 => Some((
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot specify logical replication slot \"%s\" in parameter \"%s\"",
                "Logical replication is waiting for correction on replication slot \"%s\".",
                "Remove the logical replication slot \"%s\" from parameter \"%s\".",
            )),
            Some(sl) if sl.invalidated() != 0 => Some((
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "physical replication slot \"%s\" specified in parameter \"%s\" has been invalidated",
                WAITING,
                "Drop and recreate the replication slot \"%s\", or amend parameter \"%s\".",
            )),
            Some(sl) if sl.restart_lsn() == 0 || sl.restart_lsn() < lsn => {
                sl.active_pid.is_none().then_some((
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "replication slot \"%s\" specified in parameter \"%s\" does not have active_pid",
                    WAITING,
                    "Start the standby associated with the replication slot \"%s\", or amend parameter \"%s\".",
                ))
            }
            Some(_) => continue,
        };
        behind = Some((name, why));
        break;
    }
    let Some((name, why)) = behind else {
        *warned = false;
        return true;
    };
    if let Some((code, m, d, h)) = why
        && !*warned
    {
        let a = || errors::args![name, "synchronized_standby_slots"];
        let e = PgError::new(Severity::Warning, code, m, a())
            .detail(d, errors::args![name])
            .hint(h, a());
        c.log.log(&e);
    }
    *warned = true;
    false
}

/// `tliSwitchPoint`: where history file of timeline `cur` says `tli`
/// ended, and the timeline that followed. `None`: not in the history.
fn tli_switch_point(s: &Sender, cur: u32, tli: u32) -> Option<(Lsn, u32)> {
    let path = format!("pg_wal/{cur:08X}.history");
    let smgr = &s.cluster.smgr;
    let len = smgr.stat_len(&path)? as usize;
    let text = String::from_utf8(smgr.read_file(&path, len).ok()?).ok()?;
    let mut entries: Vec<(u32, Lsn)> = Vec::new();
    for line in text.lines() {
        let mut f = line.split_whitespace();
        let (Some(t), Some(l)) = (f.next(), f.next()) else {
            continue;
        };
        let (Ok(t), Some((hi, lo))) = (t.parse::<u32>(), l.split_once('/')) else {
            continue;
        };
        let (Ok(hi), Ok(lo)) = (u32::from_str_radix(hi, 16), u32::from_str_radix(lo, 16)) else {
            continue;
        };
        entries.push((t, (hi as u64) << 32 | lo as u64));
    }
    let i = entries.iter().position(|e| e.0 == tli)?;
    let next = entries.get(i + 1).map_or(cur, |e| e.0);
    Some((entries[i].1, next))
}

/// `LagTracker`: when each sent position was flushed here, so the
/// standby's write/flush/apply replies give their lag.
#[derive(Default)]
struct Lag {
    last: Lsn,
    heads: [VecDeque<(Lsn, i64)>; 3],
}

impl Lag {
    /// `LagTrackerWrite`.
    fn write(&mut self, lsn: Lsn, now: i64) {
        if lsn <= self.last {
            return;
        }
        self.last = lsn;
        for h in &mut self.heads {
            if h.len() >= 8192 {
                h.pop_front();
            }
            h.push_back((lsn, now));
        }
    }
    /// `LagTrackerRead`: -1 when no sample was reached.
    fn read(&mut self, head: usize, lsn: Lsn, now: i64) -> i64 {
        let mut t = None;
        while let Some(&(l, at)) = self.heads[head].front() {
            if l > lsn {
                break;
            }
            t = Some(at);
            self.heads[head].pop_front();
        }
        t.map_or(-1, |at| now - at)
    }
}

/// The streaming state (`StartReplication` .. `WalSndLoop`).
struct Stream<'a> {
    slot: Option<&'a str>,
    /// Logical replication (the slot moves by `confirmed_flush`).
    logical: bool,
    /// The database connected to (`MyDatabaseId`; 0: none).
    db: u32,
    /// `am_cascading_walsender`: sending from a standby.
    cascading: bool,
    tli: u32,
    seg_size: u64,
    sent: Lsn,
    /// A historic timeline: valid up to here, then `next_tli`.
    valid_upto: Option<(Lsn, u32)>,
    done_sending: bool,
    done_receiving: bool,
    caught_up: bool,
    /// When the standby last replied (µs; 0: no timeout handling).
    last_reply: i64,
    last_processing: i64,
    waiting_for_ping: bool,
    lag: Lag,
    prev: (Lsn, Lsn, Lsn),
    /// The standby's last write and flush positions.
    write: Lsn,
    flush: Lsn,
    /// `announce_next_takeover`: log when this standby becomes synchronous.
    announce: bool,
}

fn start_replication<S: Read + Write>(
    c: &mut Conn<S>,
    s: &mut Sender,
    slot: Option<&str>,
    start: Lsn,
    timeline: u32,
) -> Result<Flow, PgError> {
    let (flush, flush_tli, cascading) = flush_ptr(&s.cluster)?;
    let seg_size = s.cluster.seg_size();
    let mut st = Stream {
        slot,
        logical: false,
        db: 0,
        cascading,
        tli: flush_tli,
        seg_size,
        sent: start,
        valid_upto: None,
        done_sending: false,
        done_receiving: false,
        caught_up: false,
        last_reply: 0,
        last_processing: 0,
        waiting_for_ping: false,
        lag: Lag::default(),
        prev: (0, 0, 0),
        write: 0,
        flush: 0,
        announce: true,
    };
    if timeline != 0 && timeline != flush_tli {
        st.tli = timeline;
        let (switch, next) = tli_switch_point(s, flush_tli, timeline).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "requested timeline %u is not in this server's history", timeline
            )
        })?;
        if switch < start {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "requested starting point %X/%08X on timeline %u is not in this server's history",
                (start >> 32) as u32,
                start as u32,
                timeline
            )
            .detail(
                "This server's history forked from timeline %u at %X/%08X.",
                errors::args![timeline, (switch >> 32) as u32, switch as u32],
            ));
        }
        st.valid_upto = Some((switch, next));
    }
    if st.valid_upto.is_none_or(|(upto, _)| start < upto) {
        let app = s.guc.str("application_name").to_string();
        s.cluster.walsnds.update(s.pid, |w| {
            w.state = "catchup";
            w.sent = start;
            w.application_name = app;
            w.cascading = cascading;
        });
        c.send(B::CopyBothResponse(wire::CopyResponse {
            format: 0,
            column_formats: vec![],
        }));
        c.flush().map_err(io_err)?;
        if flush < start {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "requested starting point %X/%08X is ahead of the WAL flush position of this server %X/%08X",
                (start >> 32) as u32,
                start as u32,
                (flush >> 32) as u32,
                flush as u32
            ));
        }
        match stream_loop(c, s, &mut st, &mut send_data)? {
            Flow::Exit => return Ok(Flow::Exit),
            Flow::Continue => {}
        }
    }
    if let Some((upto, next)) = st.valid_upto {
        send_row(
            c,
            &[("next_tli", INT8OID), ("next_tli_startpos", TEXTOID)],
            vec![Some(next.to_string()), Some(lsn_text(upto))],
        );
    }
    complete(c, "START_STREAMING");
    Ok(Flow::Continue)
}

fn io_err(e: io::Error) -> PgError {
    let (code, m) = storage::smgr::file_error(&e);
    error!(code, "could not send data to client: %m", m)
}

/// What sends the next batch (`XLogSendPhysical`, `XLogSendLogical`).
type SendFn<'f, S> =
    dyn FnMut(&mut Conn<S>, &mut Sender, &mut Stream, u8) -> Result<(), PgError> + 'f;

/// `WalSndLoop`. Sends to a stalled client return now and then (the
/// socket's send timeout), so the loop's timeouts are still checked.
fn stream_loop<S: Read + Write>(
    c: &mut Conn<S>,
    s: &mut Sender,
    st: &mut Stream,
    send: &mut SendFn<S>,
) -> Result<Flow, PgError> {
    let _ = crate::sockopt::set_send_timeout(c.fd, 100);
    let r = walsnd_loop(c, s, st, send);
    if !s.forced.get() {
        let _ = crate::sockopt::set_send_timeout(c.fd, 0);
    }
    r
}

/// `pq_flush` in walsender.c's loops (WalSndWriteData, WalSndDone): while
/// the client doesn't take more, check the shutdown timeout.
fn flush<S: Read + Write>(c: &mut Conn<S>, s: &Sender) -> Result<(), PgError> {
    loop {
        match c.flush() {
            Ok(()) => return Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if s.cluster.walsnds.stop.load(Ordering::SeqCst) >= STOP_INIT {
                    s.cluster.walsnds.update(s.pid, |w| w.state = "stopping");
                }
                // CHECK_FOR_INTERRUPTS: SIGTERM (a slot being invalidated)
                // ends us even while the client takes nothing
                if terminate_requested(s) {
                    c.out.clear();
                    return Err(terminating());
                }
                check_shutdown_timeout(c, s)?;
            }
            Err(e) => return Err(io_err(e)),
        }
    }
}

/// SIGTERM came: the session's flag, or a physical walsender's own
/// ([`storage::slot::WalSnd::terminate`]).
fn terminate_requested(s: &Sender) -> bool {
    (s.flags.as_ref()).is_some_and(|f| f.terminate.load(Ordering::SeqCst))
        || (s.flags.is_none() && s.cluster.walsnds.terminate_requested(s.pid))
}

/// `WalSndCheckShutdownTimeout`: once the shutdown asked us to stop and
/// `wal_sender_shutdown_timeout` passed, `WalSndDoneImmediate`.
fn check_shutdown_timeout<S: Read + Write>(c: &mut Conn<S>, s: &Sender) -> Result<(), PgError> {
    if s.cluster.walsnds.stop.load(Ordering::SeqCst) == 0 {
        return Ok(());
    }
    let timeout = s.guc.int("wal_sender_shutdown_timeout") as i64;
    let now = types::datetime::current_timestamp();
    if timeout != 0 {
        // recorded even when disabled: the setting may change meanwhile
        if s.shutdown_at.get() == 0 {
            s.shutdown_at.set(now);
            return Ok(());
        }
        if timeout < 0 || now - s.shutdown_at.get() < timeout * 1000 {
            return Ok(());
        }
    }
    // WalSndDoneImmediate: tell the client if its buffer takes it (the
    // send timeout bounds the try), then nothing more goes to it
    if !s.done_queued.get() {
        c.send(B::CommandComplete(b"COPY 0".to_vec()));
        s.done_queued.set(true);
        let _ = c.flush();
    }
    c.out.clear();
    s.forced.set(true);
    let e = report!(
        Warning,
        sqlstate::WARNING,
        "terminating walsender process due to replication shutdown timeout"
    )
    .detail(
        "Walsender process might have been terminated before all WAL data was replicated to the receiver.",
        errors::args![],
    );
    c.log.log(&e);
    Err(e)
}

fn walsnd_loop<S: Read + Write>(
    c: &mut Conn<S>,
    s: &mut Sender,
    st: &mut Stream,
    send: &mut SendFn<S>,
) -> Result<Flow, PgError> {
    let now = types::datetime::current_timestamp;
    st.last_reply = now();
    loop {
        // holds the walsender where stock's tests SIGSTOP it (a thread
        // here: TAP recovery/019's override, DEVIATIONS.md)
        storage::injection_point!(s.cluster, "walsender-loop")?;
        let stop = s.cluster.walsnds.stop.load(Ordering::SeqCst);
        if stop >= STOP_NOW || s.shared.quit.load(Ordering::SeqCst) {
            return Ok(Flow::Exit);
        }
        if terminate_requested(s) {
            return Err(terminating());
        }
        // WalSndHandleConfigReload: wal_sender_timeout may change
        let reloads = s.shared.reloads.load(Ordering::SeqCst);
        if s.reloads != reloads {
            s.reloads = reloads;
            let _ = s.guc.process_config_file(guc::Context::Sighup);
            s.guc.take_messages();
            // what the output plugin reports is logged at the new level
            let min = s.guc.str("log_min_messages").to_string();
            c.log.with(|x| x.min_messages = Some(min));
        }
        if !process_replies(c, s, st)? {
            return Ok(Flow::Exit);
        }
        if st.done_receiving && st.done_sending {
            return Ok(Flow::Continue);
        }
        send(c, s, st, stop)?;
        flush(c, s)?;
        if st.caught_up {
            s.cluster.walsnds.update(s.pid, |w| {
                if w.state == "catchup" {
                    w.state = "streaming";
                }
            });
            if stop >= STOP_DONE && !st.done_sending {
                // WalSndDone
                send(c, s, st, stop)?;
                let replicated = if st.flush != 0 { st.flush } else { st.write };
                if st.caught_up && st.sent == replicated {
                    c.send(B::CommandComplete(b"COPY 0".to_vec()));
                    s.done_queued.set(true);
                    flush(c, s)?;
                    return Ok(Flow::Exit);
                }
                if !st.waiting_for_ping {
                    keepalive(c, st, true);
                    flush(c, s)?;
                }
            }
        }
        let timeout = s.guc.int("wal_sender_timeout") as i64 * 1000;
        // WalSndCheckTimeOut
        if timeout > 0 && st.last_reply > 0 && st.last_processing >= st.last_reply + timeout {
            c.log.log(&report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "terminating walsender process due to replication timeout"
            ));
            return Ok(Flow::Exit);
        }
        check_shutdown_timeout(c, s)?;
        // WalSndKeepaliveIfNecessary
        if timeout > 0
            && st.last_reply > 0
            && !st.waiting_for_ping
            && st.last_processing >= st.last_reply + timeout / 2
        {
            keepalive(c, st, true);
            flush(c, s)?;
        }
        if st.caught_up && !st.done_sending {
            // WalSndComputeSleeptime
            let mut sleep = 10_000;
            if timeout > 0 && st.last_reply > 0 {
                let at = st.last_reply
                    + if st.waiting_for_ping {
                        timeout
                    } else {
                        timeout / 2
                    };
                sleep = ((at - now()) / 1000).clamp(0, 10_000);
            }
            let shutdown_timeout = s.guc.int("wal_sender_shutdown_timeout") as i64;
            if s.shutdown_at.get() != 0 && shutdown_timeout > 0 {
                let at = s.shutdown_at.get() + shutdown_timeout * 1000;
                sleep = sleep.min(((at - now()) / 1000).max(0));
            }
            wait(c, s, sleep as i32, wait_event::WAL_SENDER_MAIN).map_err(io_err)?;
        }
    }
}

/// `WalSndKeepalive`.
fn keepalive<S: Read + Write>(c: &mut Conn<S>, st: &mut Stream, reply: bool) {
    let mut m = vec![b'k'];
    m.extend_from_slice(&st.sent.to_be_bytes());
    m.extend_from_slice(&types::datetime::current_timestamp().to_be_bytes());
    m.push(reply as u8);
    c.send(B::CopyData(m));
    if reply {
        st.waiting_for_ping = true;
    }
}

/// `XLogSendPhysical`.
fn send_data<S: Read + Write>(
    c: &mut Conn<S>,
    s: &mut Sender,
    st: &mut Stream,
    stop: u8,
) -> Result<(), PgError> {
    if stop >= STOP_INIT {
        s.cluster.walsnds.update(s.pid, |w| w.state = "stopping");
    }
    if st.done_sending {
        st.caught_up = true;
        return Ok(());
    }
    let upto = match st.valid_upto {
        Some((u, _)) => u,
        None if st.cascading => {
            let (mut upto, mut rqst_tli) = s.cluster.standby_flush();
            // promoted, or replay moved to another timeline: ours became
            // historic, valid up to where the new one forked off
            if !s.cluster.in_recovery() {
                rqst_tli = s.cluster.wal_flush_info()?.1;
                st.cascading = false;
            }
            if rqst_tli != st.tli {
                let sw = tli_switch_point(s, rqst_tli, st.tli).ok_or_else(|| {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "requested timeline %u is not in this server's history", st.tli
                    )
                })?;
                st.valid_upto = Some(sw);
                upto = sw.0;
            }
            upto
        }
        None => s.cluster.wal_flush_info()?.0,
    };
    st.lag.write(upto, types::datetime::current_timestamp());
    if st.valid_upto.is_some() && upto <= st.sent {
        c.send(B::CopyDone);
        st.done_sending = true;
        st.caught_up = true;
        return Ok(());
    }
    if upto <= st.sent {
        st.caught_up = true;
        return Ok(());
    }
    let mut end = st.sent + MAX_SEND_SIZE;
    if upto <= end {
        end = upto;
        st.caught_up = st.valid_upto.is_none();
    } else {
        end -= end % 8192;
        st.caught_up = false;
    }
    let n = (end - st.sent) as usize;
    let mut m = Vec::with_capacity(25 + n);
    m.push(b'w');
    m.extend_from_slice(&st.sent.to_be_bytes());
    m.extend_from_slice(&upto.to_be_bytes());
    m.extend_from_slice(&types::datetime::current_timestamp().to_be_bytes());
    m.resize(25 + n, 0);
    // WalSndSegmentOpen: per segment; the one an old timeline ended in is
    // read from the next timeline's file
    let mut at = st.sent;
    while at < end {
        let k = (end.min((at / st.seg_size + 1) * st.seg_size) - at) as usize;
        let tli = match st.valid_upto {
            Some((u, next)) if at / st.seg_size == u / st.seg_size => next,
            _ => st.tli,
        };
        let o = 25 + (at - st.sent) as usize;
        storage::xlog::read_wal(&s.cluster.smgr, st.seg_size, tli, at, &mut m[o..o + k])?;
        (s.cluster.walsnds.wal_reads).fetch_add(1, Ordering::Relaxed);
        at += k as u64;
    }
    c.send(B::CopyData(m));
    st.sent = end;
    s.cluster.walsnds.update(s.pid, |w| w.sent = end);
    Ok(())
}

fn be64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// `ProcessRepliesIfAny`; `false`: the connection is over.
fn process_replies<S: Read + Write>(
    c: &mut Conn<S>,
    s: &Sender,
    st: &mut Stream,
) -> Result<bool, PgError> {
    st.last_processing = types::datetime::current_timestamp();
    let mut received = false;
    let log = c.log.clone();
    let eof = || {
        log.log(&report!(
            Log,
            sqlstate::PROTOCOL_VIOLATION,
            "unexpected EOF on standby connection"
        ));
        Ok(false)
    };
    while !st.done_receiving {
        // (macOS poll reports a descriptor listed twice only once)
        if !wait(c, s, 0, wait_event::CLIENT_READ).map_err(io_err)? {
            break;
        }
        // a closed socket reads as EOF (also a terminate's wakeup)
        if c.r.fill_buf().map_or(true, |b| b.is_empty()) {
            if s.flags
                .as_ref()
                .is_some_and(|f| f.terminate.load(Ordering::SeqCst))
            {
                return Err(terminating());
            }
            return eof();
        }
        let tag = c.r.buffer()[0];
        if !matches!(tag, b'd' | b'c' | b'X') {
            return Err(report!(
                Fatal,
                sqlstate::PROTOCOL_VIOLATION,
                "invalid standby message type \"%c\"",
                (tag as char).to_string()
            ));
        }
        let msg = match wire::read_frontend(&mut c.r) {
            Ok(m) => m,
            Err(_) => return eof(),
        };
        match msg {
            F::CopyData(d) => {
                if !standby_message(c, s, st, &d) {
                    return Ok(false);
                }
                received = true;
            }
            F::CopyDone => {
                if !st.done_sending {
                    c.send(B::CopyDone);
                    st.done_sending = true;
                }
                st.done_receiving = true;
                received = true;
            }
            _ => return Ok(false),
        }
    }
    if received {
        st.last_reply = st.last_processing;
        st.waiting_for_ping = false;
    }
    Ok(true)
}

/// `ProcessStandbyMessage`; `false`: a bad message ended the connection.
fn standby_message<S: Read + Write>(
    c: &mut Conn<S>,
    s: &Sender,
    st: &mut Stream,
    d: &[u8],
) -> bool {
    match d.first() {
        // ProcessStandbyReplyMessage
        Some(b'r') => {
            let (Some(write), Some(flush), Some(apply), Some(time)) =
                (be64(d, 1), be64(d, 9), be64(d, 17), be64(d, 25))
            else {
                return bad_message(&c.log, d[0]);
            };
            let reply_requested = d.get(33).is_some_and(|&b| b != 0);
            let now = types::datetime::current_timestamp();
            let lags = [
                st.lag.read(0, write, now),
                st.lag.read(1, flush, now),
                st.lag.read(2, apply, now),
            ];
            let clear = apply == st.sent && flush == st.sent && (write, flush, apply) == st.prev;
            st.prev = (write, flush, apply);
            (st.write, st.flush) = (write, flush);
            if reply_requested {
                keepalive(c, st, false);
            }
            s.cluster.walsnds.update(s.pid, |w| {
                (w.write, w.flush, w.apply) = (write, flush, apply);
                for (l, v) in [&mut w.write_lag, &mut w.flush_lag, &mut w.apply_lag]
                    .into_iter()
                    .zip(lags)
                {
                    if v != -1 || clear {
                        *l = v;
                    }
                }
                w.reply_time = time as i64;
            });
            // PhysicalConfirmReceivedLocation (a logical slot's moves
            // with its decoding, `LogicalConfirmReceivedLocation`)
            if let (Some(n), true, false) = (st.slot, flush != 0, st.logical) {
                s.cluster.slots.set_restart_lsn(n, flush);
            }
            sync_rep_release(c, s, st);
            true
        }
        // ProcessStandbyHSFeedbackMessage
        Some(b'h') => {
            let (Some(time), Some(xmin), Some(catalog_xmin)) =
                (be64(d, 1), be32(d, 9), be32(d, 17))
            else {
                return bad_message(&c.log, d[0]);
            };
            // ponytail: no TransactionIdInRecentPast check
            let normal = |x: u32| x >= 3;
            let (xmin, catalog_xmin) = match (normal(xmin), normal(catalog_xmin)) {
                (false, false) => (0, 0),
                _ => (xmin, catalog_xmin),
            };
            match st.slot {
                Some(_) if st.logical => {}
                Some(n) => {
                    s.cluster.slots.set_xmin(n, xmin, catalog_xmin);
                    s.cluster
                        .walsnds
                        .update(s.pid, |w| w.reply_time = time as i64);
                }
                None => s.cluster.walsnds.update(s.pid, |w| {
                    w.reply_time = time as i64;
                    w.xmin = if normal(catalog_xmin) && catalog_xmin < xmin {
                        catalog_xmin
                    } else {
                        xmin
                    };
                }),
            }
            true
        }
        // ProcessStandbyPSRequestMessage: an apply worker retaining dead
        // tuples asks for the WAL inserted so far and the oldest
        // transaction of our database in its commit critical section
        // (prepared ones included: their entries carry the flag too)
        Some(b'p') => {
            let Some(time) = be64(d, 1) else {
                return bad_message(&c.log, d[0]);
            };
            let cl = &s.cluster;
            if cl.in_recovery() {
                c.log.log(&error!(
                    sqlstate::INTERNAL_ERROR,
                    "the primary status is unavailable during recovery"
                ));
                return false;
            }
            s.cluster
                .walsnds
                .update(s.pid, |w| w.reply_time = time as i64);
            let oldest = cl.oldest_active_xid(Some(st.db), true);
            let next = cl.next_full_xid();
            // FullTransactionIdFromAllowableAt
            let mut full = (next & !0xffff_ffff) | oldest as u64;
            if oldest > next as u32 {
                full -= 1 << 32;
            }
            // GetXLogInsertEndRecPtr
            let Ok(lsn) = cl.end_lsn() else {
                return false;
            };
            c.log.log(&report!(
                Debug2,
                sqlstate::SUCCESSFUL_COMPLETION,
                "sending primary status"
            ));
            let mut m = vec![b's'];
            for v in [lsn, full, next, types::datetime::current_timestamp() as u64] {
                m.extend_from_slice(&v.to_be_bytes());
            }
            c.send(B::CopyData(m));
            true
        }
        Some(&t) => bad_message(&c.log, t),
        None => bad_message(&c.log, 0),
    }
}

/// `SyncRepReleaseWaiters` after a reply, with its LOG when this standby
/// becomes synchronous.
fn sync_rep_release<S: Read + Write>(c: &Conn<S>, s: &Sender, st: &mut Stream) {
    let Some(am_sync) = s.cluster.syncrep.release(&s.cluster.walsnds, s.pid) else {
        st.announce = true;
        return;
    };
    if am_sync && st.announce {
        let app = s.guc.str("application_name");
        let cfg = s.cluster.syncrep.config();
        let e = match cfg {
            Some(c) if c.quorum => report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "standby \"%s\" is now a candidate for quorum synchronous standby",
                app
            ),
            Some(c) => report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "standby \"%s\" is now a synchronous standby with priority %d",
                app,
                c.priority(app)
            ),
            None => return,
        };
        c.log.log(&e);
    }
    st.announce = !am_sync;
}

/// The server's `synchronous_standby_names` (`SyncRepConfig`; `None`:
/// empty, no synchronous standbys).
pub(crate) fn sync_rep_config(g: &Guc) -> Option<storage::syncrep::Config> {
    let v = g.str("synchronous_standby_names");
    if v.is_empty() {
        return None;
    }
    let c = guc::syncrep::parse(v).ok()?;
    Some(storage::syncrep::Config {
        num_sync: c.num_sync.max(1) as usize,
        quorum: c.quorum,
        members: c.members,
    })
}

fn bad_message(log: &crate::elog::Log, t: u8) -> bool {
    log.log(&report!(
        Log,
        sqlstate::PROTOCOL_VIOLATION,
        "unexpected message type \"%c\"",
        (t as char).to_string()
    ));
    false
}
