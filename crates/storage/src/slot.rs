//! Replication slots (replication/slot.c) and what the walsenders share
//! (walsender.c's `WalSndCtl`): each sender's positions for
//! `pg_stat_replication`, and the wakeups the WAL sends after a flush.
//!
//! A slot is kept as its on-disk `ReplicationSlotPersistentData` bytes
//! (slot.h; 64-bit layout), so slots stock wrote (logical ones too) are
//! written back unchanged. Persistent slots live in
//! `pg_replslot/<name>/state` (`ReplicationSlotOnDisk`, SLOT_VERSION 5),
//! written crash-safely like `SaveSlotToPath`: `state.tmp`, fsync, rename.

use crate::xlog::Lsn;
use crate::{Smgr, crc32c, u32_at, u64_at};
use errors::{PgError, Result, error, sqlstate};
use std::collections::HashMap;
use std::sync::Mutex;

const DIR: &str = "pg_replslot";
const SLOT_MAGIC: u32 = 0x1051CA1;
const SLOT_VERSION: u32 = 5;
/// `sizeof(ReplicationSlotPersistentData)`.
const DATA_SIZE: usize = 184;
/// `ReplicationSlotOnDiskConstantSize` (magic, checksum, version, length).
const HEADER: usize = 16;
/// `RS_PERSISTENT`; `RS_TEMPORARY` is 2.
const RS_PERSISTENT: u32 = 0;
const RS_TEMPORARY: u32 = 2;

fn lk<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The walsenders' latches: set after each WAL flush
/// (`WalSndWakeupProcessRequests`) and at shutdown.
#[derive(Default)]
pub struct WalSndWakeup {
    wakers: Mutex<HashMap<i32, Box<dyn Fn() + Send + Sync>>>,
    /// `LogwrtResult.Flush` as of the last flush, read without the WAL
    /// lock (`XLogNeedsFlush` for hint bits). May lag, never leads.
    pub(crate) flushed: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for WalSndWakeup {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("WalSndWakeup")
    }
}

impl WalSndWakeup {
    pub fn register(&self, pid: i32, f: Box<dyn Fn() + Send + Sync>) {
        lk(&self.wakers).insert(pid, f);
    }
    pub fn unregister(&self, pid: i32) {
        lk(&self.wakers).remove(&pid);
    }
    /// `WalSndWakeup`: every walsender's latch.
    pub fn wake(&self) {
        for f in lk(&self.wakers).values() {
            f();
        }
    }
}

/// One walsender (`WalSnd`), as `pg_stat_get_wal_senders` shows it.
#[derive(Clone, Debug, Default)]
pub struct WalSnd {
    pub pid: i32,
    /// `WalSndGetStateString`: "startup", "catchup", "streaming", ...
    pub state: &'static str,
    pub sent: Lsn,
    pub write: Lsn,
    pub flush: Lsn,
    pub apply: Lsn,
    /// Microseconds; -1: not known.
    pub write_lag: i64,
    pub flush_lag: i64,
    pub apply_lag: i64,
    /// The standby's clock at its last reply (0: none yet).
    pub reply_time: i64,
    /// Hot standby feedback's xmin without a slot (`MyProc->xmin`).
    pub xmin: u32,
    /// The standby's `application_name`, and whether we are a standby
    /// ourselves (`am_cascading_walsender`: never synchronous).
    pub application_name: String,
    pub cascading: bool,
    /// SIGTERM for a walsender that isn't a session (physical
    /// replication): asked to end, e.g. to release a slot being invalidated.
    pub terminate: bool,
}

/// The walsenders (`WalSndCtl->walsnds`), and the shutdown's requests to
/// them: 1 once the shutdown checkpoint is next (`WalSndInitStopping`),
/// 2 once it is written (SIGUSR2: send the rest and exit).
#[derive(Debug, Default)]
pub struct WalSnds {
    table: Mutex<Vec<WalSnd>>,
    pub stop: std::sync::atomic::AtomicU8,
    /// WAL pages walsenders read (`pg_stat_io` walsender/wal/normal reads).
    pub wal_reads: std::sync::atomic::AtomicU64,
    /// WAL writes by the walreceiver (`pg_stat_io` walreceiver/wal writes).
    pub wal_rcv_writes: std::sync::atomic::AtomicU64,
}

impl WalSnds {
    /// `InitWalSenderSlot`; false when `max` are running.
    pub fn add(&self, pid: i32, max: usize) -> bool {
        let mut t = lk(&self.table);
        if t.len() >= max {
            return false;
        }
        t.push(WalSnd {
            pid,
            state: "startup",
            write_lag: -1,
            flush_lag: -1,
            apply_lag: -1,
            ..Default::default()
        });
        true
    }
    pub fn remove(&self, pid: i32) {
        lk(&self.table).retain(|w| w.pid != pid);
    }
    pub fn update(&self, pid: i32, f: impl FnOnce(&mut WalSnd)) {
        if let Some(w) = lk(&self.table).iter_mut().find(|w| w.pid == pid) {
            f(w);
        }
    }
    pub fn list(&self) -> Vec<WalSnd> {
        lk(&self.table).clone()
    }
    /// Walsender `pid` was asked to end ([`WalSnd::terminate`]).
    pub fn terminate_requested(&self, pid: i32) -> bool {
        lk(&self.table).iter().any(|w| w.pid == pid && w.terminate)
    }
    pub fn is_empty(&self) -> bool {
        lk(&self.table).is_empty()
    }
    /// Hot standby feedback xmins of senders without a slot.
    pub(crate) fn xmins(&self) -> Vec<u32> {
        (lk(&self.table).iter())
            .filter(|w| w.xmin != 0)
            .map(|w| w.xmin)
            .collect()
    }
}

/// One slot: its `ReplicationSlotPersistentData` and the in-memory rest.
#[derive(Clone, Debug)]
pub struct Slot {
    data: Vec<u8>,
    /// `active_proc`'s pid.
    pub active_pid: Option<i32>,
    /// When it was last released (or loaded); 0: never.
    pub inactive_since: i64,
    dirty: bool,
    /// A logical slot's snapshot builder state at `restart_lsn`
    /// ([`crate::snapbuild`]), kept beside `state` in [`SNAPBUILD_FILE`]
    /// (stock ignores the file; without it stock builds its snapshot again).
    pub snapbuild: std::sync::Arc<Vec<u8>>,
    /// Why the last synchronization from the primary skipped it
    /// (`SlotSyncSkipReason`: [`SS_SKIP_NONE`] ...).
    pub slotsync_skip_reason: u8,
}

/// `SlotSyncSkipReason` (slot.h).
pub const SS_SKIP_NONE: u8 = 0;
pub const SS_SKIP_WAL_NOT_FLUSHED: u8 = 1;
pub const SS_SKIP_WAL_OR_ROWS_REMOVED: u8 = 2;
pub const SS_SKIP_NO_CONSISTENT_SNAPSHOT: u8 = 3;
pub const SS_SKIP_INVALID: u8 = 4;

/// slot.c `GetSlotSyncSkipReasonName` (`SlotSyncSkipReasonNames`).
pub fn slotsync_skip_reason_name(r: u8) -> Option<&'static str> {
    Some(match r {
        SS_SKIP_WAL_NOT_FLUSHED => "wal_not_flushed",
        SS_SKIP_WAL_OR_ROWS_REMOVED => "wal_or_rows_removed",
        SS_SKIP_NO_CONSISTENT_SNAPSHOT => "no_consistent_snapshot",
        SS_SKIP_INVALID => "slot_invalidated",
        _ => return None,
    })
}

/// slotsync.c `SlotSyncCtxStruct`: who synchronizes slots from the
/// primary (the slotsync worker or a `pg_sync_replication_slots()` call).
#[derive(Debug, Default)]
pub struct SlotSyncCtx {
    /// The syncing process (0: none).
    pub pid: i32,
    pub syncing: bool,
    /// Promotion asked slot synchronization to stop (`ShutDownSlotSync`).
    pub stop_signaled: bool,
    /// When the worker last started (`SlotSyncWorkerCanRestart`).
    pub last_start: Option<std::time::Instant>,
}

/// Where a logical slot's [`Slot::snapbuild`] is kept in its directory.
const SNAPBUILD_FILE: &str = "ferrogres.snapbuild";

impl Slot {
    pub fn name(&self) -> String {
        let n = &self.data[..64];
        let end = n.iter().position(|&b| b == 0).unwrap_or(64);
        String::from_utf8_lossy(&n[..end]).into_owned()
    }
    pub fn database(&self) -> u32 {
        u32_at(&self.data, 64)
    }
    pub fn temporary(&self) -> bool {
        u32_at(&self.data, 68) == RS_TEMPORARY
    }
    pub fn xmin(&self) -> u32 {
        u32_at(&self.data, 72)
    }
    pub fn catalog_xmin(&self) -> u32 {
        u32_at(&self.data, 76)
    }
    pub fn restart_lsn(&self) -> Lsn {
        u64_at(&self.data, 80)
    }
    /// `ReplicationSlotInvalidationCause` (0: none).
    pub fn invalidated(&self) -> u32 {
        u32_at(&self.data, 88)
    }
    pub fn confirmed_flush(&self) -> Lsn {
        u64_at(&self.data, 96)
    }
    pub fn two_phase_at(&self) -> Lsn {
        u64_at(&self.data, 104)
    }
    pub fn two_phase(&self) -> bool {
        self.data[112] != 0
    }
    pub fn plugin(&self) -> String {
        let n = &self.data[113..177];
        let end = n.iter().position(|&b| b == 0).unwrap_or(64);
        String::from_utf8_lossy(&n[..end]).into_owned()
    }
    pub fn synced(&self) -> bool {
        self.data[177] != 0
    }
    pub fn failover(&self) -> bool {
        self.data[178] != 0
    }
    pub fn set_catalog_xmin(&mut self, x: u32) {
        self.set_u32(76, x);
    }
    pub fn set_invalidated(&mut self, cause: u32) {
        self.set_u32(88, cause);
    }
    pub fn set_confirmed_flush(&mut self, lsn: Lsn) {
        if self.confirmed_flush() != lsn {
            self.data[96..104].copy_from_slice(&lsn.to_le_bytes());
            self.dirty = true;
        }
    }
    /// slotsync.c's copy of a remote slot's definition: database, plugin,
    /// two_phase (with two_phase_at) and failover.
    pub fn set_config(&mut self, db: u32, plugin: &str, two_phase: (bool, Lsn), failover: bool) {
        let mut d = self.data.clone();
        d[64..68].copy_from_slice(&db.to_le_bytes());
        d[113..177].fill(0);
        let p = &plugin.as_bytes()[..plugin.len().min(63)];
        d[113..113 + p.len()].copy_from_slice(p);
        d[112] = two_phase.0 as u8;
        d[104..112].copy_from_slice(&two_phase.1.to_le_bytes());
        d[178] = failover as u8;
        if d != self.data {
            self.data = d;
            self.dirty = true;
        }
    }
    /// `ReplicationSlotPersist`: a temporary slot becomes persistent.
    pub fn persist(&mut self) {
        self.set_u32(68, RS_PERSISTENT);
    }
    fn set_u32(&mut self, off: usize, v: u32) {
        if u32_at(&self.data, off) != v {
            self.data[off..off + 4].copy_from_slice(&v.to_le_bytes());
            self.dirty = true;
        }
    }
    pub fn set_restart_lsn(&mut self, lsn: Lsn) {
        if self.restart_lsn() != lsn {
            self.data[80..88].copy_from_slice(&lsn.to_le_bytes());
            self.dirty = true;
        }
    }

    /// `ReplicationSlotOnDisk`.
    fn on_disk(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(HEADER + DATA_SIZE);
        b.extend_from_slice(&SLOT_MAGIC.to_le_bytes());
        b.extend_from_slice(&[0; 4]);
        b.extend_from_slice(&SLOT_VERSION.to_le_bytes());
        b.extend_from_slice(&(DATA_SIZE as u32).to_le_bytes());
        b.extend_from_slice(&self.data);
        let crc = crc32c(&b[8..]);
        b[4..8].copy_from_slice(&crc.to_le_bytes());
        b
    }
}

/// `ReplicationSlotValidateName`.
pub fn validate_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(error!(
            sqlstate::INVALID_NAME,
            "replication slot name \"%s\" is too short", name
        ));
    }
    if name.len() >= 64 {
        return Err(error!(
            sqlstate::NAME_TOO_LONG,
            "replication slot name \"%s\" is too long", name
        ));
    }
    if !name
        .bytes()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    {
        return Err(error!(
            sqlstate::INVALID_NAME,
            "replication slot name \"%s\" contains invalid character", name
        )
        .hint(
            "Replication slot names may only contain lower case letters, numbers, and the underscore character.",
            vec![],
        ));
    }
    if name == CONFLICT_DETECTION_SLOT {
        return Err(error!(
            sqlstate::RESERVED_NAME,
            "replication slot name \"%s\" is reserved", name
        )
        .hint(
            "The name \"%s\" is reserved for the conflict detection slot.",
            errors::args!["pg_conflict_detection"],
        ));
    }
    Ok(())
}

/// `CONFLICT_DETECTION_SLOT`: the physical slot whose xmin keeps what
/// subscriptions with `retain_dead_tuples` need to detect conflicts
/// (launcher.c).
pub const CONFLICT_DETECTION_SLOT: &str = "pg_conflict_detection";

/// `ReplicationSlotInvalidationCause` values (bit flags in slot.h).
pub const RS_INVAL_WAL_REMOVED: u32 = 1;
pub const RS_INVAL_HORIZON: u32 = 2;
pub const RS_INVAL_WAL_LEVEL: u32 = 4;
pub const RS_INVAL_IDLE_TIMEOUT: u32 = 8;

/// slot.c `GetSlotInvalidationCauseName` (`SlotInvalidationCauses`).
pub fn invalidation_cause_name(cause: u32) -> &'static str {
    match cause {
        RS_INVAL_WAL_REMOVED => "wal_removed",
        RS_INVAL_HORIZON => "rows_removed",
        RS_INVAL_WAL_LEVEL => "wal_level_insufficient",
        RS_INVAL_IDLE_TIMEOUT => "idle_timeout",
        _ => "none",
    }
}

/// What the server lends the slots for invalidation: LOG a message, and
/// end a process holding a slot (slot.c's `kill(active_pid, SIGTERM)`).
pub struct SlotHooks {
    pub log: Box<dyn Fn(PgError) + Send + Sync>,
    pub terminate: Box<dyn Fn(i32) + Send + Sync>,
    /// `IsBinaryUpgrade`: logical slots are never invalidated.
    pub binary_upgrade: bool,
}

impl std::fmt::Debug for SlotHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("SlotHooks")
    }
}

/// The slots (`ReplicationSlotCtl`).
#[derive(Debug, Default)]
pub struct Slots {
    slots: Mutex<Vec<Slot>>,
    /// Notified when a slot is released or dropped (`active_cv`).
    released: std::sync::Condvar,
    /// Set by the server once ([`Slots::set_hooks`]).
    hooks: std::sync::OnceLock<SlotHooks>,
    /// `wal_level` is `logical` / `minimal` ([`Slots::set_wal_level`]);
    /// neither: `replica`.
    wal_logical: std::sync::atomic::AtomicBool,
    wal_minimal: std::sync::atomic::AtomicBool,
    /// logicalctl.c `LogicalDecodingCtl` (under its lock).
    pub(crate) ctl: Mutex<DecodingCtl>,
    /// `ctl.xlog_logical_info`, read without the lock. Every backend reads
    /// it here (no per-process `XLogLogicalInfo` cache, so no barrier).
    xlog_info: std::sync::atomic::AtomicBool,
    /// Slot synchronization from the primary (slotsync.c `SlotSyncCtx`).
    pub sync: Mutex<SlotSyncCtx>,
    /// `synchronized_standby_slots` as last (re)loaded by the server, for
    /// sessions waiting in the middle of a statement.
    pub standby_slots: Mutex<String>,
}

/// logicalctl.c `LogicalDecodingCtlData`: whether WAL carries what
/// logical decoding needs, whether decoding may run, a pending request to
/// turn both off (the checkpointer acts on it), and the end of the last
/// enabling status change replayed (0: none since start).
#[derive(Debug, Default)]
pub(crate) struct DecodingCtl {
    pub(crate) xlog_logical_info: bool,
    pub(crate) enabled: bool,
    pub(crate) pending_disable: bool,
    pub(crate) last_replayed_enable_lsn: Lsn,
}

/// The output plugin of REPACK (CONCURRENTLY)'s slots.
pub const REPACK_PLUGIN: &str = "pgrepack";

/// `ReplicationSlotDropPtr`'s removal of the slot's folder: rename it
/// away, then remove it.
fn remove_dir(smgr: &Smgr, name: &str) -> Result<()> {
    let (dir, tmp) = (format!("{DIR}/{name}"), format!("{DIR}/{name}.tmp"));
    if smgr.rename_file(&dir, &tmp).is_ok() {
        smgr.sync(DIR)?;
        let _ = smgr.remove_dir(&tmp);
    } else {
        let _ = smgr.remove_dir(&dir);
    }
    Ok(())
}

fn not_found(name: &str) -> PgError {
    error!(
        sqlstate::UNDEFINED_OBJECT,
        "replication slot \"%s\" does not exist", name
    )
}

fn active(name: &str, pid: i32) -> PgError {
    error!(
        sqlstate::OBJECT_IN_USE,
        "replication slot \"%s\" is active for PID %d", name, pid
    )
}

impl Slots {
    /// `StartupReplicationSlots`: load `pg_replslot`, dropping leftover
    /// `.tmp` directories and slots that weren't persistent.
    // ponytail: no "too many replication slots active before shutdown"
    // check against max_replication_slots (storage doesn't see GUCs).
    pub fn load(smgr: &Smgr) -> Result<Slots> {
        let mut out = Vec::new();
        let names = smgr.list_dir(DIR).unwrap_or_default();
        let now = crate::xlog::timestamp_now();
        for (name, regular) in names {
            if regular || name == "." || name == ".." {
                continue;
            }
            let dir = format!("{DIR}/{name}");
            if name.ends_with(".tmp") {
                let _ = smgr.remove_dir(&dir);
                let _ = smgr.sync(DIR);
                continue;
            }
            let path = format!("{dir}/state");
            let b = smgr.read_file(&path, HEADER + DATA_SIZE)?;
            let magic = u32_at(&b, 0);
            if magic != SLOT_MAGIC {
                return Err(error!(
                    sqlstate::DATA_CORRUPTED,
                    "replication slot file \"%s\" has wrong magic number: %u instead of %u",
                    path.as_str(),
                    magic,
                    SLOT_MAGIC
                ));
            }
            let version = u32_at(&b, 8);
            if version != SLOT_VERSION {
                return Err(error!(
                    sqlstate::DATA_CORRUPTED,
                    "replication slot file \"%s\" has unsupported version %u",
                    path.as_str(),
                    version
                ));
            }
            let len = u32_at(&b, 12);
            if len as usize != DATA_SIZE {
                return Err(error!(
                    sqlstate::DATA_CORRUPTED,
                    "replication slot file \"%s\" has corrupted length %u",
                    path.as_str(),
                    len
                ));
            }
            let (want, got) = (u32_at(&b, 4), crc32c(&b[8..]));
            if want != got {
                return Err(error!(
                    sqlstate::DATA_CORRUPTED,
                    "checksum mismatch for replication slot file \"%s\": is %u, should be %u",
                    path.as_str(),
                    got,
                    want
                ));
            }
            let slot = Slot {
                data: b[HEADER..].to_vec(),
                active_pid: None,
                inactive_since: now,
                dirty: false,
                snapbuild: Default::default(),
                slotsync_skip_reason: SS_SKIP_NONE,
            };
            if u32_at(&slot.data, 68) != RS_PERSISTENT {
                let _ = smgr.remove_dir(&dir);
                let _ = smgr.sync(DIR);
                continue;
            }
            let mut slot = slot;
            // StartupReorderBuffer
            crate::logical::remove_spill_files(smgr, &name);
            if let Ok(b) = smgr.read_file_all(&format!("{dir}/{SNAPBUILD_FILE}")) {
                slot.snapbuild = std::sync::Arc::new(b);
            }
            out.push(slot);
        }
        Ok(Slots {
            slots: Mutex::new(out),
            ..Default::default()
        })
    }

    /// The server's `wal_level` (0 minimal, 1 replica, 2 logical).
    pub fn set_wal_level(&self, level: u32) {
        use std::sync::atomic::Ordering::Relaxed;
        self.wal_logical.store(level >= 2, Relaxed);
        self.wal_minimal.store(level == 0, Relaxed);
    }

    /// `wal_level` is `logical`.
    pub fn wal_level_logical(&self) -> bool {
        self.wal_logical.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// `wal_level` is `replica`: the only level where logical decoding
    /// goes on and off with logical slots.
    pub(crate) fn wal_level_replica(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        !self.wal_logical.load(Relaxed) && !self.wal_minimal.load(Relaxed)
    }

    // matches src/backend/replication/logical/logicalctl.c StartupLogicalDecodingStatus
    /// The status the last checkpoint recorded, at startup.
    pub fn startup_logical_status(&self, last: bool) {
        if self.wal_minimal.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mut ctl = lk(&self.ctl);
        ctl.xlog_logical_info = last;
        ctl.enabled = last;
        self.set_xlog_info(&ctl);
    }

    pub(crate) fn set_xlog_info(&self, ctl: &DecodingCtl) {
        (self.xlog_info).store(ctl.xlog_logical_info, std::sync::atomic::Ordering::SeqCst);
    }

    /// `XLogLogicalInfoActive`: `wal_level` logical, or logical decoding
    /// was turned on (`effective_wal_level` logical).
    pub fn logical_info_active(&self) -> bool {
        self.wal_level_logical() || self.xlog_logical_info()
    }

    /// `IsXLogLogicalInfoEnabled`: the shared status (during recovery, the
    /// primary's).
    pub fn xlog_logical_info(&self) -> bool {
        self.xlog_info.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// `show_effective_wal_level`'s choice between logical and replica.
    pub fn effective_logical(&self, in_recovery: bool) -> bool {
        if in_recovery {
            self.xlog_logical_info()
        } else {
            self.logical_info_active()
        }
    }

    /// `IsLogicalDecodingEnabled`.
    pub fn decoding_enabled(&self) -> bool {
        lk(&self.ctl).enabled
    }

    /// `StandbyLogicalDecodingEnabledSince`: decoding was on from `lsn`
    /// (replayed already) up to the replay position.
    pub fn decoding_enabled_since(&self, lsn: Lsn) -> bool {
        let ctl = lk(&self.ctl);
        ctl.enabled && lsn >= ctl.last_replayed_enable_lsn
    }

    /// slot.c `CheckLogicalSlotExists`: a valid logical slot exists.
    pub fn logical_slot_exists(&self) -> bool {
        (lk(&self.slots).iter()).any(|s| s.database() != 0 && s.invalidated() == 0)
    }

    /// The server's log (DEBUG and LOG messages of the slots' own).
    pub(crate) fn log(&self, e: PgError) {
        if let Some(h) = self.hooks.get() {
            (h.log)(e)
        }
    }

    // matches src/backend/replication/logical/logicalctl.c RequestDisableLogicalDecoding
    /// Ask the checkpointer to turn logical decoding off if no valid
    /// logical slot is left by then.
    pub fn request_disable(&self) {
        if !self.wal_level_replica() {
            return;
        }
        lk(&self.ctl).pending_disable = true;
        self.log(errors::report!(
            Debug1,
            sqlstate::SUCCESSFUL_COMPLETION,
            "requested disabling logical decoding"
        ));
    }

    /// Every slot.
    pub fn list(&self) -> Vec<Slot> {
        lk(&self.slots).clone()
    }

    /// The slots' xmins and catalog_xmins that hold back VACUUM
    /// (`ReplicationSlotsComputeRequiredXmin`).
    pub(crate) fn xmins(&self) -> Vec<u32> {
        (lk(&self.slots).iter())
            .flat_map(|s| [s.xmin(), s.catalog_xmin()])
            .filter(|&x| x != 0)
            .collect()
    }

    /// `ReplicationSlotCreate` for a physical slot, then (`reserve`)
    /// `ReplicationSlotReserveWal` from `redo` (the redo pointer), saved to
    /// disk unless temporary (`CreateSlotOnDisk`). Owned by `pid` while
    /// it runs (and for good if temporary): see [`Slots::release`].
    pub fn create(
        &self,
        smgr: &Smgr,
        (name, temporary): (&str, bool),
        max: usize,
        reserve: Option<Lsn>,
        pid: i32,
    ) -> Result<()> {
        self.create_with(smgr, (name, temporary), max, reserve, pid, None)
    }

    /// [`Slots::create`] for a logical slot of `logical` (database, then
    /// `ReplicationSlotCreate`'s plugin, two_phase and failover), or a
    /// physical one (`None`).
    pub fn create_with(
        &self,
        smgr: &Smgr,
        (name, temporary): (&str, bool),
        max: usize,
        reserve: Option<Lsn>,
        pid: i32,
        logical: Option<(u32, &str, bool, bool)>,
    ) -> Result<()> {
        validate_name(name)?;
        self.create_unchecked(smgr, (name, temporary), max, reserve, pid, logical)
    }

    /// [`Slots::create_with`] without the name check (the conflict
    /// detection slot's name is reserved).
    pub(crate) fn create_unchecked(
        &self,
        smgr: &Smgr,
        (name, temporary): (&str, bool),
        max: usize,
        reserve: Option<Lsn>,
        pid: i32,
        logical: Option<(u32, &str, bool, bool)>,
    ) -> Result<()> {
        let mut slots = lk(&self.slots);
        if slots.iter().any(|s| s.name() == name) {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "replication slot \"%s\" already exists", name
            ));
        }
        // REPACK's slots (plugin pgrepack) have their own share,
        // max_repack_replication_slots
        let repack = logical.is_some_and(|l| l.1 == REPACK_PLUGIN);
        let kind = |s: &&Slot| (s.plugin() == REPACK_PLUGIN) == repack;
        if slots.iter().filter(kind).count() >= max {
            return Err(error!(
                sqlstate::CONFIGURATION_LIMIT_EXCEEDED,
                "all replication slots are in use"
            )
            .hint(
                "Free one or increase \"%s\".",
                errors::args![if repack {
                    "max_repack_replication_slots"
                } else {
                    "max_replication_slots"
                }],
            ));
        }
        let mut data = vec![0u8; DATA_SIZE];
        data[..name.len()].copy_from_slice(name.as_bytes());
        let persistency = if temporary {
            RS_TEMPORARY
        } else {
            RS_PERSISTENT
        };
        data[68..72].copy_from_slice(&persistency.to_le_bytes());
        data[80..88].copy_from_slice(&reserve.unwrap_or(0).to_le_bytes());
        if let Some((db, plugin, two_phase, failover)) = logical {
            data[64..68].copy_from_slice(&db.to_le_bytes());
            let p = &plugin.as_bytes()[..plugin.len().min(63)];
            data[113..113 + p.len()].copy_from_slice(p);
            data[112] = two_phase as u8;
            data[178] = failover as u8;
        }
        let slot = Slot {
            data,
            active_pid: Some(pid),
            inactive_since: 0,
            dirty: false,
            snapbuild: Default::default(),
            slotsync_skip_reason: SS_SKIP_NONE,
        };
        // CreateSlotOnDisk: temporary slots too (their spill files go
        // there; a restart removes them)
        {
            let (dir, tmp) = (format!("{DIR}/{name}"), format!("{DIR}/{name}.tmp"));
            let _ = smgr.remove_dir(&tmp);
            smgr.create_dir(&tmp)?;
            smgr.replace_file(
                &format!("{tmp}/state.tmp"),
                &format!("{tmp}/state"),
                &slot.on_disk(),
            )?;
            smgr.rename_file(&tmp, &dir).map_err(|e| {
                let (code, m) = crate::smgr::file_error(&e);
                error!(
                    code,
                    "could not rename file \"%s\" to \"%s\": %m",
                    tmp.as_str(),
                    dir.as_str(),
                    m
                )
            })?;
            smgr.sync(&dir)?;
            smgr.sync(DIR)?;
        }
        slots.push(slot);
        Ok(())
    }

    /// `ReplicationSlotAcquire` (nowait): `pid` owns slot `name` until
    /// [`Slots::release`]. `physical`: refuse a logical slot.
    pub fn acquire(&self, name: &str, pid: i32) -> Result<Slot> {
        let mut slots = lk(&self.slots);
        let s = (slots.iter_mut().find(|s| s.name() == name)).ok_or_else(|| not_found(name))?;
        match s.active_pid {
            Some(p) if p != pid => return Err(active(name, p)),
            _ => {}
        }
        s.active_pid = Some(pid);
        s.inactive_since = 0;
        Ok(s.clone())
    }

    /// [`Slots::acquire`] with `error_if_invalid`: an invalidated slot is
    /// refused.
    pub fn acquire_valid(&self, name: &str, pid: i32) -> Result<Slot> {
        let s = self.acquire(name, pid)?;
        if s.invalidated() != 0 {
            self.release(name, pid);
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "can no longer access replication slot \"%s\"", name
            )
            .detail(
                "This replication slot has been invalidated due to \"%s\".",
                errors::args![invalidation_cause_name(s.invalidated())],
            ));
        }
        Ok(s)
    }

    /// The server's logging and process ending, and `-b`
    /// ([`Slots::invalidate_obsolete`]). Set once.
    pub fn set_hooks(&self, hooks: SlotHooks) {
        let _ = self.hooks.set(hooks);
    }

    /// `XLogGetReplicationSlotMinimumLSN`: the valid slots' oldest
    /// `restart_lsn` (0: none).
    pub fn min_restart_lsn(&self) -> Lsn {
        (lk(&self.slots).iter())
            .filter(|s| s.invalidated() == 0 && s.restart_lsn() != 0)
            .map(|s| s.restart_lsn())
            .min()
            .unwrap_or(0)
    }

    /// slot.c `InvalidateObsoleteReplicationSlots` for `wal_removed`
    /// (slots needing WAL before `oldest_lsn`, 0: no check) and
    /// `idle_timeout` (`idle_secs`, 0: off): an inactive slot is marked
    /// invalidated and saved; the process holding one is told to end
    /// (LOGged once) and waited for. `in_recovery`: synced slots don't
    /// time out. True if any slot was invalidated.
    pub fn invalidate_obsolete(
        &self,
        smgr: &Smgr,
        oldest_lsn: Lsn,
        idle_secs: u32,
        in_recovery: bool,
    ) -> bool {
        self.invalidate(smgr, (oldest_lsn, idle_secs, false), in_recovery)
    }

    /// `InvalidateObsoleteReplicationSlots(RS_INVAL_WAL_LEVEL)`: replay
    /// turned logical decoding off, so every logical slot goes invalid.
    pub fn invalidate_wal_level(&self, smgr: &Smgr) -> bool {
        self.invalidate(smgr, (0, 0, true), true)
    }

    fn invalidate(
        &self,
        smgr: &Smgr,
        (oldest_lsn, idle_secs, wal_level): (Lsn, u32, bool),
        in_recovery: bool,
    ) -> bool {
        let hooks = self.hooks.get();
        let log = |e: PgError| {
            if let Some(h) = hooks {
                (h.log)(e)
            }
        };
        let binary_upgrade = hooks.is_some_and(|h| h.binary_upgrade);
        let names: Vec<String> = lk(&self.slots).iter().map(|s| s.name()).collect();
        let mut invalidated = false;
        let mut invalidated_logical = false;
        for name in names {
            let mut last_signaled = 0;
            let mut slots = lk(&self.slots);
            while let Some(s) = slots.iter_mut().find(|s| s.name() == name) {
                // Prevent invalidation of logical slots during binary upgrade
                if s.invalidated() != 0 || (s.database() != 0 && binary_upgrade) {
                    break;
                }
                let now = crate::xlog::timestamp_now();
                let restart = s.restart_lsn();
                // DetermineSlotInvalidationCause
                let cause = if oldest_lsn != 0 && restart != 0 && restart < oldest_lsn {
                    RS_INVAL_WAL_REMOVED
                } else if wal_level && s.database() != 0 {
                    RS_INVAL_WAL_LEVEL
                } else if idle_secs != 0
                    && restart != 0
                    && s.inactive_since > 0
                    && !(in_recovery && s.synced())
                    && (now - s.inactive_since) / 1_000_000 >= idle_secs as i64
                {
                    RS_INVAL_IDLE_TIMEOUT
                } else {
                    break;
                };
                let idle = (now - s.inactive_since) / 1_000_000;
                let report = |terminating: Option<i32>| {
                    // ReportSlotInvalidation
                    let mut e = match terminating {
                        Some(pid) => errors::report!(
                            Log,
                            sqlstate::SUCCESSFUL_COMPLETION,
                            "terminating process %d to release replication slot \"%s\"",
                            pid,
                            name.as_str()
                        ),
                        None => errors::report!(
                            Log,
                            sqlstate::SUCCESSFUL_COMPLETION,
                            "invalidating obsolete replication slot \"%s\"",
                            name.as_str()
                        ),
                    };
                    if cause == RS_INVAL_WAL_REMOVED {
                        let ex = oldest_lsn - restart;
                        e.detail = Some(errors::Msg::plural(
                            "The slot's restart_lsn %X/%08X exceeds the limit by %llu byte.",
                            "The slot's restart_lsn %X/%08X exceeds the limit by %llu bytes.",
                            ex,
                            errors::args![(restart >> 32) as u32, restart as u32, ex],
                        ));
                        e = e.hint(
                            "You might need to increase \"%s\".",
                            errors::args!["max_slot_wal_keep_size"],
                        );
                    } else if cause == RS_INVAL_WAL_LEVEL {
                        e = e.detail(
                            "Logical decoding on standby requires the primary server to either set \"wal_level\" >= \"logical\" or have at least one logical slot when \"wal_level\" = \"replica\".",
                            vec![],
                        );
                    } else {
                        e = e
                            .detail(
                                "The slot's idle time of %lds exceeds the configured \"%s\" duration of %ds.",
                                errors::args![
                                    idle,
                                    "idle_replication_slot_timeout",
                                    idle_secs as i32
                                ],
                            )
                            .hint(
                                "You might need to increase \"%s\".",
                                errors::args!["idle_replication_slot_timeout"],
                            );
                    }
                    e
                };
                match s.active_pid {
                    None => {
                        s.set_u32(88, cause);
                        if cause == RS_INVAL_WAL_REMOVED {
                            s.set_restart_lsn(0);
                        }
                        // the invalidated state persists across a restart
                        if !s.temporary() {
                            let dir = format!("{DIR}/{name}");
                            let path = (format!("{dir}/state.tmp"), format!("{dir}/state"));
                            if let Err(e) = smgr.replace_file(&path.0, &path.1, &s.on_disk()) {
                                let mut e = e;
                                e.severity = errors::Severity::Log;
                                log(e);
                            } else {
                                s.dirty = false;
                            }
                        }
                        let e = report(None);
                        invalidated_logical |= s.database() != 0;
                        drop(slots);
                        log(e);
                        invalidated = true;
                        break;
                    }
                    // nobody to end it (no server): left for later
                    Some(_) if hooks.is_none() => break,
                    Some(pid) => {
                        if last_signaled != pid {
                            let e = report(Some(pid));
                            drop(slots);
                            log(e);
                            if let Some(h) = hooks {
                                (h.terminate)(pid);
                            }
                            last_signaled = pid;
                            slots = lk(&self.slots);
                            continue;
                        }
                        // wait until the slot is released, then look again
                        let wait = std::time::Duration::from_millis(100);
                        slots = (self.released.wait_timeout(slots, wait))
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                    }
                }
            }
        }
        if invalidated_logical && !self.logical_slot_exists() {
            self.request_disable();
        }
        invalidated
    }

    /// `ReplicationSlotRelease`: a persistent slot becomes inactive; a
    /// temporary one stays its owner's until [`Slots::cleanup`].
    pub fn release(&self, name: &str, pid: i32) {
        let mut slots = lk(&self.slots);
        if let Some(s) = slots.iter_mut().find(|s| s.name() == name)
            && s.active_pid == Some(pid)
        {
            if !s.temporary() {
                s.active_pid = None;
            }
            s.inactive_since = crate::xlog::timestamp_now();
            self.released.notify_all();
        }
    }

    /// `ReplicationSlotCleanup` at exit: `pid`'s temporary slots go, the
    /// others it holds are released.
    pub fn cleanup(&self, smgr: &Smgr, pid: i32) {
        self.cleanup_with(smgr, pid, false)
    }

    /// `ReplicationSlotCleanup(synced_only = true)`: only `pid`'s
    /// temporary synced slots go.
    pub fn cleanup_synced(&self, smgr: &Smgr, pid: i32) {
        self.cleanup_with(smgr, pid, true)
    }

    fn cleanup_with(&self, smgr: &Smgr, pid: i32, synced_only: bool) {
        let mut slots = lk(&self.slots);
        let mut dropped_logical = false;
        slots.retain(|s| {
            let gone = s.temporary() && s.active_pid == Some(pid) && (!synced_only || s.synced());
            dropped_logical |= gone && s.database() != 0;
            if gone {
                let _ = remove_dir(smgr, &s.name());
            }
            !gone
        });
        for s in (slots.iter_mut()).filter(|s| s.active_pid == Some(pid) && !synced_only) {
            s.active_pid = None;
            s.inactive_since = crate::xlog::timestamp_now();
        }
        self.released.notify_all();
        drop(slots);
        if dropped_logical && !self.logical_slot_exists() {
            self.request_disable();
        }
    }

    /// `ReplicationSlotDrop` (nowait): the slot must not be in use by
    /// another process.
    pub fn drop_slot(&self, smgr: &Smgr, name: &str, pid: i32) -> Result<()> {
        let mut slots = lk(&self.slots);
        let i = (slots.iter().position(|s| s.name() == name)).ok_or_else(|| not_found(name))?;
        match slots[i].active_pid {
            Some(p) if p != pid => return Err(active(name, p)),
            _ => {}
        }
        let s = slots.remove(i);
        self.released.notify_all();
        drop(slots);
        let r = remove_dir(smgr, name);
        if s.database() != 0 {
            self.request_disable();
        }
        r
    }

    /// `PhysicalConfirmReceivedLocation`.
    pub fn set_restart_lsn(&self, name: &str, lsn: Lsn) {
        if let Some(s) = lk(&self.slots).iter_mut().find(|s| s.name() == name) {
            s.set_restart_lsn(lsn);
        }
    }

    /// `ReplicationSlotAlter`'s change of `failover` / `two_phase`,
    /// written out at once.
    pub fn alter(
        &self,
        smgr: &Smgr,
        name: &str,
        failover: Option<bool>,
        two_phase: Option<bool>,
    ) -> Result<()> {
        let mut slots = lk(&self.slots);
        let Some(s) = slots.iter_mut().find(|s| s.name() == name) else {
            return Err(not_found(name));
        };
        for (at, v) in [(178, failover), (112, two_phase)] {
            if let Some(v) = v
                && (s.data[at] != 0) != v
            {
                s.data[at] = v as u8;
                s.dirty = true;
            }
        }
        if s.dirty && !s.temporary() {
            let dir = format!("{DIR}/{}", s.name());
            let path = (format!("{dir}/state.tmp"), format!("{dir}/state"));
            smgr.replace_file(&path.0, &path.1, &s.on_disk())?;
            s.dirty = false;
        }
        Ok(())
    }

    /// Change slot `name` with `f`; saved if it changed and is persistent
    /// (`ReplicationSlotMarkDirty` + `ReplicationSlotSave`; a logical
    /// slot's builder state too). `None`: no such slot.
    pub fn modify<R>(
        &self,
        smgr: &Smgr,
        name: &str,
        f: impl FnOnce(&mut Slot) -> R,
    ) -> Result<Option<R>> {
        let mut slots = lk(&self.slots);
        let Some(s) = slots.iter_mut().find(|s| s.name() == name) else {
            return Ok(None);
        };
        let r = f(s);
        if s.dirty && !s.temporary() {
            let dir = format!("{DIR}/{}", s.name());
            if s.database() != 0 {
                smgr.replace_file(
                    &format!("{dir}/{SNAPBUILD_FILE}.tmp"),
                    &format!("{dir}/{SNAPBUILD_FILE}"),
                    &s.snapbuild,
                )?;
            }
            let path = (format!("{dir}/state.tmp"), format!("{dir}/state"));
            smgr.replace_file(&path.0, &path.1, &s.on_disk())?;
            s.dirty = false;
        }
        Ok(Some(r))
    }

    /// slotsync.c `synchronize_one_slot`'s new slot: temporary, `synced`,
    /// owned by `pid`, reserving WAL from `restart` with `catalog_xmin`.
    pub fn create_synced(
        &self,
        smgr: &Smgr,
        name: &str,
        max: usize,
        pid: i32,
        logical: (u32, &str, bool, bool),
        (restart, catalog_xmin): (Lsn, u32),
    ) -> Result<()> {
        self.create_unchecked(smgr, (name, true), max, Some(restart), pid, Some(logical))?;
        let mut slots = lk(&self.slots);
        if let Some(s) = slots.iter_mut().find(|s| s.name() == name) {
            s.data[177] = 1;
            s.set_catalog_xmin(catalog_xmin);
        }
        Ok(())
    }

    /// slot.c `ReplicationSlotDrop` / `ReplicationSlotAlter` (`drop`
    /// false) refusing a slot synchronized from the primary while in
    /// recovery.
    pub fn check_not_synced(&self, name: &str, in_recovery: bool, drop: bool) -> Result<()> {
        let synced = lk(&self.slots)
            .iter()
            .any(|s| s.name() == name && s.synced());
        if !(in_recovery && synced) {
            return Ok(());
        }
        let e = match drop {
            true => error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot drop replication slot \"%s\"", name
            ),
            false => error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot alter replication slot \"%s\"", name
            ),
        };
        Err(e.detail(
            "This replication slot is being synchronized from the primary server.",
            vec![],
        ))
    }

    /// slotsync.c `update_synced_slots_inactive_since`: the synced slots
    /// were inactive since `now`.
    pub fn touch_synced(&self, now: i64) {
        for s in lk(&self.slots).iter_mut().filter(|s| s.synced()) {
            s.inactive_since = now;
        }
    }

    /// slot.c `StandbySlotsHaveCaughtup` for `synchronized_standby_slots`
    /// value `list`: the first listed slot whose standby hasn't confirmed
    /// `lsn` yet, with the WARNING to give about it (none: the standby is
    /// connected, only behind). `None`: all have.
    pub fn standby_slots_behind(&self, list: &str, lsn: Lsn) -> Option<(String, Option<PgError>)> {
        if list.is_empty() {
            return None;
        }
        let slots = lk(&self.slots);
        const WAITING: &str = "Logical replication is waiting on the standby associated with replication slot \"%s\".";
        for name in list.split(',').map(|n| n.trim().trim_matches('"')) {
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
            let e = why.map(|(code, m, d, h)| {
                let a = || errors::args![name, "synchronized_standby_slots"];
                PgError::new(errors::Severity::Warning, code, m, a())
                    .detail(d, errors::args![name])
                    .hint(h, a())
            });
            return Some((name.to_string(), e));
        }
        None
    }

    /// Two-phase decoding on from `at` (`two_phase`, `two_phase_at`:
    /// `CreateDecodingContext`, `DecodingContextFindStartpoint`), saved.
    pub fn set_two_phase_at(&self, smgr: &Smgr, name: &str, at: Lsn) -> Result<()> {
        let mut slots = lk(&self.slots);
        let Some(s) = slots.iter_mut().find(|s| s.name() == name) else {
            return Err(not_found(name));
        };
        s.data[112] = 1;
        s.data[104..112].copy_from_slice(&at.to_le_bytes());
        if !s.temporary() {
            let dir = format!("{DIR}/{}", s.name());
            let path = (format!("{dir}/state.tmp"), format!("{dir}/state"));
            smgr.replace_file(&path.0, &path.1, &s.on_disk())?;
        }
        s.dirty = false;
        Ok(())
    }

    /// `PhysicalReplicationSlotNewXmin`.
    pub fn set_xmin(&self, name: &str, xmin: u32, catalog_xmin: u32) {
        if let Some(s) = lk(&self.slots).iter_mut().find(|s| s.name() == name) {
            s.set_u32(72, xmin);
            s.set_u32(76, catalog_xmin);
        }
    }

    /// A logical slot's progress (`LogicalConfirmReceivedLocation` with
    /// `LogicalIncreaseRestartDecodingForSlot` /
    /// `LogicalIncreaseXminForSlot`): `confirmed_flush`, and where decoding
    /// restarts with the catalog horizon it needs there. Written out at
    /// once (`ReplicationSlotSave`) when `save`.
    pub fn set_logical_progress(
        &self,
        smgr: &Smgr,
        name: &str,
        confirmed: Lsn,
        restart: Option<(Lsn, u32, Vec<u8>)>,
        save: bool,
    ) -> Result<()> {
        let mut slots = lk(&self.slots);
        let Some(s) = slots.iter_mut().find(|s| s.name() == name) else {
            return Ok(());
        };
        if s.confirmed_flush() != confirmed {
            s.data[96..104].copy_from_slice(&confirmed.to_le_bytes());
            s.dirty = true;
        }
        let mut snap = None;
        if let Some((lsn, catalog_xmin, b)) = restart {
            s.set_restart_lsn(lsn);
            s.set_u32(76, catalog_xmin);
            if *s.snapbuild != b {
                s.snapbuild = std::sync::Arc::new(b);
                snap = Some(s.snapbuild.clone());
                s.dirty = true;
            }
        }
        if save && (s.dirty || snap.is_some()) && !s.temporary() {
            let dir = format!("{DIR}/{}", s.name());
            if let Some(b) = snap {
                // the builder state first: `state` must not name a
                // restart_lsn whose state isn't on disk
                smgr.replace_file(
                    &format!("{dir}/{SNAPBUILD_FILE}.tmp"),
                    &format!("{dir}/{SNAPBUILD_FILE}"),
                    &b,
                )?;
            }
            smgr.replace_file(
                &format!("{dir}/state.tmp"),
                &format!("{dir}/state"),
                &s.on_disk(),
            )?;
            s.dirty = false;
        }
        Ok(())
    }

    /// `ReplicationSlotSave` of slot `name` if it changed.
    pub fn save(&self, smgr: &Smgr, name: &str) -> Result<()> {
        let mut slots = lk(&self.slots);
        let Some(s) = slots.iter_mut().find(|s| s.name() == name) else {
            return Err(not_found(name));
        };
        if s.dirty && !s.temporary() {
            let dir = format!("{DIR}/{}", s.name());
            let path = (format!("{dir}/state.tmp"), format!("{dir}/state"));
            smgr.replace_file(&path.0, &path.1, &s.on_disk())?;
            s.dirty = false;
        }
        Ok(())
    }

    /// `CheckPointReplicationSlots`: write the changed persistent slots.
    /// Returns the oldest `restart_lsn` as now on disk (temporary slots:
    /// as in memory), which WAL removal must keep (0: none).
    pub fn checkpoint(&self, smgr: &Smgr) -> Result<Lsn> {
        let mut slots = lk(&self.slots);
        let mut min = 0;
        let mut logical_min = 0;
        for s in slots.iter_mut() {
            if s.database() != 0
                && s.restart_lsn() != 0
                && (logical_min == 0 || s.restart_lsn() < logical_min)
            {
                logical_min = s.restart_lsn();
            }
            if s.dirty && !s.temporary() {
                let dir = format!("{DIR}/{}", s.name());
                if s.database() != 0 {
                    // (the builder state first, as in set_logical_progress)
                    smgr.replace_file(
                        &format!("{dir}/{SNAPBUILD_FILE}.tmp"),
                        &format!("{dir}/{SNAPBUILD_FILE}"),
                        &s.snapbuild,
                    )?;
                }
                smgr.replace_file(
                    &format!("{dir}/state.tmp"),
                    &format!("{dir}/state"),
                    &s.on_disk(),
                )?;
                s.dirty = false;
            }
            let l = s.restart_lsn();
            if s.invalidated() == 0 && l != 0 && (min == 0 || l < min) {
                min = l;
            }
        }
        // CheckPointSnapBuild: the last redo pointer is the upper bound
        let redo = crate::control::ControlFile::read(smgr).map_or(0, |c| c.redo);
        crate::logical::check_point_snap_build(smgr, logical_min.min(redo));
        Ok(min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_persist_and_drop() {
        let dir = std::env::temp_dir().join(format!("slot-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(DIR)).unwrap();
        let smgr = Smgr::new(&dir);
        let s = Slots::default();
        s.create(&smgr, ("s1", false), 10, Some(0x100_0028), 7)
            .unwrap();
        s.create(&smgr, ("t1", true), 10, None, 7).unwrap();
        assert!(s.create(&smgr, ("s1", false), 10, None, 8).is_err());
        assert!(s.acquire("s1", 8).is_err());
        assert!(dir.join(DIR).join("t1/state").exists());
        s.cleanup(&smgr, 7);
        assert_eq!(s.list().len(), 1);
        assert!(!dir.join(DIR).join("t1").exists());
        s.set_restart_lsn("s1", 0x200_0000);
        assert_eq!(s.checkpoint(&smgr).unwrap(), 0x200_0000);
        let l = Slots::load(&smgr).unwrap().list();
        assert_eq!(l.len(), 1);
        assert_eq!((l[0].name(), l[0].restart_lsn()), ("s1".into(), 0x200_0000));
        s.drop_slot(&smgr, "s1", 9).unwrap();
        assert!(Slots::load(&smgr).unwrap().list().is_empty());
        assert!(validate_name("Bad").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
