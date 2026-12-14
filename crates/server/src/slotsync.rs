//! The slotsync worker (replication/logical/slotsync.c
//! `ReplSlotSyncWorkerMain`, started like postmaster.c does): on a hot
//! standby with `sync_replication_slots`, keeps the primary's failover
//! slots synchronized ([`query::slotsync`]); and `ShutDownSlotSync` at
//! promotion.

use crate::session::{ProcSlot, Registered, Session, encoding_name};
use crate::{Flags, Handle, Shared};
use errors::{PgError, Severity, error, report, sqlstate};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const BACKEND: &str = "slotsync worker";
/// `SLOTSYNC_RESTART_INTERVAL_SEC`.
const RESTART_INTERVAL: Duration = Duration::from_secs(10);
const BOOTSTRAP_SUPERUSERID: storage::Oid = 10;

fn log_msg(m: &'static str) -> PgError {
    PgError::new(Severity::Log, sqlstate::SUCCESSFUL_COMPLETION, m, vec![])
}

/// The postmaster's part (ServerLoop's start of the worker): while the
/// standby is in recovery, start the worker when it should run, again on
/// a reload, after it exits (not within [`RESTART_INTERVAL`] of its last
/// start, `SlotSyncWorkerCanRestart`) and once a minute.
pub fn launcher(shared: Arc<Shared>) {
    let c = shared.cluster();
    let mut seen = u64::MAX;
    let mut next = Instant::now();
    loop {
        if !c.in_recovery()
            || shared.shutting_down.load(Ordering::SeqCst)
            || shared.crashed.load(Ordering::SeqCst)
        {
            return;
        }
        let reloads = shared.reloads.load(Ordering::SeqCst);
        let hot = c.recovery.consistent.load(Ordering::SeqCst) && shared.guc().bool("hot_standby");
        if hot && (reloads != seen || Instant::now() >= next) {
            seen = reloads;
            next = Instant::now() + Duration::from_secs(60);
            let g = shared.guc();
            if g.bool("sync_replication_slots") {
                match query::slotsync::validate_params(&g, query::slotsync::logical_decoding_enabled(&c)) {
                    Err(mut e) => {
                        e.severity = Severity::Log;
                        shared.logger.log_as("postmaster", &e);
                    }
                    Ok(()) => {
                        let last = c.slots.sync.lock().unwrap().last_start;
                        match last.filter(|t| t.elapsed() < RESTART_INTERVAL) {
                            Some(t) => next = t + RESTART_INTERVAL,
                            None => {
                                c.slots.sync.lock().unwrap().last_start = Some(Instant::now());
                                drop(g);
                                worker(&shared);
                                next = Instant::now();
                            }
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Why the worker's main loop ended.
enum Exit {
    /// Logged already (or nothing to say).
    Quiet,
    Error(PgError),
}

/// One run of the worker, until promotion, a parameter change, an error
/// or shutdown.
fn worker(shared: &Arc<Shared>) {
    let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
    let log = |e: &PgError| shared.logger.log_as(BACKEND, e);
    let c = shared.cluster();
    match query::slotsync::start_syncing(&c, pid, true) {
        Ok(true) => {}
        // promotion: DEBUG1 "will not start"
        Ok(false) => return,
        Err(mut e) => {
            e.severity = Severity::Error;
            return log(&e);
        }
    }
    // slotsync_worker_onexit (Registered: ReplicationSlotCleanup(false))
    struct Done<'a>(&'a storage::Cluster);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            query::slotsync::stop_syncing(self.0);
        }
    }
    let _done = Done(&c);
    log(&log_msg("slot sync worker started"));
    let flags = Arc::new(Flags::default());
    shared.sessions.lock().unwrap().insert(
        pid,
        Handle {
            key: Vec::new(),
            flags: flags.clone(),
            wake: Box::new(|| {}),
            kill: Box::new(|| {}),
            db: 0,
            user: String::new(),
            superuser: true,
            autovacuum: false,
        },
    );
    let _registered = Registered(shared, pid);
    if let Exit::Error(mut e) = run(shared, pid, &flags) {
        if e.severity < Severity::Error {
            e.severity = Severity::Error;
        }
        log(&e);
    }
}

fn run(shared: &Arc<Shared>, pid: i32, flags: &Arc<Flags>) -> Exit {
    let c = shared.cluster();
    let g = shared.guc();
    let conninfo = g.str("primary_conninfo").to_string();
    let started_with = (
        conninfo.clone(),
        g.str("primary_slot_name").to_string(),
        g.bool("hot_standby_feedback"),
    );
    let dbname = match query::slotsync::dbname_from_conninfo(&conninfo) {
        Ok(d) => d,
        Err(e) => return Exit::Error(e),
    };
    let Some(proc) = shared.procs.lock().unwrap().pop_front() else {
        return Exit::Quiet;
    };
    let _proc = ProcSlot(shared, proc);
    // InitPostgres(dbname)
    let db = match shared.catalogs().shared() {
        Ok(s) => s.database_by_name(&dbname).map(|d| (d.oid, d.encoding)),
        Err(e) => return Exit::Error(e),
    };
    let Some((db, encoding)) = db else {
        let mut e = error!(
            sqlstate::UNDEFINED_DATABASE,
            "database \"%s\" does not exist",
            dbname.as_str()
        );
        e.severity = Severity::Fatal;
        return Exit::Error(e);
    };
    let cat = match shared.catalogs().get(db, &dbname) {
        Ok(c) => c,
        Err(e) => return Exit::Error(e),
    };
    let Some(user) = cat.authid(BOOTSTRAP_SUPERUSERID).map(|r| r.rolname.clone()) else {
        return Exit::Quiet;
    };
    let mut guc = (*g).clone();
    // an always-secure search path
    let opts = [("search_path".to_string(), String::new())];
    if let Err(e) = guc.start_backend(&user, true, &opts, encoding_name(encoding)) {
        return Exit::Error(e);
    }
    let mut sess = Session::new(
        shared,
        (pid, proc),
        (cat, &dbname),
        (&user, true),
        guc,
        flags.clone(),
    );
    sess.log.with(|l| {
        l.backend = BACKEND;
        l.pid = pid;
    });
    let now = query::pgstat::now();
    shared.stats.set_backend(pid, |b| {
        b.aux = BACKEND;
        b.db = db;
        b.user = BOOTSTRAP_SUPERUSERID;
        b.backend_start = now;
        b.proc_number = proc;
        b.state = "active";
        b.wait = sess.wait.clone();
    });
    let app = match g.str("cluster_name") {
        "" => BACKEND.to_string(),
        n => format!("{n}_{BACKEND}"),
    };
    drop(g);
    let mut conn = match query::slotsync::connect(&conninfo, &app) {
        Ok(c) => c,
        Err(e) => return Exit::Error(e),
    };
    if let Err(e) = query::slotsync::validate_remote_info(&mut conn, &started_with.1) {
        return Exit::Error(e);
    }
    let mut seen = shared.reloads.load(Ordering::SeqCst);
    let mut nap = 200;
    loop {
        // ProcessSlotSyncMessage, slotsync_reread_config, die
        if query::slotsync::stop_signaled(&c) {
            sess.log.log(&log_msg(
                "replication slot synchronization worker will stop because promotion is triggered",
            ));
            return Exit::Quiet;
        }
        if flags.terminate.load(Ordering::SeqCst) || shared.shutting_down.load(Ordering::SeqCst) {
            return Exit::Quiet;
        }
        let reloads = shared.reloads.load(Ordering::SeqCst);
        if reloads != seen {
            seen = reloads;
            let g = shared.guc();
            if !g.bool("sync_replication_slots") {
                sess.log.log(&report!(
                    Log,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "replication slot synchronization worker will stop because \"%s\" is disabled",
                    "sync_replication_slots"
                ));
                return Exit::Quiet;
            }
            let now = (
                g.str("primary_conninfo").to_string(),
                g.str("primary_slot_name").to_string(),
                g.bool("hot_standby_feedback"),
            );
            if now != started_with {
                sess.log.log(&log_msg(
                    "replication slot synchronization worker will restart because of a parameter change",
                ));
                // the launcher may start it again at once
                c.slots.sync.lock().unwrap().last_start = None;
                return Exit::Quiet;
            }
        }
        let r = crate::walsender::in_xact(&mut sess, |io| {
            let remote = query::slotsync::fetch_remote_slots(&mut conn, None)?;
            let mut pending = false;
            query::slotsync::synchronize_slots(io, &remote, &mut pending)
        });
        let updated = match r {
            Ok(u) => u,
            Err(e) => {
                // (logged by the session's error path, which aborts)
                let mut out = Vec::new();
                sess.error(&mut out, e);
                return Exit::Quiet;
            }
        };
        // wait_for_slot_activity
        nap = query::slotsync::next_naptime(nap, updated);
        let until = Instant::now() + Duration::from_millis(nap);
        while Instant::now() < until
            && !query::slotsync::stop_signaled(&c)
            && !flags.terminate.load(Ordering::SeqCst)
            && shared.reloads.load(Ordering::SeqCst) == seen
        {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// `ShutDownSlotSync` (FinishWalRecovery): synchronization stops for
/// good; waits for the worker or a `pg_sync_replication_slots()` to end.
/// A standby's synced slots then count as inactive since now.
pub fn shut_down(shared: &Shared) {
    let c = shared.cluster();
    c.slots.sync.lock().unwrap().stop_signaled = true;
    while c.slots.sync.lock().unwrap().syncing {
        std::thread::sleep(Duration::from_millis(10));
    }
    if c.recovery.standby.load(Ordering::SeqCst) {
        c.slots.touch_synced(query::pgstat::now());
    }
}
