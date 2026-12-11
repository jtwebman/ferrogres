//! Standby mode and archive recovery (src/backend/access/transam/
//! xlogrecovery.c `StandbyMode`, `PerformWalRecovery`,
//! `WaitForWALToBecomeAvailable`; xlog.c `StartupXLOG`'s end of recovery,
//! `CreateRestartPoint`; timeline.c): replay runs on the live cluster
//! (hot standby) through the shared buffers and SLRU caches while
//! sessions read; the server's startup thread feeds it WAL ([`Hooks`]:
//! `pg_wal`, `restore_command`, the walreceiver) and ends it by promotion.
//!
//! Hot standby's snapshots: replayed xids get dummy proc array entries
//! (`Cluster::known_assigned_add`) until their commit or abort, and an
//! `XLOG_RUNNING_XACTS` expires those older than its oldest running xid
//! (procarray.c KnownAssignedXids).
//!
//! ponytail: one timeline per run (no following the primary across a
//! timeline switch; `recovery_target_timeline` only reads history files at
//! promotion); restartpoints at every replayed checkpoint, in the replay
//! thread, and they keep old WAL segments; no recovery targets; no replay
//! conflicts (a cleanup record doesn't wait for or cancel queries: rows
//! a standby query still needs may go, as with `max_standby_*_delay = 0`
//! minus the cancel); before the first `XLOG_RUNNING_XACTS` after starting
//! from an online checkpoint, snapshots miss the transactions running at it.

use crate::control::ControlFile;
use crate::xlog::{self, Lsn, RM_XLOG_ID};
use crate::xlogreader::{Reader, Rec};
use crate::xlogrecovery::Redo;
use crate::{Cluster, Smgr, u32_at, u64_at};
use errors::{PgError, Result, report, sqlstate};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// `DB_SHUTDOWNED_IN_RECOVERY`, `DB_IN_ARCHIVE_RECOVERY`.
const DB_SHUTDOWNED_IN_RECOVERY: u32 = 2;
const DB_IN_ARCHIVE_RECOVERY: u32 = 5;
const XLOG_END_OF_RECOVERY: u8 = 0x90;
const XLOG_SWITCH: u8 = 0x40;

/// The signal files (xlogrecovery.c `STANDBY_SIGNAL_FILE`, `RECOVERY_SIGNAL_FILE`).
pub const STANDBY_SIGNAL: &str = "standby.signal";
pub const RECOVERY_SIGNAL: &str = "recovery.signal";
/// pg_ctl promote's trigger file (`PROMOTE_SIGNAL_FILE`).
pub const PROMOTE_SIGNAL: &str = "promote";

/// `RecoveryPauseState`.
pub const NOT_PAUSED: u8 = 0;
pub const PAUSE_REQUESTED: u8 = 1;
pub const PAUSED: u8 = 2;

fn hi(l: Lsn) -> u32 {
    (l >> 32) as u32
}
fn lo(l: Lsn) -> u32 {
    l as u32
}

/// The walreceiver as `pg_stat_wal_receiver` shows it (`WalRcvData`).
#[derive(Clone, Debug, Default)]
pub struct WalRcvStatus {
    pub pid: i32,
    pub status: &'static str,
    pub receive_start_lsn: Lsn,
    pub receive_start_tli: u32,
    pub written: Lsn,
    pub flushed: Lsn,
    pub received_tli: u32,
    /// Timestamps (µs since 2000-01-01; 0: none).
    pub last_send: i64,
    pub last_receipt: i64,
    pub latest_end: Lsn,
    pub latest_end_time: i64,
    pub slot_name: String,
    pub sender_host: String,
    pub sender_port: i32,
    pub conninfo: String,
}

/// Recovery state shared with sessions and the walreceiver
/// (`XLogRecoveryCtl`).
#[derive(Debug, Default)]
pub struct Recovery {
    /// End of the last record replayed (`lastReplayedEndRecPtr`) and its
    /// timeline.
    pub replay_end: AtomicU64,
    pub replay_tli: AtomicU32,
    /// `recoveryLastXTime` (0: none yet).
    pub last_xact_time: AtomicI64,
    /// Flushed by the walreceiver (`flushedUpto`).
    pub received: AtomicU64,
    pub received_tli: AtomicU32,
    /// [`NOT_PAUSED`], [`PAUSE_REQUESTED`], [`PAUSED`].
    pub pause: AtomicU8,
    /// Promotion was asked for (`CheckForStandbyTrigger`).
    pub promote: AtomicBool,
    /// Shutdown asks replay to stop.
    pub stop: AtomicBool,
    /// Replay reached a consistent state: sessions may connect.
    pub consistent: AtomicBool,
    /// In standby mode (standby.signal), not just archive recovery.
    pub standby: AtomicBool,
    /// The startup thread left (promoted, stopped or failed).
    pub ended: AtomicBool,
    wake: Mutex<bool>,
    cv: Condvar,
    /// WAIT FOR LSN sleeps here (`xlogwait.c`): replay, the walreceiver's
    /// write/flush positions and the end of recovery signal it.
    progress: Mutex<()>,
    progress_cv: Condvar,
    /// The walreceiver, while one runs.
    pub walrcv: Mutex<Option<WalRcvStatus>>,
    /// The last checkpoint replayed and not yet a restartpoint:
    /// `(record start, CheckPoint)`.
    restart: Mutex<Option<(Lsn, Vec<u8>)>>,
}

impl Recovery {
    /// Wake the startup thread (`WakeupRecovery`).
    pub fn wake(&self) {
        *self.wake.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.cv.notify_all();
    }

    /// A position WAIT FOR LSN may wait on moved, or recovery ended
    /// (`WaitLSNWakeup`).
    pub fn notify_progress(&self) {
        drop(self.progress.lock().unwrap_or_else(|e| e.into_inner()));
        self.progress_cv.notify_all();
    }

    /// Sleep up to `d` until `done()` (checked under the lock, so a
    /// [`Recovery::notify_progress`] is never missed).
    pub fn wait_progress(&self, d: Duration, done: impl Fn() -> bool) {
        let g = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        drop(self.progress_cv.wait_timeout_while(g, d, |_| !done()));
    }

    /// Wait up to `d` for [`Recovery::wake`].
    pub fn wait(&self, d: Duration) {
        let g = self.wake.lock().unwrap_or_else(|e| e.into_inner());
        let mut g = (self.cv.wait_timeout_while(g, d, |w| !*w))
            .unwrap_or_else(|e| e.into_inner())
            .0;
        *g = false;
    }
}

/// What the startup thread does for replay.
pub trait Hooks {
    /// No valid record at `pos` (on timeline `tli`): fetch or wait for
    /// more WAL (`WaitForWALToBecomeAvailable`). `false`: recovery ends
    /// here (promotion, the end of archive recovery, shutdown).
    fn need_wal(&mut self, pos: Lsn, tli: u32) -> bool;
    /// Records were replayed up to `end`; `catalog`: one committed
    /// catalog changes (relcache invalidation).
    fn replayed(&mut self, end: Lsn, catalog: bool);
    /// Replay reached a consistent state at `lsn`.
    fn consistent(&mut self, lsn: Lsn);
    /// A cleanup record is about to remove rows the snapshots of the
    /// backends `pids` may still see (`ResolveRecoveryConflictWithSnapshot`):
    /// wait for them up to `max_standby_*_delay`, then cancel them.
    /// [`Cluster::snapshot_conflicts`] tells who still conflicts.
    fn conflict(&mut self, horizon: u32, db: crate::Oid);
}

/// How replay ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Promoted to the new timeline.
    Promoted(u32),
    /// Shutdown stopped it.
    Stopped,
}

impl Cluster {
    /// `RecoveryInProgress()`.
    pub fn in_recovery(&self) -> bool {
        self.buffers.recovery.load(Ordering::SeqCst)
    }

    /// Open a folder for standby mode or archive recovery (a signal file
    /// is there): no crash recovery, no WAL; `pg_control` says "in
    /// archive recovery". [`run`] replays.
    pub fn open_recovery(
        datadir: impl Into<std::path::PathBuf>,
        wal: xlog::WalSettings,
        shared_buffers: usize,
        standby: bool,
    ) -> Result<Cluster> {
        let mut c = Cluster::open(datadir)?;
        let st = std::sync::Arc::get_mut(&mut c.st).expect("not shared yet");
        st.buffers.wal_settings = wal;
        st.buffers.recovery.store(true, Ordering::SeqCst);
        st.slots = crate::slot::Slots::load(&st.smgr)?;
        st.recovery.standby.store(standby, Ordering::SeqCst);
        (st.recovery.replay_tli).store(st.control.timeline, Ordering::SeqCst);
        c.set_shared_buffers(shared_buffers);
        let mut w = xlog::Wal::new(&c.smgr, &c.control.raw)?;
        w.set_state(&c.smgr, DB_IN_ARCHIVE_RECOVERY)?;
        let (x, m) = (c.control.oldest_xid, c.control.oldest_multi);
        let (xdb, mdb) = (c.control.oldest_xid_db, c.control.oldest_multi_db);
        c.set_xid_limit(x, xdb, None);
        c.set_multixact_limit(m, mdb, None);
        Ok(c)
    }

    /// `CreateRestartPoint`: everything replayed is on disk and
    /// `pg_control` points at the last checkpoint replayed, so a restart
    /// replays from its redo point. `shutdown`: the standby stops
    /// (`DB_SHUTDOWNED_IN_RECOVERY`).
    pub fn restartpoint(&self, shutdown: bool) -> Result<()> {
        let _one = self.checkpointing.lock().unwrap_or_else(|e| e.into_inner());
        let ckpt = self.recovery.restart.lock().unwrap().take();
        self.buffers.flush(&self.smgr, self.checksums())?;
        self.clog.flush(&self.smgr)?;
        self.commit_ts.flush(&self.smgr)?;
        self.subtrans.flush(&self.smgr)?;
        self.multixact.flush(&self.smgr)?;
        let control = ControlFile::read(&self.smgr)?;
        let mut w = xlog::Wal::new(&self.smgr, &control.raw)?;
        let c = &mut w.control;
        if let Some((lsn, cp)) = ckpt {
            c[32..40].copy_from_slice(&lsn.to_le_bytes());
            let at = xlog::CONTROL_CHECKPOINT_COPY;
            c[at..at + cp.len()].copy_from_slice(&cp);
        }
        let end = self.recovery.replay_end.load(Ordering::SeqCst);
        if end > u64_at(c, 144) {
            c[144..152].copy_from_slice(&end.to_le_bytes());
            let tli = self.recovery.replay_tli.load(Ordering::SeqCst);
            c[152..156].copy_from_slice(&tli.to_le_bytes());
        }
        let state = if shutdown {
            DB_SHUTDOWNED_IN_RECOVERY
        } else {
            DB_IN_ARCHIVE_RECOVERY
        };
        w.set_state(&self.smgr, state)?;
        // the segments before its redo point go (KeepLogSeg)
        let redo = u64_at(&w.control, xlog::CONTROL_CHECKPOINT_COPY);
        w.settings = self.buffers.wal_settings;
        // XLogArchiveCheckDone in archive recovery: only archive_mode=always
        // archives here
        if w.settings.archive_mode != crate::xlogarchive::ARCHIVE_MODE_ALWAYS {
            w.settings.archive_mode = crate::xlogarchive::ARCHIVE_MODE_OFF;
        }
        w.slot_min_lsn = self.slots.checkpoint(&self.smgr)?;
        w.remove_before(&self.smgr, redo, end);
        Ok(())
    }
}

/// The `snapshotConflictHorizon` of a cleanup record and its database:
/// heap pruning (`xl_heap_prune`) and btree deletion (`xl_btree_delete`).
// ponytail: those two; hash/GiST/SP-GiST deletes and btree page reuse
// don't conflict here yet.
fn conflict_horizon(r: &Rec) -> Option<(u32, crate::Oid)> {
    let db = r.blocks.first()?.rel.db;
    let horizon = match (r.rmid, r.op()) {
        (xlog::RM_HEAP2_ID, 0x10..=0x30) if r.main.len() >= 6 => {
            (u16::from_le_bytes([r.main[0], r.main[1]]) & (1 << 3) != 0)
                .then(|| u32_at(&r.main, 2))?
        }
        (xlog::RM_BTREE_ID, 0x70) if r.main.len() >= 4 => u32_at(&r.main, 0),
        _ => return None,
    };
    (horizon >= crate::clog::FIRST_NORMAL_XID).then_some((horizon, db))
}

impl Cluster {
    /// `GetConflictingVirtualXIDs`: the backends (pids) of database `db`
    /// whose snapshot xmin is at most `horizon`.
    pub fn snapshot_conflicts(&self, horizon: u32, db: crate::Oid) -> Vec<i32> {
        let st = self.transam.lock();
        (st.xmins.iter())
            .filter(|e| (e.3 == db || e.3 == 0) && !crate::xact::xid_precedes(horizon, e.1))
            .map(|e| self.locks.pid_of(e.0))
            .filter(|&p| p != 0)
            .collect()
    }
}

/// `readTimeLineHistory`: the timelines before `tli` and where each ended
/// (`(tli, switchpoint)`), from `pg_wal/<tli>.history` (none for 1 or a
/// missing file).
pub fn read_history(smgr: &Smgr, tli: u32) -> Vec<(u32, Lsn)> {
    let path = format!("pg_wal/{tli:08X}.history");
    let mut buf = vec![0u8; 1 << 16];
    let n = smgr.read_at(&path, 0, &mut buf).unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..n]);
    text.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            let t = f.next()?.parse().ok()?;
            let (h, l) = f.next()?.split_once('/')?;
            let lsn = u64::from_str_radix(h, 16).ok()? << 32 | u64::from_str_radix(l, 16).ok()?;
            Some((t, lsn))
        })
        .collect()
}

/// `PerformWalRecovery` on a cluster opened by
/// [`Cluster::open_recovery`]: replay from the last checkpoint (or
/// restartpoint) on, asking `hooks` for WAL at its end, until promotion or
/// shutdown; then the end of recovery (`StartupXLOG`'s tail): a new
/// timeline, its history file, `XLOG_END_OF_RECOVERY` and the
/// end-of-recovery checkpoint, and the WAL opens for writing.
pub fn run(c: &Cluster, hooks: &mut dyn Hooks, log: &mut dyn FnMut(PgError)) -> Result<Outcome> {
    let smgr = &c.smgr;
    let control = ControlFile::read(smgr)?;
    let rec = &c.recovery;
    let tli = control.timeline;
    if rec.standby.load(Ordering::SeqCst) {
        log(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "entering standby mode"
        ));
    } else {
        log(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "starting archive recovery"
        ));
    }
    let mut reader = Reader::new(smgr, &control);
    // ReadCheckpointRecord
    let ckpt: Rec = match read_rec(rec, &mut reader, hooks, log, control.checkpoint, None, tli)? {
        Some(r)
            if r.rmid == RM_XLOG_ID
                && matches!(
                    r.op(),
                    xlog::XLOG_CHECKPOINT_SHUTDOWN | xlog::XLOG_CHECKPOINT_ONLINE
                ) =>
        {
            r
        }
        Some(_) => {
            return Err(report!(
                Panic,
                sqlstate::DATA_CORRUPTED,
                "could not locate a valid checkpoint record at %X/%08X",
                hi(control.checkpoint),
                lo(control.checkpoint)
            ));
        }
        None => return Ok(Outcome::Stopped),
    };
    let pool = c.buffers.redo_pool();
    let mut redo = Redo::new(smgr, &control, pool, (&c.clog, &c.commit_ts, &c.multixact));
    if control.raw[xlog::CONTROL_TRACK_COMMIT_TS] != 0 {
        c.commit_ts.activate(smgr, redo.next_xid as u32)?;
    }
    let clog = &c.clog;
    let states = crate::twophase::read_dir(
        smgr,
        redo.next_xid,
        &mut |x| Ok(clog.status(smgr, x)? != crate::clog::XidStatus::InProgress),
        log,
    )?;
    redo.twophase = states.into_iter().map(|(f, s)| (f, s, true)).collect();
    // Hot standby: what runs is known from a shutdown checkpoint (nothing)
    // or the first XLOG_RUNNING_XACTS.
    let mut latest = (redo.next_xid as u32).wrapping_sub(1);
    let mut initialized = ckpt.op() == xlog::XLOG_CHECKPOINT_SHUTDOWN;
    let min_recovery = u64_at(&control.raw, 144).max(ckpt.end);
    let mut backup = crate::backup::BackupEnd::from_control(&control.raw);
    let (mut pos, mut prev) = if control.redo < control.checkpoint {
        (control.redo, None)
    } else {
        (ckpt.end, Some(ckpt.lsn))
    };
    log(report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "redo starts at %X/%08X",
        hi(if control.redo < control.checkpoint {
            control.redo
        } else {
            ckpt.end
        }),
        lo(if control.redo < control.checkpoint {
            control.redo
        } else {
            ckpt.end
        })
    ));
    rec.replay_end.store(pos, Ordering::SeqCst);
    let mut last = ckpt.lsn;
    let mut consistent = false;
    let check_consistent = |at: Lsn,
                            consistent: &mut bool,
                            backup: &crate::backup::BackupEnd,
                            hooks: &mut dyn Hooks| {
        if !*consistent && !backup.pending() && at >= min_recovery {
            *consistent = true;
            rec.consistent.store(true, Ordering::SeqCst);
            hooks.consistent(at);
        }
    };
    check_consistent(pos, &mut consistent, &backup, hooks);
    let mut ids = (redo.next_xid, redo.next_oid);
    let started = std::time::Instant::now();
    let promoted = loop {
        if rec.stop.load(Ordering::SeqCst) {
            break false;
        }
        if rec.pause.load(Ordering::SeqCst) != NOT_PAUSED {
            // recoveryPausesHere
            rec.pause.store(PAUSED, Ordering::SeqCst);
            while rec.pause.load(Ordering::SeqCst) == PAUSED
                && !rec.stop.load(Ordering::SeqCst)
                && !rec.promote.load(Ordering::SeqCst)
                && !c.smgr.file_exists(PROMOTE_SIGNAL)
            {
                rec.wait(Duration::from_millis(100));
            }
            // promotion ends a pause (the trigger is checked for WAL next)
            if rec.pause.load(Ordering::SeqCst) == PAUSED {
                rec.pause.store(NOT_PAUSED, Ordering::SeqCst);
                if !rec.stop.load(Ordering::SeqCst) && !hooks.need_wal(pos, tli) {
                    break !rec.stop.load(Ordering::SeqCst);
                }
            }
            continue;
        }
        let Some(r) = read_rec(rec, &mut reader, hooks, log, pos, prev, tli)? else {
            break !rec.stop.load(Ordering::SeqCst);
        };
        if r.xid != 0 {
            c.known_assigned_add(&mut latest, r.xid);
        }
        if let Some((horizon, db)) = conflict_horizon(&r)
            && !c.snapshot_conflicts(horizon, db).is_empty()
        {
            hooks.conflict(horizon, db);
        }
        redo.apply(&r)?;
        redo.warnings.drain(..).for_each(&mut *log);
        if backup.replayed(&r, log) {
            c.reached_end_of_backup(r.end, tli)?;
        }
        let mut catalog = false;
        if let Some((xids, ts, commit)) = redo.ended.take() {
            c.known_assigned_end(&xids);
            rec.last_xact_time.store(ts, Ordering::SeqCst);
            catalog = commit && redo.catalog_xids.iter().any(|x| xids.contains(x));
            redo.catalog_xids.retain(|x| !xids.contains(x));
            catalog |= std::mem::take(&mut redo.invals);
        }
        if r.rmid == xlog::RM_STANDBY_ID && r.op() == 0x10 {
            // xl_running_xacts {xcnt, subxcnt, overflow, nextXid,
            // oldestRunningXid, latestCompletedXid, xids[]}
            let m = &r.main;
            let (n, next, oldest) = (u32_at(m, 0) as usize, u32_at(m, 12), u32_at(m, 16));
            if !initialized {
                let sub = u32_at(m, 4) as usize;
                for i in 0..n + sub {
                    let x = u32_at(m, 24 + 4 * i);
                    let mut l = x.wrapping_sub(1);
                    c.known_assigned_add(&mut l, x);
                }
                if crate::xact::xid_precedes(latest, next.wrapping_sub(1)) {
                    latest = next.wrapping_sub(1);
                }
                initialized = true;
            }
            c.known_assigned_expire(Some(oldest));
        }
        if (redo.next_xid, redo.next_oid) != ids {
            ids = (redo.next_xid, redo.next_oid);
            c.set_next_ids(ids.0, ids.1);
        }
        if r.rmid == RM_XLOG_ID
            && matches!(
                r.op(),
                xlog::XLOG_CHECKPOINT_SHUTDOWN | xlog::XLOG_CHECKPOINT_ONLINE
            )
        {
            *rec.restart.lock().unwrap() = Some((r.lsn, r.main.clone()));
        }
        (prev, last) = (Some(r.lsn), r.lsn);
        pos = if r.rmid == RM_XLOG_ID && r.op() == XLOG_SWITCH {
            r.end.next_multiple_of(reader.seg_size())
        } else {
            r.end
        };
        rec.replay_end.store(r.end, Ordering::SeqCst);
        rec.notify_progress();
        if rec.restart.lock().unwrap().is_some() {
            // CheckPointTwoPhase: prepared transactions replayed so far
            // get their state files
            for (fxid, state, ondisk) in &mut redo.twophase {
                if !*ondisk {
                    crate::twophase::write_file(smgr, *fxid, state)?;
                    *ondisk = true;
                }
            }
            c.restartpoint(false)?;
        }
        check_consistent(r.end, &mut consistent, &backup, hooks);
        hooks.replayed(r.end, catalog);
    };
    if !promoted {
        return Ok(Outcome::Stopped);
    }
    backup.check_end()?;
    log(report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "redo done at %X/%08X system usage: %s",
        hi(last),
        lo(last),
        format!("elapsed: {:.2} s", started.elapsed().as_secs_f64())
    ));
    let end = rec.replay_end.load(Ordering::SeqCst).max(pos);
    end_of_recovery(c, redo, end, last, tli, log).map(Outcome::Promoted)
}

/// The record at `pos` (`prev`: the one before), waiting for WAL through
/// `hooks`; `None` if recovery ends first. Why WAL ended is logged once
/// (xlogrecovery.c `emode_for_corrupt_record`).
fn read_rec(
    rec: &Recovery,
    reader: &mut Reader,
    hooks: &mut dyn Hooks,
    log: &mut dyn FnMut(PgError),
    pos: Lsn,
    prev: Option<Lsn>,
    tli: u32,
) -> Result<Option<Rec>> {
    let mut logged = false;
    loop {
        match reader.read(pos, prev)? {
            Ok(r) => return Ok(Some(r)),
            Err(why) => {
                reader.forget();
                // streaming: the walreceiver's progress, not an error
                if !std::mem::replace(&mut logged, true) && rec.received.load(Ordering::SeqCst) == 0
                {
                    log(why);
                }
                if !hooks.need_wal(pos, tli) {
                    return Ok(None);
                }
            }
        }
    }
}

/// `StartupXLOG` after redo: a new timeline from `end` (the end of the
/// last record, which started at `last`, on `old_tli`), and the WAL opens.
fn end_of_recovery(
    c: &Cluster,
    redo: Redo,
    end: Lsn,
    last: Lsn,
    old_tli: u32,
    log: &mut dyn FnMut(PgError),
) -> Result<u32> {
    let smgr = &c.smgr;
    let (next_xid, next_oid) = (redo.next_xid, redo.next_oid);
    let (params, oldest) = (redo.params, redo.oldest_xid);
    let twophase = std::mem::take(&mut { redo }.twophase);
    for (fxid, state, ondisk) in &twophase {
        if !ondisk {
            crate::twophase::write_file(smgr, *fxid, state)?;
        }
    }
    // findNewestTimeLine + 1
    let mut tli = old_tli + 1;
    while smgr.file_exists(&format!("pg_wal/{:08X}.history", tli)) {
        tli += 1;
    }
    log(report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "selected new timeline ID: %u",
        tli
    ));
    // writeTimeLineHistory: the parent's lines, then the switch
    let parent = format!("pg_wal/{old_tli:08X}.history");
    let mut buf = vec![0u8; 1 << 16];
    let n = smgr.read_at(&parent, 0, &mut buf).unwrap_or(0);
    let mut hist = buf[..n].to_vec();
    if !hist.is_empty() && !hist.ends_with(b"\n") {
        hist.push(b'\n');
    }
    hist.extend(
        format!(
            "{old_tli}\t{:X}/{:08X}\tno recovery target specified\n",
            hi(end),
            lo(end)
        )
        .bytes(),
    );
    let name = format!("{tli:08X}.history");
    smgr.replace_file(
        &format!("pg_wal/{name}.tmp"),
        &format!("pg_wal/{name}"),
        &hist,
    )?;
    crate::xlogarchive::notify(smgr, &name);
    // XLogInitNewTimeline: the last segment, up to the switch, under the
    // new timeline's name
    let control = ControlFile::read(smgr)?;
    let seg = u32_at(&control.raw, 240) as u64;
    let segno = end / seg;
    let from = format!("pg_wal/{}", xlog::seg_file_name(old_tli, segno, seg));
    let to = format!("pg_wal/{}", xlog::seg_file_name(tli, segno, seg));
    let upto = (end % seg) as usize;
    let mut data = vec![0u8; seg as usize];
    let got = smgr.read_at(&from, 0, &mut data[..upto]).unwrap_or(0);
    if got < upto {
        data[got..upto].fill(0);
    }
    smgr.write_at(&to, 0, &data)?;
    smgr.sync(&to)?;
    // Everything replayed reaches the disk before the new timeline's
    // checkpoint (the end-of-recovery checkpoint's CheckPointGuts).
    *c.recovery.restart.lock().unwrap() = None;
    c.buffers.flush(smgr, c.checksums())?;
    c.clog.flush(smgr)?;
    c.commit_ts.flush(smgr)?;
    c.subtrans.flush(smgr)?;
    c.multixact.flush(smgr)?;
    let mut wal = xlog::Wal::new(smgr, &control.raw)?;
    wal.set_timeline(tli, old_tli);
    let mut wal = wal.at(smgr, end, last)?;
    wal.settings = c.buffers.wal_settings;
    if let Some(p) = params {
        for (k, v) in p.into_iter().enumerate() {
            let at = 180 + 4 * k;
            if k == 1 || k == 7 {
                wal.control[at] = v as u8;
            } else {
                wal.control[at..at + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
    }
    // minRecoveryPoint goes with recovery
    wal.control[144..156].fill(0);
    // CreateEndOfRecoveryRecord: xl_end_of_recovery {end_time,
    // ThisTimeLineID, PrevTimeLineID, wal_level}
    let mut r = xlog::Record::new(RM_XLOG_ID, XLOG_END_OF_RECOVERY, 0);
    use xlog::Put;
    (r.main)
        .u64(xlog::timestamp_now() as u64)
        .u32(tli)
        .u32(old_tli)
        .u32(u32_at(&wal.control, 180));
    wal.insert_simple(smgr, &r)?;
    wal.set_multi(c.multixact.counters());
    wal.set_oldest_xid(oldest.0, oldest.1);
    wal.set_commit_ts(c.commit_ts.limits());
    wal.slot_min_lsn = c.slots.checkpoint(smgr)?;
    wal.checkpoint(smgr, true, next_xid, next_oid, 0)?;
    c.set_next_ids(next_xid, next_oid);
    c.known_assigned_expire(None);
    c.buffers.install_wal(wal);
    c.recovery.replay_tli.store(tli, Ordering::SeqCst);
    c.buffers.recovery.store(false, Ordering::SeqCst);
    c.recovery.notify_progress();
    // the signal files go (stock removes them before the new timeline)
    for f in [STANDBY_SIGNAL, RECOVERY_SIGNAL, PROMOTE_SIGNAL] {
        let _ = smgr.remove_file(f);
    }
    c.restore_twophase(log)?;
    // DB_IN_PRODUCTION from here
    c.buffers.with_wal(true, |_, _| Ok(()))?;
    log(report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "archive recovery complete"
    ));
    Ok(tli)
}
