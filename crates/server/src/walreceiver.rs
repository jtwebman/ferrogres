//! A standby's startup thread and walreceiver (postmaster/startup.c,
//! access/transam/xlogrecovery.c `WaitForWALToBecomeAvailable`,
//! replication/walreceiver.c, libpqwalreceiver): the startup thread runs
//! [`storage::standby::run`] and feeds it WAL from `pg_wal`,
//! `restore_command` and the walreceiver, which streams from
//! `primary_conninfo` (a replication connection through `pgclient`) into
//! `pg_wal` and answers with standby status and hot standby feedback.
//! When the upstream ends the timeline it streams (it was promoted, or
//! follows a newer one), the walreceiver waits; the startup thread looks
//! for the newer timeline's history file (which the walreceiver fetches
//! from the upstream) and has it stream that one.
//!
//! ponytail: the walreceiver polls its socket every 100 ms.

use crate::Shared;
use errors::{PgError, Severity, report, sqlstate};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use storage::Cluster;
use storage::standby::{self, Hooks, NeedWal, Outcome, WalRcvStatus};
use storage::wait_event::{self, WaitSlot};
use storage::xlog::{self, Lsn};

fn hi(l: Lsn) -> u32 {
    (l >> 32) as u32
}
fn lo(l: Lsn) -> u32 {
    l as u32
}

fn msg(m: &'static str, args: Vec<errors::Arg>) -> PgError {
    PgError::new(Severity::Log, sqlstate::SUCCESSFUL_COMPLETION, m, args)
}

/// Whether the folder is to start in standby mode or archive recovery
/// (`readRecoverySignalFile`): `Some(standby)`.
pub fn signal_file(data_dir: &std::path::Path) -> Option<bool> {
    if data_dir.join(standby::STANDBY_SIGNAL).exists() {
        Some(true)
    } else if data_dir.join(standby::RECOVERY_SIGNAL).exists() {
        Some(false)
    } else {
        None
    }
}

/// canAcceptConnections during recovery: not before a consistent state
/// (`CAC_STARTUP`), not at all without hot standby (`CAC_NOTHOTSTANDBY`).
pub fn refuse_connection(shared: &Shared) -> Option<PgError> {
    let c = shared.cluster();
    if !c.in_recovery() {
        return None;
    }
    if !c.recovery.consistent.load(Ordering::SeqCst) {
        return Some(report!(
            Fatal,
            sqlstate::CANNOT_CONNECT_NOW,
            "the database system is starting up"
        ));
    }
    if !shared.guc().bool("hot_standby") {
        return Some(
            report!(
                Fatal,
                sqlstate::CANNOT_CONNECT_NOW,
                "the database system is not accepting connections"
            )
            .detail("Hot standby mode is disabled.", vec![]),
        );
    }
    None
}

/// The date/time settings recovery targets are read and shown in
/// (`timestamptz_in` / `timestamptz_to_str`: TimeZone, ISO style).
fn datetime_config(g: &guc::Guc) -> types::DateTimeConfig {
    let tzdb = match g.tzdb() {
        Some(d) => d.clone(),
        None => Arc::new(types::datetime::TzDb::builtin_only()),
    };
    let abbrevs = types::datetime::AbbrevTable::default_set();
    types::DateTimeConfig::from_gucs(tzdb, abbrevs, "ISO, MDY", "postgres", g.str("TimeZone"))
}

/// The recovery target settings (xlogrecovery.c `assign_recovery_target*`,
/// `validateRecoveryParameters`). At most one target may be set.
pub fn recovery_targets(g: &guc::Guc) -> Result<standby::Targets, PgError> {
    use standby::{Action, Target, TimelineGoal};
    let names = [
        "recovery_target",
        "recovery_target_lsn",
        "recovery_target_name",
        "recovery_target_time",
        "recovery_target_xid",
    ];
    let set: Vec<&str> = names.into_iter().filter(|n| !g.str(n).is_empty()).collect();
    if set.len() > 1 {
        return Err(report!(
            Fatal,
            sqlstate::INVALID_PARAMETER_VALUE,
            "multiple recovery targets specified"
        )
        .detail(
            "At most one of \"recovery_target\", \"recovery_target_lsn\", \"recovery_target_name\", \"recovery_target_time\", \"recovery_target_xid\" may be set.",
            vec![],
        ));
    }
    let target = match set.first() {
        None => Target::Unset,
        Some(&n) => {
            let v = g.str(n);
            match n {
                "recovery_target" => Target::Immediate,
                "recovery_target_lsn" => Target::Lsn(types::pg_lsn::pg_lsn_in(v)?),
                "recovery_target_name" => Target::Name(v.to_string()),
                "recovery_target_time" => Target::Time(
                    types::datetime::timestamp::timestamptz_in(v, -1, &datetime_config(g))
                        .map_err(|mut e| {
                            e.severity = Severity::Fatal;
                            e
                        })?,
                ),
                // the cast drops the epoch
                _ => Target::Xid(guc::parse_strtou64(v).unwrap_or(0) as u32),
            }
        }
    };
    let action = match g.enum_str("recovery_target_action") {
        "promote" => Action::Promote,
        "shutdown" => Action::Shutdown,
        // pause needs hot standby
        _ if !g.bool("hot_standby") => Action::Shutdown,
        _ => Action::Pause,
    };
    let timeline = match g.str("recovery_target_timeline") {
        "current" => TimelineGoal::Current,
        "latest" => TimelineGoal::Latest,
        t => TimelineGoal::Numeric(guc::parse_strtou64(t).unwrap_or(1) as u32),
    };
    Ok(standby::Targets {
        target,
        inclusive: g.bool("recovery_target_inclusive"),
        action,
        timeline,
    })
}

/// The startup thread: replay until promotion or shutdown.
pub fn startup(shared: Arc<Shared>) {
    let log = |e: &PgError| shared.logger.log_as("startup", e);
    let cluster = shared.cluster();
    let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
    shared.stats.set_backend(pid, |b| b.aux = "startup");
    (cluster.recovery.startup_pid).store(pid, Ordering::SeqCst);
    let mut hooks = Startup {
        wait: shared.stats.wait_slot(pid),
        shared: shared.clone(),
        last_stream: None,
        rescanned: false,
        restore_failed: None,
        dt: datetime_config(&shared.guc()),
        logged_wait: None,
    };
    // checked at server start
    let targets = recovery_targets(&shared.guc()).unwrap_or_default();
    // validateRecoveryParameters: where WAL comes from
    let (no_conninfo, no_restore) = {
        let g = shared.guc();
        (
            g.str("primary_conninfo").is_empty(),
            g.str("restore_command").is_empty(),
        )
    };
    let r = if !cluster.recovery.standby.load(Ordering::SeqCst) && no_restore {
        Err(report!(
            Fatal,
            sqlstate::INVALID_PARAMETER_VALUE,
            "must specify \"restore_command\" when standby mode is not enabled"
        ))
    } else {
        if no_conninfo && no_restore {
            log(&report!(
                Warning,
                sqlstate::WARNING,
                "specified neither \"primary_conninfo\" nor \"restore_command\""
            )
            .hint(
                "The database server will regularly poll the pg_wal subdirectory to check for files placed there.",
                vec![],
            ));
        }
        standby::run(&cluster, &mut hooks, &targets, &mut |e| log(&e))
    };
    let rec = &cluster.recovery;
    rec.ended.store(true, Ordering::SeqCst);
    match r {
        Ok(Outcome::Promoted(_)) => {
            shared.catalogs().invalidate_all();
            // PgArchStartupAllowed: archive_mode=on archives from now on
            // (always: the archiver runs already)
            if crate::pgarch::mode(&shared.guc()) == storage::xlogarchive::ARCHIVE_MODE_ON {
                let (s, dir) = (shared.clone(), cluster.smgr.root().to_path_buf());
                crate::spawn_session(move || crate::pgarch::archiver(s, &dir));
            }
            crate::pm_status_file(cluster.smgr.root(), "ready   ");
            crate::log_msg(&shared, "database system is ready to accept connections");
        }
        Ok(Outcome::Stopped) => {}
        // the startup process's exit code 3 (postmaster.c
        // process_pm_child_exit): a smart shutdown
        Ok(Outcome::Shutdown) => {
            crate::log_msg(&shared, "shutdown at recovery target");
            shared.startup_exit.store(3, Ordering::SeqCst);
            crate::signals::raise(crate::signals::SIGINT);
        }
        Err(mut e) => {
            e.severity = Severity::Fatal;
            log(&e);
            let pm = |e: &PgError| shared.logger.log_as("postmaster", e);
            pm(&msg(
                "startup process (PID %d) exited with exit code %d",
                errors::args![pid, 1],
            ));
            crate::log_msg(&shared, "aborting startup due to startup process failure");
            // the postmaster removes its lock file and sockets, then exits
            shared.startup_exit.store(1, Ordering::SeqCst);
            crate::signals::raise(crate::signals::SIGINT);
        }
    }
}

struct Startup {
    shared: Arc<Shared>,
    /// When the last walreceiver was started or restarted
    /// (`wal_retrieve_retry_interval`).
    last_stream: Option<Instant>,
    /// Looked for a newer timeline since the walreceiver last stopped at
    /// the end of one.
    rescanned: bool,
    /// The segment `restore_command` last failed for, and when.
    restore_failed: Option<(String, Instant)>,
    /// For timestamps in messages.
    dt: types::DateTimeConfig,
    /// Its wait event.
    wait: WaitSlot,
    /// The start of the conflict wait "recovery still waiting" was
    /// logged for (`logged_recovery_conflict`).
    logged_wait: Option<Instant>,
}

impl Startup {
    /// `RestoreArchivedFile` of segment `name` into `pg_wal`.
    fn restore(&mut self, c: &Cluster, name: &str) -> bool {
        let cmd = self.shared.guc().str("restore_command").to_string();
        // the archive goes before pg_wal (XLogFileReadAnyTLI), which may
        // hold a stale partial copy; not while streaming into it
        let streaming =
            (c.recovery.walrcv.lock().unwrap().as_ref()).is_some_and(|w| w.status != "waiting");
        if cmd.is_empty() || streaming {
            return false;
        }
        if let Some((n, at)) = &self.restore_failed
            && n == name
            && at.elapsed() < Duration::from_secs(1)
        {
            return false;
        }
        let tmp = "pg_wal/RECOVERYXLOG";
        let _ = c.smgr.remove_file(tmp);
        let Ok(cmd) = crate::pgarch::replace_placeholders(&cmd, "restore_command", name, tmp)
        else {
            return false;
        };
        let ok = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&cmd)
            .current_dir(c.smgr.root())
            .status()
            .is_ok_and(|s| s.success());
        if ok
            && c.smgr.file_exists(tmp)
            && c.smgr.rename_file(tmp, &format!("pg_wal/{name}")).is_ok()
        {
            // KeepFileRestoredFromArchive
            let mode = crate::pgarch::mode(&self.shared.guc());
            storage::xlogarchive::received(&c.smgr, name, mode);
            self.shared.logger.log_as(
                "startup",
                &msg(
                    "restored log file \"%s\" from archive",
                    errors::args![name.to_string()],
                ),
            );
            return true;
        }
        self.restore_failed = Some((name.to_string(), Instant::now()));
        false
    }
}

impl Startup {
    /// `max_standby_streaming_delay` (`max_standby_archive_delay` without
    /// a walreceiver) in ms; -1: wait forever (`GetStandbyLimitTime`).
    fn standby_delay(&self) -> i32 {
        let streaming = self
            .shared
            .cluster()
            .recovery
            .walrcv
            .lock()
            .unwrap()
            .is_some();
        self.shared.guc().int(if streaming {
            "max_standby_streaming_delay"
        } else {
            "max_standby_archive_delay"
        })
    }

    /// `LogRecoveryConflict`'s "still waiting", once per wait (begun at
    /// `since`) that lasts `deadlock_timeout`, if
    /// `log_recovery_conflict_waits`; `pids`: who conflicts.
    // matches src/backend/storage/ipc/standby.c LogRecoveryConflict
    fn log_wait(&mut self, reason: u32, since: Instant, pids: &[i32]) {
        let g = self.shared.guc();
        let after = Duration::from_millis(g.int("deadlock_timeout").max(0) as u64);
        if self.logged_wait == Some(since)
            || !g.bool("log_recovery_conflict_waits")
            || since.elapsed() < after
        {
            return;
        }
        self.logged_wait = Some(since);
        let mut e = wait_msg(
            "recovery still waiting after %ld.%03d ms: %s",
            reason,
            since,
        );
        if !pids.is_empty() {
            let list: Vec<String> = pids.iter().map(i32::to_string).collect();
            e = e.detail(
                if pids.len() == 1 {
                    "Conflicting process: %s."
                } else {
                    "Conflicting processes: %s."
                },
                errors::args![list.join(", ")],
            );
        }
        self.shared.logger.log_as("startup", &e);
    }

    /// `SignalRecoveryConflict`: the sessions `pids` have a conflict
    /// `reason` to resolve (cancel the statement, or end an idle
    /// transaction).
    fn signal_conflict(&self, pids: &[i32], reason: u32) {
        for (pid, h) in self.shared.sessions.lock().unwrap().iter() {
            if pids.contains(pid) {
                h.flags.conflict.fetch_or(1 << reason, Ordering::SeqCst);
                h.flags.cancel.store(true, Ordering::SeqCst);
                self.shared.hub.wake(*pid);
            }
        }
    }
}

impl Hooks for Startup {
    fn in_place_tablespaces(&self) -> bool {
        self.shared.guc().bool("allow_in_place_tablespaces")
    }

    fn restartpoint_done(&mut self) {
        let cmd = self.shared.guc().str("archive_cleanup_command").to_string();
        if cmd.is_empty() {
            return;
        }
        let c = self.shared.cluster();
        if let Err(e) = crate::pgarch::recovery_command(&c, &cmd, "archive_cleanup_command", false)
        {
            self.shared.logger.log_as("startup", &e);
        }
    }

    fn recovery_end(&mut self) -> Result<(), PgError> {
        crate::slotsync::shut_down(&self.shared);
        let cmd = self.shared.guc().str("recovery_end_command").to_string();
        if cmd.is_empty() {
            return Ok(());
        }
        let c = self.shared.cluster();
        match crate::pgarch::recovery_command(&c, &cmd, "recovery_end_command", true) {
            Err(e) if e.severity == errors::Severity::Warning => {
                self.shared.logger.log_as("startup", &e);
                Ok(())
            }
            r => r,
        }
    }

    fn history(&mut self, tli: u32) -> bool {
        let c = self.shared.cluster();
        let name = format!("{tli:08X}.history");
        self.restore(&c, &name) || c.smgr.file_exists(&format!("pg_wal/{name}"))
    }

    fn apply_delay(&mut self, xtime: i64) -> bool {
        let c = self.shared.cluster();
        let rec = &c.recovery;
        let mut waited = false;
        loop {
            // recovery_min_apply_delay may change on reload
            let delay = self.shared.guc().int("recovery_min_apply_delay") as i64;
            let left_ms = (xtime + delay * 1000 - now()) / 1000;
            if delay <= 0
                || left_ms <= 0
                || rec.stop.load(Ordering::SeqCst)
                || rec.promote.load(Ordering::SeqCst)
                || c.smgr.file_exists(standby::PROMOTE_SIGNAL)
            {
                return waited;
            }
            waited = true;
            let _w = self.wait.start(wait_event::RECOVERY_APPLY_DELAY);
            rec.wait(Duration::from_millis(left_ms.min(1000) as u64));
        }
    }

    fn time_str(&self, t: i64) -> String {
        types::datetime::timestamp::timestamptz_out(t, &self.dt).unwrap_or_default()
    }

    fn need_wal(&mut self, pos: Lsn, tlis: &[u32]) -> NeedWal {
        let c = self.shared.cluster();
        let rec = &c.recovery;
        let tli = tlis.first().copied().unwrap_or(1);
        let seg_size = c.seg_size();
        let start = pos - pos % seg_size;
        loop {
            if rec.stop.load(Ordering::SeqCst) {
                return NeedWal::End;
            }
            // CheckForStandbyTrigger
            if rec.promote.load(Ordering::SeqCst) || c.smgr.file_exists(standby::PROMOTE_SIGNAL) {
                rec.promote.store(true, Ordering::SeqCst);
                self.shared
                    .logger
                    .log_as("startup", &msg("received promote request", vec![]));
                return NeedWal::End;
            }
            // XLogFileReadAnyTLI: the newest timeline's segment first
            for &t in tlis {
                let name = xlog::seg_file_name(t, pos / seg_size, seg_size);
                if self.restore(&c, &name) {
                    return NeedWal::Retry;
                }
            }
            if !rec.standby.load(Ordering::SeqCst) {
                // archive recovery ends with the WAL there is
                return NeedWal::End;
            }
            let g = self.shared.guc();
            let retry = Duration::from_millis(g.int("wal_retrieve_retry_interval").max(1) as u64);
            let retry_due = self.last_stream.is_none_or(|t| t.elapsed() >= retry);
            let state =
                (rec.walrcv.lock().unwrap().as_ref()).map(|w| (w.status, w.receive_start_tli));
            match state {
                // the walreceiver, unless restarted too recently
                None if !g.str("primary_conninfo").is_empty() && retry_due => {
                    self.last_stream = Some(Instant::now());
                    self.rescanned = false;
                    *rec.walrcv.lock().unwrap() = Some(WalRcvStatus {
                        status: "starting",
                        ..Default::default()
                    });
                    let shared = self.shared.clone();
                    let spawned = errors::stack::spawn_server_thread(
                        "walreceiver",
                        || {},
                        move || {
                            walreceiver(&shared, start, tli);
                            let c = shared.cluster();
                            *c.recovery.walrcv.lock().unwrap() = None;
                            c.recovery.wake();
                        },
                    );
                    if spawned.is_err() {
                        *rec.walrcv.lock().unwrap() = None;
                    }
                }
                // it ended its timeline (WAITING): first look for a newer
                // one, then ask it to go on (RequestXLogStreaming; on the
                // same timeline it fetches the upstream's new history
                // files)
                Some(("waiting", rtli)) => {
                    if rtli == tli && !std::mem::replace(&mut self.rescanned, true) {
                        return NeedWal::Rescan;
                    }
                    if rtli != tli || retry_due {
                        self.last_stream = Some(Instant::now());
                        self.rescanned = false;
                        if let Some(w) = rec.walrcv.lock().unwrap().as_mut() {
                            w.status = "restarting";
                            w.receive_start_lsn = start;
                            w.receive_start_tli = tli;
                        }
                        rec.notify_progress();
                    }
                }
                _ => {}
            }
            drop(g);
            // new WAL may be there now: the caller reads again
            let before = rec.received.load(Ordering::SeqCst);
            let w = self.wait.start(wait_event::RECOVERY_WAL_STREAM);
            rec.wait(Duration::from_millis(500));
            drop(w);
            let streaming =
                (rec.walrcv.lock().unwrap().as_ref()).is_some_and(|w| w.status != "waiting");
            // a pause request: the caller confirms it (xlogrecovery.c checks
            // recoveryPauseState in its WAL wait loop)
            let paused = rec.pause.load(Ordering::SeqCst) != standby::NOT_PAUSED;
            if rec.received.load(Ordering::SeqCst) != before || streaming || paused {
                return NeedWal::Retry;
            }
        }
    }

    fn replayed(&mut self, _end: Lsn, catalog: bool) {
        if catalog {
            self.shared.catalogs().invalidate_all();
        }
    }

    /// `ResolveRecoveryConflictWithVirtualXIDs`: wait out
    /// `max_standby_streaming_delay` (`max_standby_archive_delay` without
    /// a walreceiver; -1: forever), then cancel whoever still conflicts.
    fn conflict(&mut self, horizon: u32, db: storage::Oid, reason: u32) {
        let c = self.shared.cluster();
        let delay = self.standby_delay();
        let since = Instant::now();
        let deadline = since + Duration::from_millis(delay.max(0) as u64);
        // GetConflictingVirtualXIDs once, as the wait starts: sessions
        // that take a snapshot later are neither waited for nor cancelled
        // (pids are never reused)
        let first = c.snapshot_conflicts(horizon, db);
        let conflicts = || {
            let mut pids = c.snapshot_conflicts(horizon, db);
            pids.retain(|p| first.contains(p));
            pids
        };
        loop {
            let pids = conflicts();
            if pids.is_empty() || c.recovery.stop.load(Ordering::SeqCst) {
                break;
            }
            self.log_wait(reason, since, &pids);
            if delay >= 0 && Instant::now() >= deadline {
                self.signal_conflict(&pids, reason);
                // give them a moment to let go of their snapshots
                let until = Instant::now() + Duration::from_secs(1);
                while Instant::now() < until && !conflicts().is_empty() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.conflict_resolved(reason, since);
    }

    /// `ResolveRecoveryConflictWithLock`: past the delay, the holders are
    /// told to let go (again at each call, as stock re-signals).
    // ponytail: no RECOVERY_CONFLICT_STARTUP_DEADLOCK after deadlock_timeout
    // (our deadlock check doesn't see the startup thread's lock owners as
    // one process); the delay still frees replay.
    fn lock_conflict(&mut self, pids: &[i32], since: Instant) -> bool {
        self.log_wait(standby::CONFLICT_LOCK, since, pids);
        let delay = self.standby_delay();
        if delay >= 0 && since.elapsed() >= Duration::from_millis(delay as u64) {
            self.signal_conflict(pids, standby::CONFLICT_LOCK);
        }
        true
    }

    /// `ResolveRecoveryConflictWithBufferPin`: the sessions holding the
    /// pin (`HoldingBufferPinThatDelaysRecovery`) are cancelled past the
    /// delay; before that, past `deadlock_timeout`, those of them waiting
    /// for a lock (which only replay can release: a deadlock).
    // matches src/backend/storage/ipc/standby.c ResolveRecoveryConflictWithBufferPin
    fn pin_conflict(
        &mut self,
        rel: storage::RelFileLocator,
        fork: storage::Fork,
        blk: u32,
        since: Instant,
    ) -> bool {
        let holders: Vec<(i32, bool)> = (self.shared.sessions.lock().unwrap().iter())
            .filter_map(|(pid, h)| {
                let io = h.flags.io.get().filter(|io| io.holds_pin(rel, fork, blk))?;
                let lock_wait = io.wait.get().is_some_and(|w| w.names().0 == "Lock");
                Some((*pid, lock_wait))
            })
            .collect();
        if holders.is_empty() {
            return false;
        }
        self.log_wait(standby::CONFLICT_BUFFERPIN, since, &[]);
        let g = self.shared.guc();
        let deadlock = Duration::from_millis(g.int("deadlock_timeout").max(0) as u64);
        let delay = self.standby_delay();
        if delay >= 0 && since.elapsed() >= Duration::from_millis(delay as u64) {
            let pids: Vec<i32> = holders.iter().map(|h| h.0).collect();
            self.signal_conflict(&pids, standby::CONFLICT_BUFFERPIN);
        } else if since.elapsed() >= deadlock {
            let pids: Vec<i32> = holders.iter().filter(|h| h.1).map(|h| h.0).collect();
            self.signal_conflict(&pids, standby::CONFLICT_BUFFERPIN_DEADLOCK);
        }
        true
    }

    fn conflict_resolved(&mut self, reason: u32, since: Instant) {
        if self.logged_wait.take_if(|s| *s == since).is_some() {
            let e = wait_msg(
                "recovery finished waiting after %ld.%03d ms: %s",
                reason,
                since,
            );
            self.shared.logger.log_as("startup", &e);
        }
    }

    fn database_conflict(&mut self, db: storage::Oid) {
        let c = self.shared.cluster();
        loop {
            let pids: Vec<i32> = (self.shared.sessions.lock().unwrap().iter())
                .filter(|(_, h)| h.db == db)
                .map(|(p, _)| *p)
                .collect();
            if pids.is_empty() || c.recovery.stop.load(Ordering::SeqCst) {
                return;
            }
            self.signal_conflict(&pids, standby::CONFLICT_DATABASE);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn consistent(&mut self, lsn: Lsn) {
        self.shared.logger.log_as(
            "startup",
            &msg(
                "consistent recovery state reached at %X/%08X",
                errors::args![hi(lsn), lo(lsn)],
            ),
        );
        if self.shared.guc().bool("hot_standby") {
            crate::log_msg(
                &self.shared,
                "database system is ready to accept read-only connections",
            );
            // SendPostmasterSignal(PMSIGNAL_BEGIN_HOT_STANDBY)
            crate::signals::raise(crate::signals::SIGUSR1);
        }
    }
}

/// A `LogRecoveryConflict` message (`id`) for a wait for a conflict
/// `reason` begun at `since`.
fn wait_msg(id: &'static str, reason: u32, since: Instant) -> PgError {
    let us = since.elapsed().as_micros() as i64;
    // matches src/backend/storage/ipc/standby.c get_recovery_conflict_desc
    let desc = match reason {
        standby::CONFLICT_BUFFERPIN => "recovery conflict on buffer pin",
        standby::CONFLICT_LOCK => "recovery conflict on lock",
        standby::CONFLICT_TABLESPACE => "recovery conflict on tablespace",
        standby::CONFLICT_SNAPSHOT => "recovery conflict on snapshot",
        standby::CONFLICT_LOGICALSLOT => "recovery conflict on replication slot",
        standby::CONFLICT_STARTUP_DEADLOCK => "recovery conflict on deadlock",
        standby::CONFLICT_BUFFERPIN_DEADLOCK => "recovery conflict on buffer deadlock",
        standby::CONFLICT_DATABASE => "recovery conflict on database",
        _ => "unknown reason",
    };
    msg(id, errors::args![us / 1000, (us % 1000) as i32, desc])
}

/// µs since 2000-01-01 (`GetCurrentTimestamp`).
fn now() -> i64 {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    d.as_micros() as i64 - 946_684_800_000_000
}

fn be64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}

/// `WalReceiverMain`: stream from `start` (a segment start) on timeline
/// `tli`; at the end of that timeline on the upstream, wait for the
/// startup thread to ask for more (`WalRcvWaitForStartPosition`: status
/// "waiting", then "restarting" with a new start), and go on over the same
/// connection. Ends when the connection breaks or recovery ends.
fn walreceiver(shared: &Shared, start: Lsn, tli: u32) {
    let log = |e: &PgError| shared.logger.log_as("walreceiver", e);
    let c = shared.cluster();
    let rec = &c.recovery;
    let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
    shared.stats.set_backend(pid, |b| b.aux = "walreceiver");
    let wait = shared.stats.wait_slot(pid);
    let g = shared.guc();
    let conninfo = g.str("primary_conninfo").to_string();
    let mut slot = g.str("primary_slot_name").to_string();
    let set = |f: &dyn Fn(&mut WalRcvStatus)| {
        if let Some(s) = rec.walrcv.lock().unwrap().as_mut() {
            f(s)
        }
    };
    set(&|s| {
        s.pid = pid;
        s.receive_start_lsn = start;
        s.receive_start_tli = tli;
        s.slot_name = slot.clone();
    });
    // RequestXLogStreaming: flushedUpto starts at the request, before any
    // connection (pg_last_wal_receive_lsn shows it with the primary down)
    if rec.received_tli.swap(tli, Ordering::SeqCst) != tli {
        rec.received.store(start, Ordering::SeqCst);
    }
    let fatal = |m: &'static str, a: Vec<errors::Arg>| {
        log(&PgError::new(
            Severity::Fatal,
            sqlstate::CONNECTION_FAILURE,
            m,
            a,
        ))
    };
    // libpqrcv_connect: replication=true, dbname=replication
    let mut opts = match pgclient::conninfo::parse(&conninfo) {
        Ok(o) => o,
        Err(e) => {
            fatal(
                "could not connect to the primary server: %s",
                errors::args![e],
            );
            return;
        }
    };
    let appname = match g.str("cluster_name") {
        "" => "walreceiver".to_string(),
        n => n.to_string(),
    };
    opts.insert(0, ("fallback_application_name".into(), appname));
    opts.push(("replication".into(), "true".into()));
    opts.push(("dbname".into(), "replication".into()));
    let mut conn = match pgclient::Conn::connect_opts(opts, &|_| None) {
        Ok(c) => c,
        Err(e) => {
            fatal(
                "could not connect to the primary server: %s",
                errors::args![e.trim_end().to_string()],
            );
            return;
        }
    };
    let host = conn
        .options
        .iter()
        .find(|(k, _)| k == "host")
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| "/tmp".into());
    let port = conn
        .options
        .iter()
        .find(|(k, _)| k == "port")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(5432);
    // libpqrcv_get_conninfo: what is in effect, secrets hidden
    let shown = (conn.options.iter())
        .filter(|(k, v)| {
            !v.is_empty()
                && !matches!(
                    k.as_str(),
                    "replication" | "scram_client_key" | "scram_server_key" | "sslkeylogfile"
                )
        })
        .map(|(k, v)| match k.as_str() {
            "password" | "sslpassword" | "oauth_client_secret" => format!("{k}=********"),
            _ => format!("{k}={v}"),
        })
        .collect::<Vec<_>>()
        .join(" ");
    set(&|s| {
        s.sender_host = host.clone();
        s.sender_port = port;
        s.conninfo = shown.clone();
    });
    let archive_mode = crate::pgarch::mode(&g);
    let temp_slot = slot.is_empty() && g.bool("wal_receiver_create_temp_slot");
    // what a reload must not change under a running walreceiver
    let started_with = (
        conninfo.clone(),
        slot.clone(),
        g.bool("wal_receiver_create_temp_slot"),
    );
    drop(g);
    let (mut start, mut tli) = (start, tli);
    let mut first = true;
    let mut temp_created = false;
    loop {
        // IDENTIFY_SYSTEM
        let r = conn.exec("IDENTIFY_SYSTEM");
        if !r.ok() || r.rows.len() != 1 || r.fields.len() < 3 {
            fatal(
                "could not receive database system identifier and timeline ID from the primary server: %s",
                errors::args![r.error_message().trim_end().to_string()],
            );
            return;
        }
        let ours = c.control.system_identifier.to_string();
        let theirs = r.value(0, 0).unwrap_or("").to_string();
        if theirs != ours {
            log(&PgError::new(
                Severity::Fatal,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "database system identifier differs between the primary and standby",
                vec![],
            )
            .detail(
                "The primary's identifier is %s, the standby's identifier is %s.",
                errors::args![theirs, ours],
            ));
            return;
        }
        let primary_tli: u32 = r.value(0, 1).and_then(|v| v.parse().ok()).unwrap_or(0);
        if primary_tli < tli {
            log(&PgError::new(
                Severity::Fatal,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "highest timeline %u of the primary is behind recovery timeline %u",
                errors::args![primary_tli, tli],
            ));
            return;
        }
        // WalRcvFetchTimeLineHistoryFiles: the history files we lack, so
        // a promotion here won't pick a timeline the primary has used
        for t in tli.max(2)..=primary_tli {
            if let Err(e) = fetch_history(&mut conn, &c.smgr, t, archive_mode, &log) {
                log(&e);
                return;
            }
        }
        // a temporary slot, once per connection
        if temp_slot && !temp_created {
            slot = format!("pg_walreceiver_{}", conn.backend_pid());
            let r = conn.exec(&format!(
                "CREATE_REPLICATION_SLOT \"{slot}\" TEMPORARY PHYSICAL (RESERVE_WAL)"
            ));
            if r.status != pgclient::Status::TuplesOk {
                log(&PgError::new(
                    Severity::Fatal,
                    sqlstate::PROTOCOL_VIOLATION,
                    "could not create replication slot \"%s\": %s",
                    errors::args![slot.clone(), r.error_message().trim_end().to_string()],
                ));
                return;
            }
            temp_created = true;
            set(&|s| s.slot_name = slot.clone());
        }
        let cmd = match slot.as_str() {
            "" => format!(
                "START_REPLICATION {:X}/{:08X} TIMELINE {tli}",
                hi(start),
                lo(start)
            ),
            s => format!(
                "START_REPLICATION SLOT \"{s}\" {:X}/{:08X} TIMELINE {tli}",
                hi(start),
                lo(start)
            ),
        };
        let r = conn.exec(&cmd);
        match r.status {
            pgclient::Status::CopyOut => {
                log(&msg(
                    if first {
                        "started streaming WAL from primary at %X/%08X on timeline %u"
                    } else {
                        "restarted WAL streaming at %X/%08X on timeline %u"
                    },
                    errors::args![hi(start), lo(start), tli],
                ));
                first = false;
                set(&|s| {
                    s.status = "streaming";
                    s.received_tli = tli;
                    s.written = start;
                    s.flushed = start;
                });
                // RequestXLogStreaming: a new timeline's flushedUpto
                // starts at the request
                if rec.received_tli.swap(tli, Ordering::SeqCst) != tli {
                    rec.received.store(start, Ordering::SeqCst);
                }
                if !stream(
                    shared,
                    &wait,
                    &mut conn,
                    start,
                    tli,
                    archive_mode,
                    &started_with,
                ) {
                    return;
                }
            }
            // nothing to send on that timeline (libpqrcv_startstreaming)
            pgclient::Status::CommandOk => log(&msg(
                "primary server contains no more WAL on requested timeline %u",
                errors::args![tli],
            )),
            _ => {
                fatal(
                    "could not start WAL streaming: %s",
                    errors::args![r.error_message().trim_end().to_string()],
                );
                return;
            }
        }
        // WalRcvWaitForStartPosition
        set(&|s| s.status = "waiting");
        rec.wake();
        let restart = || {
            (rec.walrcv.lock().unwrap().as_ref())
                .filter(|s| s.status == "restarting")
                .map(|s| (s.receive_start_lsn, s.receive_start_tli))
        };
        loop {
            if rec.stop.load(Ordering::SeqCst)
                || rec.ended.load(Ordering::SeqCst)
                || shared.shutting_down.load(Ordering::SeqCst)
            {
                return;
            }
            if let Some(r) = restart() {
                (start, tli) = r;
                break;
            }
            let _w = wait.start(wait_event::WAL_RECEIVER_WAIT_START);
            rec.wait_progress(Duration::from_millis(100), || restart().is_some());
        }
    }
}

/// `WalRcvFetchTimeLineHistoryFiles` for timeline `tli`: unless
/// `pg_wal` has its history file, get it with TIMELINE_HISTORY
/// (`libpqrcv_readtimelinehistoryfile`) and write it
/// (`writeTimeLineHistoryFile`).
fn fetch_history(
    conn: &mut pgclient::Conn,
    smgr: &storage::Smgr,
    tli: u32,
    archive_mode: u8,
    log: &dyn Fn(&PgError),
) -> Result<(), PgError> {
    let name = format!("{tli:08X}.history");
    let path = format!("pg_wal/{name}");
    if smgr.file_exists(&path) {
        return Ok(());
    }
    log(&msg(
        "fetching timeline history file for timeline %u from primary server",
        errors::args![tli],
    ));
    let r = conn.exec(&format!("TIMELINE_HISTORY {tli}"));
    if r.status != pgclient::Status::TuplesOk {
        return Err(PgError::new(
            Severity::Fatal,
            sqlstate::PROTOCOL_VIOLATION,
            "could not receive timeline history file from the primary server: %s",
            errors::args![r.error_message().trim_end().to_string()],
        ));
    }
    if r.rows.len() != 1 || r.fields.len() != 2 {
        return Err(PgError::new(
            Severity::Fatal,
            sqlstate::PROTOCOL_VIOLATION,
            "invalid response from primary server",
            vec![],
        )
        .detail(
            "Expected 1 tuple with 2 fields, got %d tuples with %d fields.",
            errors::args![r.rows.len() as i32, r.fields.len() as i32],
        ));
    }
    if r.value(0, 0) != Some(name.as_str()) {
        return Err(PgError::new(
            Severity::Fatal,
            sqlstate::PROTOCOL_VIOLATION,
            "primary reported unexpected file name for timeline history file of timeline %u",
            errors::args![tli],
        ));
    }
    let content = r.rows[0][1].clone().unwrap_or_default();
    smgr.replace_file(&format!("{path}.tmp"), &path, &content)?;
    storage::xlogarchive::received(smgr, &name, archive_mode);
    Ok(())
}

/// The streaming part of `WalReceiverMain` from `start` on timeline `tli`:
/// write and flush what comes into `pg_wal`, answer with status and hot
/// standby feedback. `true`: the upstream ended the timeline (CopyDone,
/// then `libpqrcv_endstreaming`); `false`: stop (logged if an error).
fn stream(
    shared: &Shared,
    wait: &WaitSlot,
    conn: &mut pgclient::Conn,
    start: Lsn,
    tli: u32,
    archive_mode: u8,
    started_with: &(String, String, bool),
) -> bool {
    let log = |e: &PgError| shared.logger.log_as("walreceiver", e);
    let c = shared.cluster();
    let rec = &c.recovery;
    let set = |f: &dyn Fn(&mut WalRcvStatus)| {
        if let Some(s) = rec.walrcv.lock().unwrap().as_mut() {
            f(s)
        }
    };
    let seg_size = c.seg_size();
    let (mut written, mut flushed) = (start, start);
    let mut unsynced: Vec<String> = Vec::new();
    let mut cur_seg: Option<u64> = None;
    let mut last_recv = Instant::now();
    let mut last_reply = Instant::now() - Duration::from_secs(3600);
    let mut last_feedback = Instant::now() - Duration::from_secs(3600);
    // primary_has_standby_xmin: initially true so one feedback goes out
    let mut primary_has_xmin = true;
    let mut ping_sent = false;
    // the apply position last reported
    let reported = std::cell::Cell::new(0);
    let send_reply = |conn: &mut pgclient::Conn, written: Lsn, flushed: Lsn, ask: bool| {
        let applied = rec.replay_end.load(Ordering::SeqCst);
        reported.set(applied);
        let mut m = vec![b'r'];
        for v in [written, flushed, applied, now() as u64] {
            m.extend(v.to_be_bytes());
        }
        m.push(ask as u8);
        conn.put_copy_data(&m)
    };
    let err = loop {
        if rec.stop.load(Ordering::SeqCst)
            || rec.ended.load(Ordering::SeqCst)
            || rec.promote.load(Ordering::SeqCst)
            || shared.shutting_down.load(Ordering::SeqCst)
        {
            return false;
        }
        // matches src/backend/postmaster/startup.c StartupRereadConfig: a
        // changed primary_conninfo / primary_slot_name (or the temporary
        // slot setting, when no slot is named) restarts the walreceiver
        {
            let g = shared.guc();
            let now = (g.str("primary_conninfo"), g.str("primary_slot_name"));
            if now.0 != started_with.0
                || now.1 != started_with.1
                || (started_with.1.is_empty()
                    && g.bool("wal_receiver_create_temp_slot") != started_with.2)
            {
                shared.logger.log_as(
                    "startup",
                    &report!(
                        Log,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "WAL receiver process shutdown requested"
                    ),
                );
                shared.logger.log_as(
                    "walreceiver",
                    &report!(
                        Fatal,
                        sqlstate::ADMIN_SHUTDOWN,
                        "terminating walreceiver process due to administrator command"
                    ),
                );
                return false;
            }
        }
        let w = wait.start(wait_event::WAL_RECEIVER_MAIN);
        let ok = conn.wait(Duration::from_millis(100));
        drop(w);
        if !ok {
            break Some(conn.error_message().trim_end().to_string());
        }
        if let Some(e) = conn.take_error() {
            break Some(e.error_message().trim_end().to_string());
        }
        let mut reply_now = false;
        let mut got = false;
        while let Some(d) = conn.try_copy_data() {
            got = true;
            match d.first() {
                Some(b'w') if d.len() >= 25 => {
                    let (mut pos, send) = (be64(&d, 1), be64(&d, 17) as i64);
                    let mut data = &d[25..];
                    while !data.is_empty() {
                        let (segno, off) = (pos / seg_size, pos % seg_size);
                        let n = data.len().min((seg_size - off) as usize);
                        let path = format!("pg_wal/{}", xlog::seg_file_name(tli, segno, seg_size));
                        // XLogWalRcvWrite: a new segment is opened
                        // zero-filled (XLogFileInit); the one before is
                        // complete (XLogWalRcvClose)
                        let mut r = Ok(());
                        if cur_seg != Some(segno) {
                            if let Some(prev) = cur_seg.replace(segno)
                                && prev < segno
                            {
                                let name = xlog::seg_file_name(tli, prev, seg_size);
                                storage::xlogarchive::received(&c.smgr, &name, archive_mode);
                            }
                            r = c.smgr.extend_file(&path, seg_size);
                        }
                        if let Err(mut e) = r.and_then(|()| c.smgr.write_at(&path, off, &data[..n]))
                        {
                            e.severity = Severity::Fatal;
                            log(&e);
                            return false;
                        }
                        (c.walsnds.wal_rcv_writes).fetch_add(1, Ordering::Relaxed);
                        if !unsynced.contains(&path) {
                            unsynced.push(path);
                        }
                        pos += n as u64;
                        data = &data[n..];
                    }
                    written = written.max(pos);
                    set(&|s| {
                        s.written = written;
                        s.last_send = send;
                        s.last_receipt = now();
                    });
                    rec.notify_progress();
                }
                Some(b'k') if d.len() >= 18 => {
                    let (end, send) = (be64(&d, 1), be64(&d, 9) as i64);
                    reply_now |= d[17] != 0;
                    set(&|s| {
                        s.latest_end = end;
                        s.latest_end_time = send;
                        s.last_send = send;
                        s.last_receipt = now();
                    });
                }
                _ => {}
            }
        }
        if got {
            last_recv = Instant::now();
            ping_sent = false;
        }
        // XLogWalRcvFlush
        if written > flushed {
            for p in unsynced.drain(..) {
                if let Err(mut e) = c.smgr.sync(&p) {
                    e.severity = Severity::Fatal;
                    log(&e);
                    return false;
                }
            }
            flushed = written;
            set(&|s| s.flushed = flushed);
            rec.received.store(flushed, Ordering::SeqCst);
            rec.notify_progress();
            rec.wake();
            // cascading walsenders (WalSndWakeup)
            c.wal_wakeup().wake();
            reply_now = true;
        }
        // the upstream ended this timeline
        if conn.take_copy_done() {
            log(
                &msg("replication terminated by primary server", vec![]).detail(
                    "End of WAL reached on timeline %u at %X/%08X.",
                    errors::args![tli, hi(written), lo(written)],
                ),
            );
            if let Some(s) = cur_seg {
                let name = xlog::seg_file_name(tli, s, seg_size);
                storage::xlogarchive::received(&c.smgr, &name, archive_mode);
            }
            return end_streaming(conn, &log);
        }
        let g = shared.guc();
        let interval = Duration::from_secs(g.int("wal_receiver_status_interval").max(0) as u64);
        // XLogWalRcvSendReply: on request, after a flush, or every
        // interval; and once replay moved (WalRcvForceReply after a
        // commit for remote_apply).
        // ponytail: after any replay progress, not only commits asking
        // for apply feedback (XACT_COMPLETION_APPLY_FEEDBACK)
        reply_now |= rec.replay_end.load(Ordering::SeqCst) > reported.get();
        if reply_now || (!interval.is_zero() && last_reply.elapsed() >= interval) {
            if !send_reply(conn, written, flushed, false) {
                break Some(conn.error_message().trim_end().to_string());
            }
            last_reply = Instant::now();
        }
        // XLogWalRcvSendHSFeedback; off: one message clearing the xmins
        let hs = g.bool("hot_standby_feedback") && !interval.is_zero();
        if (hs || primary_has_xmin)
            && (!interval.is_zero() && last_feedback.elapsed() >= interval || reply_now)
        {
            let next = c.next_full_xid();
            let mut xmin = c.oldest_snapshot_xmin().unwrap_or(next as u32);
            // ProcArrayGetReplicationSlotXmin: this standby's slots hold
            // back the primary too (catalog_xmin: logical slots here)
            let older = |a: u32, b: u32| {
                if a != 0 && (b == 0 || (a.wrapping_sub(b) as i32) < 0) {
                    a
                } else {
                    b
                }
            };
            let (mut catalog_xmin, slots) = (0, c.slots.list());
            for s in &slots {
                xmin = older(s.xmin(), xmin);
                catalog_xmin = older(s.catalog_xmin(), catalog_xmin);
            }
            if !hs {
                (xmin, catalog_xmin) = (0, 0);
            }
            let epoch_of = |x: u32| (next >> 32) as u32 - u32::from(x > next as u32);
            let (epoch, catalog_epoch) = (epoch_of(xmin), epoch_of(catalog_xmin));
            let catalog_epoch = if catalog_xmin == 0 { 0 } else { catalog_epoch };
            let mut m = vec![b'h'];
            m.extend((now() as u64).to_be_bytes());
            for v in [xmin, epoch, catalog_xmin, catalog_epoch] {
                m.extend(v.to_be_bytes());
            }
            if !conn.put_copy_data(&m) {
                break Some(conn.error_message().trim_end().to_string());
            }
            last_feedback = Instant::now();
            primary_has_xmin = xmin != 0 || catalog_xmin != 0;
        }
        // wal_receiver_timeout: ping at half of it, give up at all of it
        let timeout = g.int("wal_receiver_timeout");
        if timeout > 0 {
            let t = Duration::from_millis(timeout as u64);
            if last_recv.elapsed() >= t {
                log(&PgError::new(
                    Severity::Error,
                    sqlstate::CONNECTION_FAILURE,
                    "terminating walreceiver due to timeout",
                    vec![],
                ));
                return false;
            }
            if !ping_sent && last_recv.elapsed() >= t / 2 {
                ping_sent = true;
                send_reply(conn, written, flushed, true);
            }
        }
    };
    if let Some(e) = err {
        log(&PgError::new(
            Severity::Fatal,
            sqlstate::CONNECTION_FAILURE,
            "could not receive data from WAL stream: %s",
            errors::args![e],
        ));
    }
    false
}

/// `libpqrcv_endstreaming`: our CopyDone, then the next timeline's result
/// set (ignored: the startup thread finds it in the history file) and the
/// command's end. `false` (logged): the connection is unusable.
fn end_streaming(conn: &mut pgclient::Conn, log: &dyn Fn(&PgError)) -> bool {
    let err = |m: &'static str, e: String| {
        log(&PgError::new(
            Severity::Fatal,
            sqlstate::PROTOCOL_VIOLATION,
            m,
            errors::args![e.trim_end().to_string()],
        ));
        false
    };
    if !conn.put_copy_end(None) {
        let e = conn.error_message().to_string();
        return err("could not send end-of-streaming message to primary: %s", e);
    }
    let mut r = conn.get_result();
    if let Some(t) = r
        .as_ref()
        .filter(|r| r.status == pgclient::Status::TuplesOk)
    {
        if t.rows.len() != 1 || t.fields.len() < 2 {
            log(&PgError::new(
                Severity::Fatal,
                sqlstate::PROTOCOL_VIOLATION,
                "unexpected result set after end-of-streaming",
                vec![],
            ));
            return false;
        }
        r = conn.get_result();
    }
    match r {
        Some(r) if r.status == pgclient::Status::CommandOk => {}
        r => {
            let e = r.map_or_else(|| conn.error_message().to_string(), |r| r.error_message());
            return err("error reading result of streaming command: %s", e);
        }
    }
    if let Some(r) = conn.get_result() {
        return err(
            "unexpected result after CommandComplete: %s",
            r.error_message(),
        );
    }
    true
}
