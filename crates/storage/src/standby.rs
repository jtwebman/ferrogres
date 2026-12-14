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
//! Recovery targets (point-in-time recovery): `recovery_target*` stop
//! replay before or after a record ([`Targets`]); WAL comes from the
//! timelines in the target timeline's history (`expectedTLEs`), picked
//! at startup (`recovery_target_timeline`).
//!
//! With `recovery_target_timeline = 'latest'`, a newer timeline found
//! when the stream ends its own (`rescanLatestTimeLine`) becomes the
//! target.
//!
//! Replay conflicts: a cleanup record's snapshot horizon
//! ([`Hooks::conflict`]) and a relation's AccessExclusiveLock
//! (`XLOG_STANDBY_LOCK`, held per replayed xid until its commit or abort:
//! [`Hooks::lock_conflict`]) wait for the standby's sessions up to
//! `max_standby_*_delay`, then cancel them; a dropped database's sessions
//! end at once ([`Hooks::database_conflict`]).
//!
//! ponytail: restartpoints at every replayed checkpoint, in the replay
//! thread, and they keep old WAL segments; no buffer pin or tablespace
//! conflicts; before the first `XLOG_RUNNING_XACTS` after starting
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
const XLOG_RESTORE_POINT: u8 = 0x70;
/// `XLOG_STANDBY_LOCK`.
const XLOG_STANDBY_LOCK: u8 = 0x00;

/// The signal files (xlogrecovery.c `STANDBY_SIGNAL_FILE`, `RECOVERY_SIGNAL_FILE`).
pub const STANDBY_SIGNAL: &str = "standby.signal";
pub const RECOVERY_SIGNAL: &str = "recovery.signal";
/// pg_ctl promote's trigger file (`PROMOTE_SIGNAL_FILE`).
pub const PROMOTE_SIGNAL: &str = "promote";

/// `RecoveryConflictReason`: a session's pending conflicts are a bit
/// mask of these (`PGPROC.pendingRecoveryConflicts`).
pub const CONFLICT_DATABASE: u32 = 0;
pub const CONFLICT_TABLESPACE: u32 = 1;
pub const CONFLICT_LOCK: u32 = 2;
pub const CONFLICT_SNAPSHOT: u32 = 3;
pub const CONFLICT_LOGICALSLOT: u32 = 4;
pub const CONFLICT_BUFFERPIN: u32 = 5;
pub const CONFLICT_STARTUP_DEADLOCK: u32 = 6;
pub const CONFLICT_BUFFERPIN_DEADLOCK: u32 = 7;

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
    /// Where the last record replayed starts (`lastReplayedReadRecPtr`).
    pub replay_read: AtomicU64,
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
    /// The startup thread's pid (its injection point waits show there).
    pub startup_pid: std::sync::atomic::AtomicI32,
    wake: Mutex<bool>,
    cv: Condvar,
    /// WAIT FOR LSN sleeps here (`xlogwait.c`): replay, the walreceiver's
    /// write/flush positions and the end of recovery signal it.
    progress: Mutex<()>,
    progress_cv: Condvar,
    /// The waiters' registry (`waitLSNState->waitersHeap`): `(pid, mode, target)`.
    waiters: Mutex<Vec<(i32, &'static str, Lsn)>>,
    /// The walreceiver, while one runs.
    pub walrcv: Mutex<Option<WalRcvStatus>>,
    /// The last checkpoint replayed and not yet a restartpoint:
    /// `(record start, CheckPoint)`.
    restart: Mutex<Option<(Lsn, Vec<u8>)>>,
    /// The WAL settings as last reloaded while WAL isn't open
    /// ([`crate::Cluster::reload_wal_settings`]): restartpoints use them.
    pub(crate) reloaded: Mutex<Option<xlog::WalSettings>>,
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

    /// `addLSNWaiter`: register `pid` for `target` in `mode` unless it is.
    pub fn add_waiter(&self, pid: i32, mode: &'static str, target: Lsn) {
        let mut w = self.waiters.lock().unwrap_or_else(|e| e.into_inner());
        if !w.contains(&(pid, mode, target)) {
            w.push((pid, mode, target));
        }
    }

    /// `deleteLSNWaiter`.
    pub fn remove_waiter(&self, pid: i32) {
        (self.waiters.lock().unwrap_or_else(|e| e.into_inner())).retain(|w| w.0 != pid);
    }

    pub fn waiter_registered(&self, pid: i32, mode: &'static str, target: Lsn) -> bool {
        (self.waiters.lock().unwrap_or_else(|e| e.into_inner())).contains(&(pid, mode, target))
    }

    /// `WaitLSNWakeup`: drop the waiters of `mode` with a target up to
    /// `upto` from the registry and wake them.
    pub fn wakeup_waiters(&self, mode: &str, upto: Lsn) {
        (self.waiters.lock().unwrap_or_else(|e| e.into_inner()))
            .retain(|w| !(w.1 == mode && w.2 <= upto));
        self.notify_progress();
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

/// `recoveryTarget` and its value (xlogrecovery.c).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Target {
    #[default]
    Unset,
    Immediate,
    Xid(u32),
    /// µs since 2000-01-01.
    Time(i64),
    Name(String),
    Lsn(Lsn),
}

/// `recovery_target_action`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    Pause,
    Promote,
    Shutdown,
}

/// `recovery_target_timeline`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimelineGoal {
    /// `current`: pg_control's.
    Current,
    #[default]
    Latest,
    Numeric(u32),
}

/// The recovery target settings, checked (`validateRecoveryParameters`:
/// `pause` without hot standby is already `shutdown`).
#[derive(Clone, Debug, Default)]
pub struct Targets {
    pub target: Target,
    pub inclusive: bool,
    pub action: Action,
    pub timeline: TimelineGoal,
}

/// Where replay stopped (`recoveryStopAfter`, `recoveryStopXid`, ...).
struct Stop {
    after: bool,
    xid: u32,
    time: i64,
    lsn: Lsn,
    name: String,
}

/// What the startup thread does for replay.
pub trait Hooks {
    /// No valid record at `pos`: fetch or wait for more WAL
    /// (`WaitForWALToBecomeAvailable`) from the segment of one of the
    /// timelines `tlis` (newest first).
    fn need_wal(&mut self, pos: Lsn, tlis: &[u32]) -> NeedWal;
    /// Is `<tli>.history` in `pg_wal` (restored from the archive first)?
    /// (timeline.c `existsTimeLineHistory` + `restoreTimeLineHistoryFiles`)
    fn history(&mut self, tli: u32) -> bool;
    /// `recoveryApplyDelay` for a commit at `xtime`: wait until
    /// `recovery_min_apply_delay` after it (or promotion); true if it waited.
    fn apply_delay(&mut self, xtime: i64) -> bool;
    /// `timestamptz_to_str`.
    fn time_str(&self, t: i64) -> String;
    /// Records were replayed up to `end`; `catalog`: one committed
    /// catalog changes (relcache invalidation).
    fn replayed(&mut self, end: Lsn, catalog: bool);
    /// Replay reached a consistent state at `lsn`.
    fn consistent(&mut self, lsn: Lsn);
    /// A cleanup record is about to remove rows the snapshots of the
    /// backends `pids` may still see (`ResolveRecoveryConflictWithSnapshot`;
    /// `reason` [`CONFLICT_SNAPSHOT`]), or a tablespace with their
    /// temporary files goes (horizon and `db` 0, [`CONFLICT_TABLESPACE`]):
    /// wait for them up to `max_standby_*_delay`, then cancel them.
    /// [`Cluster::snapshot_conflicts`] tells who still conflicts.
    fn conflict(&mut self, horizon: u32, db: crate::Oid, reason: u32);
    /// Redo waits, since `since`, for a cleanup lock on block `blk` of
    /// `rel`'s `fork` (`LockBufferForCleanup`,
    /// `ResolveRecoveryConflictWithBufferPin`): past `deadlock_timeout`
    /// the sessions holding a pin on it while they wait for a lock are
    /// cancelled, past `max_standby_*_delay` all of them. Called every
    /// 10 ms while it waits; false: no session holds it.
    fn pin_conflict(
        &mut self,
        rel: crate::RelFileLocator,
        fork: crate::Fork,
        blk: u32,
        since: std::time::Instant,
    ) -> bool;
    /// A wait for a conflict `reason` that began at `since` is over
    /// (`LogRecoveryConflict`'s "finished waiting").
    fn conflict_resolved(&mut self, _reason: u32, _since: std::time::Instant) {}
    /// Replay waits, since `since`, for a relation lock the backends `pids`
    /// hold (`ResolveRecoveryConflictWithLock`): once `max_standby_*_delay`
    /// passed, cancel them. Called every 10 ms while it waits; false: stop
    /// waiting.
    fn lock_conflict(&mut self, pids: &[i32], since: std::time::Instant) -> bool;
    /// Database `db` is about to be dropped: end its sessions first
    /// (`ResolveRecoveryConflictWithDatabase`).
    fn database_conflict(&mut self, db: crate::Oid);
    /// A restartpoint was made (`archive_cleanup_command`).
    fn restartpoint_done(&mut self) {}
    /// `allow_in_place_tablespaces`.
    fn in_place_tablespaces(&self) -> bool {
        false
    }
    /// Archive recovery ends (`CleanupAfterArchiveRecovery`'s
    /// `recovery_end_command`); Err: FATAL.
    fn recovery_end(&mut self) -> Result<()> {
        Ok(())
    }
}

/// What [`Hooks::need_wal`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum NeedWal {
    /// Read again: there may be more WAL.
    Retry,
    /// Recovery ends here (promotion, the end of archive recovery,
    /// shutdown).
    End,
    /// The stream ended its timeline: look for a newer one
    /// (`rescanLatestTimeLine`), then read again.
    Rescan,
}

/// How replay ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Promoted to the new timeline.
    Promoted(u32),
    /// Shutdown stopped it.
    Stopped,
    /// The recovery target was reached with `recovery_target_action =
    /// shutdown`: the server shuts down (startup's exit code 3).
    Shutdown,
}

impl Cluster {
    /// `RecoveryInProgress()`.
    pub fn in_recovery(&self) -> bool {
        self.buffers.recovery.load(Ordering::SeqCst)
    }

    /// `XLogStandbyInfoActive()` on a primary: `wal_level` replica or
    /// logical.
    pub(crate) fn standby_info_active(&self) -> Result<bool> {
        Ok(!self.in_recovery()
            && self.buffers.wal_open()
            && self.buffers.with_wal(false, |w, _| Ok(w.wal_level()))? >= 1)
    }

    /// walsender.c `GetStandbyFlushRecPtr`: how far a cascading walsender
    /// may send, and the replay timeline. What was replayed is valid; so is
    /// what the walreceiver flushed on that same timeline.
    pub fn standby_flush(&self) -> (Lsn, u32) {
        let r = &self.recovery;
        let (replay, tli) = (
            r.replay_end.load(Ordering::SeqCst),
            r.replay_tli.load(Ordering::SeqCst),
        );
        let received = r.received.load(Ordering::SeqCst);
        if r.received_tli.load(Ordering::SeqCst) == tli && received > replay {
            return (received, tli);
        }
        (replay, tli)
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
        let mr = &self.buffers.min_recovery;
        let control_lock = mr.lock.lock().unwrap_or_else(|e| e.into_inner());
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
        drop(control_lock);
        // the segments before its redo point go (KeepLogSeg)
        let redo = u64_at(&w.control, xlog::CONTROL_CHECKPOINT_COPY);
        w.settings = (self.recovery.reloaded.lock().unwrap()).unwrap_or(self.buffers.wal_settings);
        // XLogArchiveCheckDone in archive recovery: only archive_mode=always
        // archives here
        if w.settings.archive_mode != crate::xlogarchive::ARCHIVE_MODE_ALWAYS {
            w.settings.archive_mode = crate::xlogarchive::ARCHIVE_MODE_OFF;
        }
        // KeepLogSeg + InvalidateObsoleteReplicationSlots (CreateRestartPoint)
        if !shutdown {
            let (oldest, idle) = w.slot_limits(redo, end, self.slots.min_restart_lsn());
            (self.slots).invalidate_obsolete(&self.smgr, oldest, idle, true);
        }
        w.slot_min_lsn = self.slots.checkpoint(&self.smgr)?;
        self.origins.checkpoint(&self.smgr)?;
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

/// The block of `r` whose redo takes a cleanup lock
/// (`XLogReadBufferForRedoExtended`'s `get_cleanup_lock`): a heap prune
/// with `XLHP_CLEANUP_LOCK`, btree VACUUM.
// ponytail: hash's cleanup-locked records left out (our hash scans pin
// through BlockPin, which sessions don't track).
fn cleanup_blocks(r: &Rec) -> Option<&crate::xlogreader::Block> {
    match (r.rmid, r.op()) {
        (xlog::RM_HEAP2_ID, 0x10..=0x30) if r.main.len() >= 2 => {
            (u16::from_le_bytes([r.main[0], r.main[1]]) & (1 << 2) != 0).then_some(())?
        }
        (xlog::RM_BTREE_ID, 0xC0) => {}
        _ => return None,
    }
    r.block(0)
}

impl Cluster {
    /// `GetConflictingVirtualXIDs`: the backends (pids) of database `db`
    /// whose snapshot xmin is at most `horizon`; horizon 0: all of them,
    /// db 0: in any database.
    pub fn snapshot_conflicts(&self, horizon: u32, db: crate::Oid) -> Vec<i32> {
        let st = self.transam.lock();
        (st.xmins.iter())
            .filter(|e| db == 0 || e.3 == db || e.3 == 0)
            .filter(|e| horizon == 0 || !crate::xact::xid_precedes(horizon, e.1))
            .map(|e| self.locks.pid_of(e.0))
            .filter(|&p| p != 0)
            .collect()
    }
}

/// `xl_standby_locks` (`LogAccessExclusiveLocks`): `(xid, database,
/// relation)` each; `xid` goes in the header (0: none).
pub(crate) fn lock_record(locks: &[(u32, crate::Oid, crate::Oid)], xid: u32) -> xlog::Record {
    let mut r = xlog::Record::new(xlog::RM_STANDBY_ID, XLOG_STANDBY_LOCK, xid);
    r.main
        .extend_from_slice(&(locks.len() as u32).to_le_bytes());
    for &(x, db, rel) in locks {
        for v in [x, db, rel] {
            r.main.extend_from_slice(&v.to_le_bytes());
        }
    }
    r
}

/// The startup thread's AccessExclusiveLocks for replayed transactions
/// (standby.c `RecoveryLockXidHash`): per xid, a lock owner and its
/// relations. Whatever is left goes when replay ends
/// (`StandbyReleaseAllLocks`).
struct RecoveryLocks<'a> {
    c: &'a Cluster,
    xids: std::collections::HashMap<u32, (u64, Vec<crate::lmgr::RelTag>)>,
}

impl RecoveryLocks<'_> {
    /// `StandbyAcquireAccessExclusiveLock`: wait for the standby's
    /// sessions to let go of the relation (`hooks` resolves the conflict).
    fn acquire(&mut self, hooks: &mut dyn Hooks, xid: u32, db: crate::Oid, rel: crate::Oid) {
        use crate::clog::XidStatus::{Aborted, Committed};
        let c = self.c;
        // already processed?
        if xid == 0 || matches!(c.clog.status(&c.smgr, xid), Ok(Committed | Aborted)) {
            return;
        }
        let mut own: Vec<u64> = self.xids.values().map(|v| v.0).collect();
        let e = (self.xids.entry(xid)).or_insert_with(|| (c.locks.new_owner(), Vec::new()));
        let tag = (db, rel, 0, 0);
        if e.1.contains(&tag) {
            return;
        }
        e.1.push(tag);
        own.push(e.0);
        let since = std::time::Instant::now();
        let stop = &c.recovery.stop;
        (c.locks).acquire_for_recovery(e.0, &own, tag, &mut |pids| {
            !stop.load(Ordering::SeqCst) && hooks.lock_conflict(pids, since)
        });
        hooks.conflict_resolved(CONFLICT_LOCK, since);
    }

    /// `StandbyReleaseLockTree`: the transaction ended.
    fn release(&mut self, xids: &[u32]) {
        for x in xids {
            if let Some((owner, _)) = self.xids.remove(x) {
                self.c.locks.release_all(owner);
            }
        }
    }

    /// `StandbyReleaseOldLocks`: the transactions before `oldest` that
    /// aren't prepared ended without a record (a crash).
    fn release_old(&mut self, oldest: u32, prepared: impl Fn(u32) -> bool) {
        let old: Vec<u32> = (self.xids.keys())
            .filter(|&&x| crate::xact::xid_precedes(x, oldest) && !prepared(x))
            .copied()
            .collect();
        self.release(&old);
    }
}

impl Drop for RecoveryLocks<'_> {
    fn drop(&mut self) {
        for (owner, _) in self.xids.values() {
            self.c.locks.release_all(*owner);
        }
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
pub fn run(
    c: &Cluster,
    hooks: &mut dyn Hooks,
    targets: &Targets,
    log: &mut dyn FnMut(PgError),
) -> Result<Outcome> {
    let smgr = &c.smgr;
    let mut control = ControlFile::read(smgr)?;
    let rec = &c.recovery;
    // validateRecoveryParameters: the target timeline
    let mut target_tli = match targets.timeline {
        TimelineGoal::Current => control.timeline,
        TimelineGoal::Numeric(t) => {
            if t != 1 && !hooks.history(t) {
                return Err(report!(
                    Fatal,
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "recovery target timeline %u does not exist",
                    t
                ));
            }
            t
        }
        // findNewestTimeLine
        TimelineGoal::Latest => {
            let mut t = control.timeline;
            while hooks.history(t + 1) {
                t += 1;
            }
            t
        }
    };
    // restoreTimeLineHistoryFiles
    for t in control.timeline.max(2)..target_tli {
        hooks.history(t);
    }
    let tles = expected_tles(smgr, target_tli);
    start_message(rec, targets, hooks, log);
    let mut reader = Reader::new(smgr, &control);
    reader.set_timelines(tles.clone());
    let latest = targets.timeline == TimelineGoal::Latest;
    let mut tl = (latest, &mut target_tli);
    // the redo point's WAL first (fetching_ckpt: a walreceiver then
    // streams from its segment on)
    if control.redo < control.checkpoint
        && read_rec(c, &mut reader, hooks, log, control.redo, None, &mut tl)?.is_none()
    {
        return Ok(Outcome::Stopped);
    }
    // ReadCheckpointRecord
    let ckpt: Rec = match read_rec(
        c,
        &mut reader,
        hooks,
        log,
        control.checkpoint,
        None,
        &mut tl,
    )? {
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
    // StartupLogicalDecodingStatus(checkPoint.logicalDecodingEnabled)
    c.slots
        .startup_logical_status(ckpt.main.get(24).is_some_and(|&b| b != 0));
    // a backup_label's checkpoint that wasn't in pg_wal before: pg_control
    // gets its copy now
    let cp = xlog::CONTROL_CHECKPOINT_COPY;
    if ckpt.main.len() >= 96 && control.raw[cp..cp + 96] != ckpt.main[..96] {
        let mut w = xlog::Wal::new(smgr, &control.raw)?;
        w.control[cp..cp + 96].copy_from_slice(&ckpt.main[..96]);
        w.set_state(smgr, DB_IN_ARCHIVE_RECOVERY)?;
        control = ControlFile::read(smgr)?;
    }
    // the checkpoint must be in the requested timeline's history
    let ckpt_tli = u32_at(&ckpt.main, 8);
    let point = tli_of_point(&tles, ckpt.lsn);
    if point.map(|p| p.0) != Some(ckpt_tli) {
        let switch = (tles.iter().position(|t| t.0 == ckpt_tli))
            .and_then(|i| i.checked_sub(1))
            .map_or(0, |i| tles[i].1);
        // (the label went into pg_control: a backup still to finish)
        let label = crate::backup::BackupEnd::from_control(&control.raw).pending();
        let file = if label { "backup_label" } else { "pg_control" };
        return Err(report!(
            Fatal,
            sqlstate::INTERNAL_ERROR,
            "requested timeline %u is not a child of this server's history",
            *tl.1
        )
        .detail(
            "Latest checkpoint in file \"%s\" is at %X/%08X on timeline %u, but in the history of the requested timeline, the server forked off from that timeline at %X/%08X.",
            errors::args![file, hi(ckpt.lsn), lo(ckpt.lsn), ckpt_tli, hi(switch), lo(switch)],
        ));
    }
    // InitWalRecovery: minRecoveryPoint at least the redo point; from
    // here on no page is written past it (UpdateMinRecoveryPoint)
    let mr = &c.buffers.min_recovery;
    {
        let _g = mr.lock.lock().unwrap_or_else(|e| e.into_inner());
        control = ControlFile::read(smgr)?;
        let at = xlog::CONTROL_MIN_RECOVERY;
        if u64_at(&control.raw, at) < control.redo {
            let mut raw = control.raw.clone();
            raw[at..at + 8].copy_from_slice(&control.redo.to_le_bytes());
            raw[at + 8..at + 12].copy_from_slice(&control.timeline.to_le_bytes());
            xlog::write_control(smgr, &mut raw, DB_IN_ARCHIVE_RECOVERY)?;
            control = ControlFile::read(smgr)?;
        }
        mr.replaying
            .store(control.redo.max(ckpt.end), Ordering::SeqCst);
        mr.replaying_tli.store(ckpt_tli, Ordering::SeqCst);
        mr.active.store(true, Ordering::SeqCst);
    }
    let pool = c.buffers.redo_pool();
    let mut redo = Redo::new(smgr, &control, pool, (&c.clog, &c.commit_ts, &c.multixact));
    redo.origins = Some(&c.origins);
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
    // StandbyRecoverPreparedTransactions: the prepared transactions run
    // for hot standby snapshots until their COMMIT/ROLLBACK PREPARED (else
    // a reader takes their rows for aborted and hints them so)
    for (_, state, _) in &redo.twophase {
        if let Some(s) = crate::twophase::State::parse(state) {
            for x in std::iter::once(s.xid).chain(s.subxids) {
                let mut l = x.wrapping_sub(1);
                c.known_assigned_add(&mut l, x);
            }
        }
    }
    // lock_twophase_standby_recover: their AccessExclusiveLocks too
    let mut rlocks = RecoveryLocks {
        c,
        xids: Default::default(),
    };
    for (_, state, _) in &redo.twophase {
        if let Some(s) = crate::twophase::State::parse(state) {
            for (t, mode) in s.locks {
                if mode == crate::lmgr::ACCESS_EXCLUSIVE && t.2 == 0 && t.3 == 0 {
                    rlocks.acquire(hooks, s.xid, t.0, t.1);
                }
            }
        }
    }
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
    redo.consistent = consistent;
    redo.in_place_tablespaces = hooks.in_place_tablespaces();
    let mut ids = (redo.next_xid, redo.next_oid);
    let started = std::time::Instant::now();
    // lastReplayedTLI; where the last record read starts (ReadRecPtr);
    // where replay stopped for the target
    let mut tli = ckpt_tli;
    let mut read_at = ckpt.lsn;
    let mut stopped = None;
    let promoted = loop {
        if rec.stop.load(Ordering::SeqCst) {
            break false;
        }
        if rec.pause.load(Ordering::SeqCst) != NOT_PAUSED {
            // promotion ends a pause (the trigger is checked for WAL next)
            if pause_here(c, log, false)
                && !rec.stop.load(Ordering::SeqCst)
                && hooks.need_wal(pos, &reader.candidates(pos)) == NeedWal::End
            {
                break !rec.stop.load(Ordering::SeqCst);
            }
            continue;
        }
        let Some(r) = read_rec(c, &mut reader, hooks, log, pos, prev, &mut tl)? else {
            break !rec.stop.load(Ordering::SeqCst);
        };
        read_at = r.lsn;
        if let Some(s) = stops_before(targets, &r, consistent, &*hooks, log) {
            stopped = Some(s);
            break true;
        }
        // recoveryApplyDelay: commits wait for recovery_min_apply_delay
        if consistent
            && let Some(e) = crate::xlogrecovery::xact_end(&r)
            && e.commit
            && hooks.apply_delay(e.ts)
            && rec.pause.load(Ordering::SeqCst) != NOT_PAUSED
        {
            pause_here(c, log, false);
        }
        if r.xid != 0 {
            c.known_assigned_add(&mut latest, r.xid);
        }
        if let Some((horizon, db)) = conflict_horizon(&r)
            && !c.snapshot_conflicts(horizon, db).is_empty()
        {
            hooks.conflict(horizon, db, CONFLICT_SNAPSHOT);
        }
        // LockBufferForCleanup: wait for the sessions' pins to go
        if let Some(b) = cleanup_blocks(&r) {
            let since = std::time::Instant::now();
            let stop = || rec.stop.load(Ordering::SeqCst);
            while !stop()
                && c.buffers.pinned(b.rel, b.fork, b.blk)
                && hooks.pin_conflict(b.rel, b.fork, b.blk, since)
            {
                let until = std::time::Instant::now() + std::time::Duration::from_millis(10);
                c.buffers.wait_unpinned(b.rel, b.fork, b.blk, until);
            }
            hooks.conflict_resolved(CONFLICT_BUFFERPIN, since);
        }
        // tblspc_redo's XLOG_TBLSPC_DROP: a standby session's temporary
        // files would keep it (ResolveRecoveryConflictWithTablespace)
        if r.rmid == xlog::RM_TBLSPC_ID
            && r.op() == crate::xlogrecovery::XLOG_TBLSPC_DROP
            && r.main.len() >= 4
            && smgr.tablespace_has_files(u32_at(&r.main, 0))
        {
            hooks.conflict(0, 0, CONFLICT_TABLESPACE);
        }
        // standby_redo's XLOG_STANDBY_LOCK
        if r.rmid == xlog::RM_STANDBY_ID && r.op() == XLOG_STANDBY_LOCK && r.main.len() >= 4 {
            for i in 0..u32_at(&r.main, 0) as usize {
                if let Some(l) = r.main.get(4 + 12 * i..16 + 12 * i) {
                    rlocks.acquire(hooks, u32_at(l, 0), u32_at(l, 4), u32_at(l, 8));
                }
            }
        }
        // dbase_redo's XLOG_DBASE_DROP
        if r.rmid == xlog::RM_DBASE_ID && r.op() == 0x20 && r.main.len() >= 4 {
            hooks.database_conflict(u32_at(&r.main, 0));
        }
        mr.replaying.store(r.end, Ordering::SeqCst);
        redo.apply(&r)?;
        redo.warnings.drain(..).for_each(&mut *log);
        if r.rmid == RM_XLOG_ID && r.op() == xlog::XLOG_LOGICAL_DECODING_STATUS_CHANGE {
            let on = r.main.first().is_some_and(|&b| b != 0);
            c.replay_logical_status(on, r.end)?;
        }
        // dbase_redo's ReplicationSlotsDropDBSlots: a dropped database's
        // logical slots go with it
        if r.rmid == xlog::RM_DBASE_ID && r.op() == 0x20 && r.main.len() >= 4 {
            let db = u32_at(&r.main, 0);
            for s in c.slots.list().iter().filter(|s| s.database() == db) {
                let _ = c.slots.drop_slot(&c.smgr, &s.name(), 0);
            }
        }
        // a timeline switch (ApplyWalRecord's checkTimeLineSwitch)
        if r.rmid == RM_XLOG_ID
            && matches!(
                r.op(),
                xlog::XLOG_CHECKPOINT_SHUTDOWN | XLOG_END_OF_RECOVERY
            )
            && u32_at(&r.main, 8) != tli
        {
            tli = u32_at(&r.main, 8);
            rec.replay_tli.store(tli, Ordering::SeqCst);
            mr.replaying_tli.store(tli, Ordering::SeqCst);
        }
        // xlog.c CheckRequiredParameterValues after an
        // XLOG_PARAMETER_CHANGE: not through WAL of wal_level minimal
        if r.rmid == RM_XLOG_ID && r.op() == 0x60 && u32_at(&r.main, 20) == 0 {
            return Err(report!(
                Fatal,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "WAL was generated with \"wal_level=minimal\", cannot continue recovering"
            )
            .detail(
                "This happens if you temporarily set \"wal_level=minimal\" on the server.",
                vec![],
            )
            .hint(
                "Use a backup taken after setting \"wal_level\" to higher than \"minimal\".",
                vec![],
            ));
        }
        // EndRecPtr: an XLOG_SWITCH "extends to the end of the segment"
        let end = if r.rmid == RM_XLOG_ID && r.op() == XLOG_SWITCH {
            r.end.next_multiple_of(reader.seg_size())
        } else {
            r.end
        };
        if backup.replayed(&r, end, log) {
            c.reached_end_of_backup(end, tli)?;
        }
        let mut catalog = false;
        if let Some((xids, ts, commit)) = redo.ended.take() {
            // xact_redo_commit / _abort's StandbyReleaseLockTree (also
            // without XACT_XINFO_HAS_AE_LOCKS: nothing to release then)
            rlocks.release(&xids);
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
            let tp = &redo.twophase;
            rlocks.release_old(oldest, |x| tp.iter().any(|e| e.0 as u32 == x));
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
        (prev, last, pos) = (Some(r.lsn), r.lsn, end);
        rec.replay_read.store(r.lsn, Ordering::SeqCst);
        rec.replay_end.store(pos, Ordering::SeqCst);
        rec.notify_progress();
        // cascading walsenders send what was replayed (the walreceiver
        // wakes them for what it flushes)
        if pos > rec.received.load(Ordering::SeqCst) {
            c.wal_wakeup().wake();
        }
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
            hooks.restartpoint_done();
        }
        check_consistent(end, &mut consistent, &backup, hooks);
        redo.consistent = consistent;
        redo.in_place_tablespaces = hooks.in_place_tablespaces();
        hooks.replayed(r.end, catalog);
        if let Some(s) = stops_after(targets, &r, consistent, &*hooks, log) {
            stopped = Some(s);
            break true;
        }
    };
    // ShutdownRecoveryTransactionEnvironment's StandbyReleaseAllLocks
    drop(rlocks);
    if !promoted {
        return Ok(Outcome::Stopped);
    }
    if stopped.is_some() {
        if !consistent {
            return Err(report!(
                Fatal,
                sqlstate::INTERNAL_ERROR,
                "requested recovery stop point is before consistent recovery point"
            ));
        }
        match targets.action {
            Action::Shutdown => return Ok(Outcome::Shutdown),
            Action::Pause => {
                // SetRecoveryPause(true); then promote
                rec.pause.store(PAUSE_REQUESTED, Ordering::SeqCst);
                pause_here(c, log, true);
                if rec.stop.load(Ordering::SeqCst) {
                    return Ok(Outcome::Stopped);
                }
            }
            Action::Promote => {}
        }
    }
    backup.check_end()?;
    log(report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "redo done at %X/%08X system usage: %s",
        hi(read_at),
        lo(read_at),
        format!("elapsed: {:.2} s", started.elapsed().as_secs_f64())
    ));
    let xtime = rec.last_xact_time.load(Ordering::SeqCst);
    if xtime != 0 {
        log(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "last completed transaction was at log time %s",
            hooks.time_str(xtime)
        ));
    }
    if targets.target != Target::Unset && stopped.is_none() {
        return Err(report!(
            Fatal,
            sqlstate::CONFIG_FILE_ERROR,
            "recovery ended before configured recovery target was reached"
        ));
    }
    // the end of the last record replayed (past an XLOG_SWITCH's padding)
    let end = match stopped {
        Some(_) => rec.replay_end.load(Ordering::SeqCst),
        None => rec.replay_end.load(Ordering::SeqCst).max(pos),
    };
    let reason = stop_reason(targets, stopped.as_ref(), &*hooks);
    let tlis = Tlis {
        target: *tl.1,
        last: tli,
        file: reader.seg_tli(end),
    };
    end_of_recovery(c, redo, end, last, tlis, &reason, hooks, log).map(Outcome::Promoted)
}

/// The timelines at the end of recovery: `recoveryTargetTLI`,
/// `lastRecTLI` (of the last record replayed) and `EndOfLogTLI` (of the
/// segment it is in).
struct Tlis {
    target: u32,
    last: u32,
    file: u32,
}

/// `readTimeLineHistory(tli)`: `(timeline, where it begins)`, newest first.
pub fn expected_tles(smgr: &Smgr, tli: u32) -> Vec<(u32, Lsn)> {
    let h = read_history(smgr, tli);
    let mut v = vec![(tli, h.last().map_or(0, |e| e.1))];
    for i in (0..h.len()).rev() {
        v.push((h[i].0, if i == 0 { 0 } else { h[i - 1].1 }));
    }
    v
}

/// `tliOfPointInHistory`: the timeline `lsn` is on, and where it ends
/// (`Lsn::MAX`: the newest).
fn tli_of_point(tles: &[(u32, Lsn)], lsn: Lsn) -> Option<(u32, Lsn)> {
    (0..tles.len()).find_map(|i| {
        let end = if i == 0 { Lsn::MAX } else { tles[i - 1].1 };
        (tles[i].1 <= lsn && lsn < end).then_some((tles[i].0, end))
    })
}

/// `InitWalRecovery`'s LOG on what recovery is for.
fn start_message(rec: &Recovery, t: &Targets, hooks: &dyn Hooks, log: &mut dyn FnMut(PgError)) {
    let s = sqlstate::SUCCESSFUL_COMPLETION;
    log(if rec.standby.load(Ordering::SeqCst) {
        report!(Log, s, "entering standby mode")
    } else {
        match &t.target {
            Target::Xid(x) => report!(Log, s, "starting point-in-time recovery to XID %u", *x),
            Target::Time(ts) => report!(
                Log,
                s,
                "starting point-in-time recovery to %s",
                hooks.time_str(*ts)
            ),
            Target::Name(n) => report!(
                Log,
                s,
                "starting point-in-time recovery to \"%s\"",
                n.as_str()
            ),
            Target::Lsn(l) => report!(
                Log,
                s,
                "starting point-in-time recovery to WAL location (LSN) \"%X/%08X\"",
                hi(*l),
                lo(*l)
            ),
            Target::Immediate => report!(
                Log,
                s,
                "starting point-in-time recovery to earliest consistent point"
            ),
            Target::Unset => report!(Log, s, "starting archive recovery"),
        }
    });
}

fn stop_at(after: bool, xid: u32, time: i64, lsn: Lsn, name: &str) -> Stop {
    Stop {
        after,
        xid,
        time,
        lsn,
        name: name.to_string(),
    }
}

/// `recoveryStopsBefore`: is the target reached before `r` is replayed?
fn stops_before(
    t: &Targets,
    r: &Rec,
    consistent: bool,
    hooks: &dyn Hooks,
    log: &mut dyn FnMut(PgError),
) -> Option<Stop> {
    let s = sqlstate::SUCCESSFUL_COMPLETION;
    if t.target == Target::Immediate && consistent {
        log(report!(
            Log,
            s,
            "recovery stopping after reaching consistency"
        ));
        return Some(stop_at(false, 0, 0, 0, ""));
    }
    if let Target::Lsn(l) = t.target
        && !t.inclusive
        && r.lsn >= l
    {
        log(report!(
            Log,
            s,
            "recovery stopping before WAL location (LSN) \"%X/%08X\"",
            hi(r.lsn),
            lo(r.lsn)
        ));
        return Some(stop_at(false, 0, 0, r.lsn, ""));
    }
    let e = crate::xlogrecovery::xact_end(r)?;
    let xid = e.xids[0];
    let here = match t.target {
        Target::Xid(x) => !t.inclusive && xid == x,
        Target::Time(tt) if t.inclusive => e.ts > tt,
        Target::Time(tt) => e.ts >= tt,
        _ => false,
    };
    if !here {
        return None;
    }
    let ts = hooks.time_str(e.ts);
    log(if e.commit {
        report!(
            Log,
            s,
            "recovery stopping before commit of transaction %u, time %s",
            xid,
            ts
        )
    } else {
        report!(
            Log,
            s,
            "recovery stopping before abort of transaction %u, time %s",
            xid,
            ts
        )
    });
    Some(stop_at(false, xid, e.ts, 0, ""))
}

/// `recoveryStopsAfter`: is the target reached with `r`, just replayed?
fn stops_after(
    t: &Targets,
    r: &Rec,
    consistent: bool,
    hooks: &dyn Hooks,
    log: &mut dyn FnMut(PgError),
) -> Option<Stop> {
    let s = sqlstate::SUCCESSFUL_COMPLETION;
    // the first restore point of that name
    if let Target::Name(name) = &t.target
        && r.rmid == RM_XLOG_ID
        && r.op() == XLOG_RESTORE_POINT
        && r.main.len() >= 8
    {
        let rp = &r.main[8..];
        let rp = &rp[..rp.iter().position(|&b| b == 0).unwrap_or(rp.len())];
        if rp == name.as_bytes() {
            let time = i64::from_le_bytes(r.main[..8].try_into().unwrap());
            log(report!(
                Log,
                s,
                "recovery stopping at restore point \"%s\", time %s",
                name.as_str(),
                hooks.time_str(time)
            ));
            return Some(stop_at(true, 0, time, 0, name));
        }
    }
    if let Target::Lsn(l) = t.target
        && t.inclusive
        && r.lsn >= l
    {
        log(report!(
            Log,
            s,
            "recovery stopping after WAL location (LSN) \"%X/%08X\"",
            hi(r.lsn),
            lo(r.lsn)
        ));
        return Some(stop_at(true, 0, 0, r.lsn, ""));
    }
    if let Target::Xid(x) = t.target
        && t.inclusive
        && let Some(e) = crate::xlogrecovery::xact_end(r)
        && e.xids[0] == x
    {
        let ts = hooks.time_str(e.ts);
        log(if e.commit {
            report!(
                Log,
                s,
                "recovery stopping after commit of transaction %u, time %s",
                x,
                ts
            )
        } else {
            report!(
                Log,
                s,
                "recovery stopping after abort of transaction %u, time %s",
                x,
                ts
            )
        });
        return Some(stop_at(true, x, e.ts, 0, ""));
    }
    if t.target == Target::Immediate && consistent {
        log(report!(
            Log,
            s,
            "recovery stopping after reaching consistency"
        ));
        return Some(stop_at(true, 0, 0, 0, ""));
    }
    None
}

/// `getRecoveryStopReason`: the history file's comment on the switch.
fn stop_reason(t: &Targets, stop: Option<&Stop>, hooks: &dyn Hooks) -> String {
    let Some(s) = stop else {
        return "no recovery target specified".into();
    };
    let when = if s.after { "after" } else { "before" };
    match t.target {
        Target::Xid(_) => format!("{when} transaction {}", s.xid),
        Target::Time(_) => format!("{when} {}\n", hooks.time_str(s.time)),
        Target::Lsn(_) => format!("{when} LSN {:X}/{:08X}\n", hi(s.lsn), lo(s.lsn)),
        Target::Name(_) => format!("at restore point \"{}\"", s.name),
        Target::Immediate => "reached consistency".into(),
        Target::Unset => "no recovery target specified".into(),
    }
}

/// `recoveryPausesHere`: wait while replay is paused. True if promotion
/// or shutdown ended the pause.
fn pause_here(c: &Cluster, log: &mut dyn FnMut(PgError), end: bool) -> bool {
    let rec = &c.recovery;
    let triggered = || rec.promote.load(Ordering::SeqCst) || c.smgr.file_exists(PROMOTE_SIGNAL);
    let ended = || {
        rec.pause.store(NOT_PAUSED, Ordering::SeqCst);
        true
    };
    // not once promotion was asked for
    if triggered() {
        return ended();
    }
    log(if end {
        report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "pausing at the end of recovery"
        )
        .hint("Execute pg_wal_replay_resume() to promote.", vec![])
    } else {
        report!(Log, sqlstate::SUCCESSFUL_COMPLETION, "recovery has paused")
            .hint("Execute pg_wal_replay_resume() to continue.", vec![])
    });
    while rec.pause.load(Ordering::SeqCst) != NOT_PAUSED {
        if rec.stop.load(Ordering::SeqCst) || triggered() {
            return ended();
        }
        // ConfirmRecoveryPaused
        let _ = (rec.pause).compare_exchange(
            PAUSE_REQUESTED,
            PAUSED,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
        rec.wait(Duration::from_millis(100));
    }
    false
}

/// The record at `pos` (`prev`: the one before), waiting for WAL through
/// `hooks`; `None` if recovery ends first. Why WAL ended is logged once
/// (xlogrecovery.c `emode_for_corrupt_record`). `tl`: whether the target
/// timeline is `latest`, and the target timeline, which a rescan moves.
fn read_rec(
    c: &Cluster,
    reader: &mut Reader,
    hooks: &mut dyn Hooks,
    log: &mut dyn FnMut(PgError),
    pos: Lsn,
    prev: Option<Lsn>,
    tl: &mut (bool, &mut u32),
) -> Result<Option<Rec>> {
    let rec = &c.recovery;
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
                match hooks.need_wal(pos, &reader.candidates(pos)) {
                    NeedWal::End => return Ok(None),
                    // xlogrecovery.c WaitForWALToBecomeAvailable: confirm a
                    // requested pause while waiting for WAL
                    NeedWal::Retry if rec.pause.load(Ordering::SeqCst) != NOT_PAUSED => {
                        pause_here(c, log, false);
                    }
                    NeedWal::Rescan if tl.0 => {
                        if let Some(tles) = rescan(c, hooks, *tl.1, log) {
                            *tl.1 = tles[0].0;
                            reader.set_timelines(tles);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// `rescanLatestTimeLine`: a timeline newer than `target` (history files
/// in `pg_wal` or the archive) that forked off it after what was
/// replayed; its history (`expectedTLEs`) if so.
fn rescan(
    c: &Cluster,
    hooks: &mut dyn Hooks,
    target: u32,
    log: &mut dyn FnMut(PgError),
) -> Option<Vec<(u32, Lsn)>> {
    // findNewestTimeLine
    let mut newest = target;
    while hooks.history(newest + 1) {
        newest += 1;
    }
    if newest == target {
        return None;
    }
    let rec = &c.recovery;
    let replay_tli = rec.replay_tli.load(Ordering::SeqCst);
    let replay = rec.replay_end.load(Ordering::SeqCst);
    let s = sqlstate::SUCCESSFUL_COMPLETION;
    let Some(&(_, end)) = read_history(&c.smgr, newest).iter().find(|e| e.0 == target) else {
        log(report!(
            Log,
            s,
            "new timeline %u is not a child of database system timeline %u",
            newest,
            replay_tli
        ));
        return None;
    };
    if end < replay {
        log(report!(
            Log,
            s,
            "new timeline %u forked off current database system timeline %u before current recovery point %X/%08X",
            newest,
            replay_tli,
            hi(replay),
            lo(replay)
        ));
        return None;
    }
    log(report!(Log, s, "new target timeline is %u", newest));
    Some(expected_tles(&c.smgr, newest))
}

/// `StartupXLOG` after redo: a new timeline from `end` (the end of the
/// last record, which started at `last`), its history file (`reason`: why
/// it branched off), and the WAL opens.
#[allow(clippy::too_many_arguments)]
fn end_of_recovery(
    c: &Cluster,
    redo: Redo,
    end: Lsn,
    last: Lsn,
    tlis: Tlis,
    reason: &str,
    hooks: &mut dyn Hooks,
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
    // findNewestTimeLine(recoveryTargetTLI) + 1
    let mut tli = tlis.target + 1;
    while hooks.history(tli) {
        tli += 1;
    }
    log(report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "selected new timeline ID: %u",
        tli
    ));
    // writeTimeLineHistory: the parent's (the target timeline's) file,
    // then a line on the switch
    let parent = format!("pg_wal/{:08X}.history", tlis.target);
    // (from the archive first)
    if tlis.target > 1 {
        hooks.history(tlis.target);
    }
    let mut hist = Vec::new();
    if smgr.file_exists(&parent) {
        let mut buf = vec![0u8; 1 << 16];
        let n = smgr.read_at(&parent, 0, &mut buf).unwrap_or(0);
        hist.extend_from_slice(&buf[..n]);
        hist.push(b'\n');
    }
    hist.extend(format!("{}\t{:X}/{:08X}\t{reason}\n", tlis.target, hi(end), lo(end)).bytes());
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
    let from = format!("pg_wal/{}", xlog::seg_file_name(tlis.file, segno, seg));
    let to = format!("pg_wal/{}", xlog::seg_file_name(tli, segno, seg));
    let upto = (end % seg) as usize;
    let mut data = vec![0u8; seg as usize];
    let got = smgr.read_at(&from, 0, &mut data[..upto]).unwrap_or(0);
    if got < upto {
        data[got..upto].fill(0);
    }
    smgr.write_at(&to, 0, &data)?;
    smgr.sync(&to)?;
    hooks.recovery_end()?;
    // CleanupAfterArchiveRecovery: with archiving on, the old timeline's
    // last segment, cut short by the switch, is renamed `.partial` and
    // archived so; unless already known complete (`.ready`/`.done`)
    let orig = xlog::seg_file_name(tlis.file, segno, seg);
    let status = |s: &str| smgr.file_exists(&format!("pg_wal/archive_status/{orig}{s}"));
    if !end.is_multiple_of(seg)
        && c.buffers.wal_settings.archive_mode != crate::xlogarchive::ARCHIVE_MODE_OFF
        && smgr.file_exists(&from)
        && !status(".ready")
        && !status(".done")
    {
        let partial = format!("{orig}.partial");
        crate::xlogarchive::cleanup(smgr, &partial);
        smgr.rename_file(&from, &format!("pg_wal/{partial}"))
            .map_err(|e| {
                let (code, m) = crate::smgr::file_error(&e);
                errors::error!(
                    code,
                    "could not rename file \"%s\" to \"%s\": %m",
                    from.clone(),
                    format!("pg_wal/{partial}"),
                    m
                )
            })?;
        smgr.sync_dir("pg_wal")?;
        crate::xlogarchive::notify(smgr, &partial);
    }
    // Everything replayed reaches the disk before the new timeline's
    // checkpoint (the end-of-recovery checkpoint's CheckPointGuts).
    *c.recovery.restart.lock().unwrap() = None;
    c.buffers.flush(smgr, c.checksums())?;
    c.clog.flush(smgr)?;
    c.commit_ts.flush(smgr)?;
    c.subtrans.flush(smgr)?;
    c.multixact.flush(smgr)?;
    // the end-of-recovery checkpoint resets minRecoveryPoint: no page
    // write moves it from here on
    let mr = &c.buffers.min_recovery;
    mr.active.store(false, Ordering::SeqCst);
    drop(mr.lock.lock().unwrap_or_else(|e| e.into_inner()));
    let mut wal = xlog::Wal::new(smgr, &control.raw)?;
    wal.set_timeline(tli, tlis.last);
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
        .u32(tlis.last)
        .u32(u32_at(&wal.control, 180));
    wal.insert_simple(smgr, &r)?;
    c.end_of_recovery_logical_status(&mut wal, log)?;
    #[cfg(feature = "injection-points")]
    c.injection_run_as(
        "startup-logical-decoding-status-change-end-of-recovery",
        c.recovery.startup_pid.load(Ordering::SeqCst),
    )?;
    wal.set_multi(c.multixact.counters());
    wal.set_oldest_xid(oldest.0, oldest.1);
    wal.set_commit_ts(c.commit_ts.limits());
    wal.slot_min_lsn = c.slots.checkpoint(smgr)?;
    c.origins.checkpoint(smgr)?;
    wal.checkpoint(smgr, true, next_xid, next_oid, 0)?;
    c.set_next_ids(next_xid, next_oid);
    c.known_assigned_expire(None);
    c.buffers.install_wal(wal);
    c.recovery.replay_tli.store(tli, Ordering::SeqCst);
    c.buffers.recovery.store(false, Ordering::SeqCst);
    c.recovery.notify_progress();
    // cascading walsenders end the old timeline
    c.wal_wakeup().wake();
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
