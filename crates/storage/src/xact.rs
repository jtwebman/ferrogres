//! Transactions: xid and OID assignment (varsup.c), the set of
//! running xids (procarray.c), snapshots (`GetSnapshotData`), command ids and
//! combo cids (xact.c, combocid.c), commit/abort into `pg_xact` (clog.c),
//! and files to delete at commit or abort (catalog/storage.c); their WAL
//! records (commit/abort, `XLOG_NEXTOID`, `CLOG_ZEROPAGE`, smgr and
//! database records) and checkpoints with `XLOG_RUNNING_XACTS`.
//!
//! ```no_run
//! # use std::sync::Arc;
//! let cluster = Arc::new(storage::Cluster::open("/data")?);
//! let xact = storage::Transaction::start(&cluster);   // StartTransaction
//! let snap = xact.snapshot();                          // per statement (READ COMMITTED)
//! // ... xact.scan(rel, &snap), heapam::insert(&xact, ...) ...
//! xact.command_counter_increment()?;                   // between statements
//! xact.commit()?;                                      // or .abort(); drop = abort
//! cluster.shutdown()?;                                 // clean pg_control for stock
//! # Ok::<(), errors::PgError>(())
//! ```
//!
//! Subtransactions (`begin_sub`, `commit_sub`, `abort_sub`): xids assigned
//! parent first, parents in `pg_subtrans`, up to
//! `PGPROC_MAX_CACHED_SUBXIDS` per transaction in the proc array (then it
//! overflows and readers look in `pg_subtrans`), snapshots with `subxip`.
//!
//! Waiting for other transactions: [`crate::lmgr`].
//!
//! Serializable snapshots and SSI: [`crate::predicate`].
//!
//! Wraparound limits (varsup.c `SetTransactionIdLimit`): past
//! `xidWarnLimit` each new xid warns, past `xidStopLimit` none is given
//! out; VACUUM moves them on ([`Cluster::set_xid_limit`]).

use crate::clog::{FIRST_NORMAL_XID, XidStatus};
use crate::heap::{self, HeapScan, Vis};
use crate::xlog::{self, Put, Record};
use crate::{Cluster, Db, Oid, RelFileLocator, Result, TransactionId};
use errors::{PgError, args, error, report, sqlstate};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};

pub type CommandId = u32;
/// `SubTransactionId`: numbers a transaction's subtransactions (1 = top).
pub type SubTransactionId = u32;
/// `PGPROC_MAX_CACHED_SUBXIDS`.
const MAX_CACHED_SUBXIDS: usize = 64;
pub const FIRST_COMMAND_ID: CommandId = 0;
const INVALID_COMMAND_ID: CommandId = u32::MAX;
/// `FirstNormalObjectId`: OIDs below are assigned by initdb.
pub const FIRST_NORMAL_OBJECT_ID: Oid = 16384;
/// `FirstGenbkiObjectId`: where bootstrap's own OIDs start.
pub const FIRST_GENBKI_OBJECT_ID: Oid = 10000;
/// `FirstUnpinnedObjectId`: objects initdb makes from here on aren't pinned.
pub const FIRST_UNPINNED_OBJECT_ID: Oid = 12000;
/// `VAR_OID_PREFETCH`: OIDs covered by one `XLOG_NEXTOID` record.
const VAR_OID_PREFETCH: u32 = 8192;
/// The lock owner of hot standby's known-assigned xids (no backend).
pub(crate) const KNOWN_ASSIGNED: u64 = u64::MAX;

/// `TransactionIdPrecedes` for normal xids (modulo-2^32 comparison).
pub fn xid_precedes(a: TransactionId, b: TransactionId) -> bool {
    if a < FIRST_NORMAL_XID || b < FIRST_NORMAL_XID {
        return a < b;
    }
    (a.wrapping_sub(b) as i32) < 0
}

/// Shared transaction state of a cluster (`TransamVariables` + ProcArray).
///
/// `inner` is stock's `ProcArrayLock`: snapshots, `TransactionIdIsInProgress`
/// and the horizons take it shared; only changes to the running set
/// (publishing a new xid, a transaction leaving, hot standby's known-assigned
/// xids, PREPARE) take it exclusively. Snapshot xmins live in per-holder
/// [`XminSlot`]s (`PGPROC.xmin`), stored by their owner under the shared lock
/// and cleared without it.
///
/// Why a horizon never passes an xmin a live snapshot needs (transam/README,
/// procarray.c GetSnapshotData "sufficient to get shared lock"): a snapshot
/// computes its xmin from the running set and `nextXid` and stores it in its
/// slot while still holding `inner` shared. A horizon reader
/// ([`Cluster::horizon`]) holds `inner` shared while it reads
/// `latestCompletedXid`, the running set and then the slots. If an exclusive
/// holder came between the snapshot's hold and the reader's, the store
/// happens-before the reader's load (both synchronize with that writer's
/// lock), so the reader sees the xmin. If none did, both saw the same running
/// set, so the reader's horizon (the oldest of those xids and
/// `latestCompletedXid + 1 <= nextXid`) is no newer than the snapshot's xmin
/// whether or not the slot was seen in time. Running xids only leave under
/// the exclusive lock, and new ones are past `latestCompletedXid`. Clearing a
/// slot can only make horizons newer, for a snapshot no longer used. An
/// imported xmin isn't computed from the running set: its source holds one
/// no newer meanwhile (a parallel leader; for `ImportSnapshot` checked under
/// the exclusive lock, so no horizon is computed in between).
/// `OldestVisibleMXactId` is read with `nextMXact` under the same shared hold;
/// [`Cluster::oldest_multixact`] takes `inner` exclusively instead, since
/// multixacts are created without it.
#[derive(Debug)]
pub(crate) struct Transam {
    inner: RwLock<TransamState>,
    /// The xmin slots, claimed by lock owners ([`Transam::claim`]); never
    /// shrinks (as many as were ever in use at once).
    slots: RwLock<Vec<Arc<XminSlot>>>,
    /// The last serial given to an xmin (`(owner, serial)` names one
    /// transaction of the owner, a `VirtualTransactionId`).
    xmin_serial: AtomicU64,
    /// `XidGenLock`: held while a new xid's `pg_xact`, `pg_commit_ts` and
    /// `pg_subtrans` pages are made (maybe logging their zero-page
    /// records), so the transaction state lock never waits for the WAL;
    /// the checkpoints take it so no xid is handed out meanwhile.
    xid_gen: Mutex<()>,
    /// `OidGenLock`: OID assignment (its `XLOG_NEXTOID` records).
    oids: Mutex<OidGen>,
    /// Notified when transactions or subtransactions leave the running
    /// set: what `XactLockTableWait` blocks on, the one of `xid %
    /// XID_WAIT_SHARDS` (stock waits on the xid's own lock), so an end
    /// wakes only waiters of xids like its own.
    pub(crate) ended: [XidWaits; XID_WAIT_SHARDS],
}

pub(crate) const XID_WAIT_SHARDS: usize = 16;

/// [`Transam::ended`]'s shard: a waiter holds `lock` from its last look
/// until it waits, and counts itself in `waiters` before its first look,
/// so an end with none counted skips the wake.
#[derive(Debug, Default)]
pub(crate) struct XidWaits {
    pub(crate) lock: Mutex<()>,
    pub(crate) cv: Condvar,
    pub(crate) waiters: std::sync::atomic::AtomicUsize,
}

impl XidWaits {
    /// The shard of `xid`.
    pub(crate) fn of(t: &Transam, xid: TransactionId) -> &XidWaits {
        &t.ended[xid as usize % XID_WAIT_SHARDS]
    }
}

/// A session's last slot of a kind ([`Transam::claim`], the lock table's
/// fast-path slots), tried first next time.
pub(crate) type SlotHint<T> = std::sync::Mutex<Option<Arc<T>>>;

/// A snapshot holder's `PGPROC.xmin`, with its serial, `databaseId`,
/// `OldestVisibleMXactId` and `PROC_IN_VACUUM` flags. Only its owner
/// stores into it (see [`Transam`] for the locking).
#[derive(Debug, Default)]
#[repr(align(128))] // a cache line each (Apple silicon's are 128 bytes)
pub(crate) struct XminSlot {
    /// The lock owner using the slot (0: free). Owners are never reused.
    owner: AtomicU64,
    /// The xmin of its first snapshot (0: none, holds nothing back).
    xmin: AtomicU32,
    serial: AtomicU64,
    /// Database (0: unknown, holds back every horizon).
    db: AtomicU32,
    /// The next multixact when the xmin was taken: the multixacts it may
    /// read are no older.
    mxact: AtomicU32,
    /// 1: lazy VACUUM (`PROC_IN_VACUUM`), 2: for wraparound too
    /// (`PROC_VACUUM_FOR_WRAPAROUND`), until the snapshot goes: its xmin
    /// holds back no other's horizon.
    vacuum: AtomicU8,
}

/// What an [`XminSlot`] held when read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Held {
    pub owner: u64,
    pub xmin: TransactionId,
    pub serial: u64,
    pub db: Oid,
    mxact: u32,
    vacuum: u8,
}

impl XminSlot {
    /// The slot's xmin with the rest, if it holds one. Read twice: if the
    /// owner or xmin changed meanwhile, the xmin read was let go (and a new
    /// one is no older than any horizon computed now, see [`Transam`]).
    fn held(&self) -> Option<Held> {
        let (owner, xmin) = (self.owner.load(SeqCst), self.xmin.load(SeqCst));
        if owner == 0 || xmin == 0 {
            return None;
        }
        let h = Held {
            owner,
            xmin,
            serial: self.serial.load(SeqCst),
            db: self.db.load(SeqCst),
            mxact: self.mxact.load(SeqCst),
            vacuum: self.vacuum.load(SeqCst),
        };
        (self.owner.load(SeqCst) == owner && self.xmin.load(SeqCst) == xmin).then_some(h)
    }

    /// Hold `xmin` (the xmin last: readers see the rest with it).
    fn publish(&self, xmin: TransactionId, serial: u64, db: Oid, mxact: u32) {
        self.serial.store(serial, SeqCst);
        self.db.store(db, SeqCst);
        self.mxact.store(mxact, SeqCst);
        self.xmin.store(xmin, SeqCst);
    }

    /// Hold nothing back any more.
    fn clear(&self) {
        self.xmin.store(0, SeqCst);
        self.mxact.store(0, SeqCst);
        self.vacuum.store(0, SeqCst);
    }
}

#[derive(Debug)]
pub(crate) struct TransamState {
    /// `nextXid` as a FullTransactionId (epoch << 32 | xid).
    pub next_xid: u64,
    /// `latestCompletedXid`.
    latest_completed: TransactionId,
    /// Running transactions (the proc array). Their snapshots' xmins are
    /// in [`Transam`]'s slots.
    // ponytail: an xmin never advances within a transaction (stock's does
    // as snapshots are released); READ COMMITTED blocks keep more dead rows.
    running: Vec<Proc>,
    /// `oldestXid` and the limits derived from it.
    pub limits: XidLimits,
}

/// `TransamVariables`' OID counter.
#[derive(Debug)]
struct OidGen {
    next_oid: Oid,
    /// OIDs left before the next `XLOG_NEXTOID` (`oidCount`).
    oid_count: u32,
    /// Not under a postmaster (`!IsPostmasterEnvironment`: bootstrap and
    /// single-user mode): OIDs below `FirstNormalObjectId` are handed out.
    standalone: bool,
}

/// `TransamVariables`' `oldestXid`, `oldestXidDB` and the limits
/// `SetTransactionIdLimit` derives from them, with the name of that
/// database (looked up when the limits are set: the checks can't read
/// catalogs while holding locks).
#[derive(Clone, Debug, Default)]
pub struct XidLimits {
    pub oldest: TransactionId,
    pub oldest_db: Oid,
    pub db_name: Option<String>,
    pub vac: TransactionId,
    pub warn: TransactionId,
    pub stop: TransactionId,
    pub wrap: TransactionId,
}

/// `autovacuum_freeze_max_age`'s default: where `xidVacLimit` goes.
// ponytail: the GUC isn't plumbed down (no autovacuum to signal; the vac
// limit only gates the warn/stop checks, which come later for any value).
pub const AUTOVACUUM_FREEZE_MAX_AGE: u32 = 200_000_000;

impl XidLimits {
    /// varsup.c `SetTransactionIdLimit`'s arithmetic.
    pub fn new(oldest: TransactionId, oldest_db: Oid, db_name: Option<String>) -> XidLimits {
        let f = FIRST_NORMAL_XID;
        let mut wrap = oldest.wrapping_add(u32::MAX >> 1);
        if wrap < f {
            wrap = wrap.wrapping_add(f);
        }
        let back = |by: u32| {
            let mut l = wrap.wrapping_sub(by);
            if l < f {
                l = l.wrapping_sub(f);
            }
            l
        };
        let mut vac = oldest.wrapping_add(AUTOVACUUM_FREEZE_MAX_AGE);
        if vac < f {
            vac = vac.wrapping_add(f);
        }
        XidLimits {
            oldest,
            oldest_db,
            db_name,
            vac,
            warn: back(100_000_000),
            stop: back(3_000_000),
            wrap,
        }
    }

    /// The WARNING past `xidWarnLimit` for the next xid `xid`.
    fn warning(&self, xid: TransactionId) -> PgError {
        let left = self.wrap.wrapping_sub(xid);
        let pct = left as f64 / (u32::MAX / 2) as f64 * 100.0;
        let e = match &self.db_name {
            Some(n) => report!(
                Warning,
                sqlstate::WARNING,
                "database \"%s\" must be vacuumed within %u transactions",
                n,
                left
            ),
            None => report!(
                Warning,
                sqlstate::WARNING,
                "database with OID %u must be vacuumed within %u transactions",
                self.oldest_db,
                left
            ),
        };
        e.detail(
            "Approximately %.2f%% of transaction ID space remains before wraparound.",
            args![pct],
        )
        .hint(
            "To avoid transaction ID assignment failures, execute a database-wide VACUUM in that database.\nYou might also need to commit or roll back old prepared transactions, or drop stale replication slots.",
            args![],
        )
    }

    /// The ERROR past `xidStopLimit`.
    fn stop_error(&self) -> PgError {
        let e = match &self.db_name {
            Some(n) => error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "database is not accepting commands that assign new transaction IDs to avoid wraparound data loss in database \"%s\"",
                n
            ),
            None => error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "database is not accepting commands that assign new transaction IDs to avoid wraparound data loss in database with OID %u",
                self.oldest_db
            ),
        };
        e.hint(
            "Execute a database-wide VACUUM in that database.\nYou might also need to commit or roll back old prepared transactions, or drop stale replication slots.",
            args![],
        )
    }
}

/// `TransactionIdFollowsOrEquals`.
pub fn xid_follows_or_equals(a: TransactionId, b: TransactionId) -> bool {
    !xid_precedes(a, b)
}

/// A running transaction's proc array entry: its top xid and cached subxids
/// (`PGPROC.subxids`, `XidCacheStatus`).
#[derive(Debug)]
struct Proc {
    xid: TransactionId,
    /// The transaction's lock owner (who holds the xid's lock).
    owner: u64,
    subxids: Vec<TransactionId>,
    overflowed: bool,
    /// A prepared transaction's dummy entry (its subxids all listed).
    prepared: bool,
    /// `OldestMemberMXactId`: the next multixact when the xid was
    /// assigned (0: none); it is a member of none older.
    mxact: u32,
    /// `PGPROC.databaseId` (0: unknown, holds back every horizon).
    db: Oid,
    /// `DELAY_CHKPT_IN_COMMIT`: committing, its commit timestamp taken or
    /// about to be, the record not yet in WAL (set under the shared lock).
    in_commit: AtomicBool,
}

impl Transam {
    pub fn new(next_xid: u64, next_oid: Oid, limits: XidLimits) -> Transam {
        Transam {
            xid_gen: Mutex::new(()),
            oids: Mutex::new(OidGen {
                next_oid,
                oid_count: 0,
                standalone: false,
            }),
            inner: RwLock::new(TransamState {
                next_xid,
                latest_completed: (next_xid as u32).wrapping_sub(1),
                running: Vec::new(),
                limits,
            }),
            slots: RwLock::default(),
            xmin_serial: AtomicU64::new(0),
            ended: Default::default(),
        }
    }

    /// `ProcArrayLock` shared.
    pub fn read(&self) -> RwLockReadGuard<'_, TransamState> {
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    /// `ProcArrayLock` exclusive.
    pub fn write(&self) -> RwLockWriteGuard<'_, TransamState> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Wake `XactLockTableWait`ers: transactions or subtransactions
    /// `xids` ended (taken out of `running` already, the `ProcArrayLock`
    /// let go); `None`: any may have. Only shards with waiters are woken.
    pub(crate) fn notify_ended(&self, xids: Option<&[TransactionId]>) {
        let mut shards = 0u32;
        match xids {
            Some(xids) => {
                (xids.iter()).for_each(|&x| shards |= 1 << (x as usize % XID_WAIT_SHARDS))
            }
            None => shards = !0,
        }
        // pairs with the fence after a waiter counts itself: either it
        // is counted here, or its look sees the xid gone
        std::sync::atomic::fence(SeqCst);
        for (i, w) in self.ended.iter().enumerate() {
            if shards & (1 << i) != 0 && w.waiters.load(SeqCst) > 0 {
                drop(w.lock.lock().unwrap_or_else(|e| e.into_inner()));
                w.cv.notify_all();
            }
        }
    }

    /// A free xmin slot for lock owner `owner`: the session's last one
    /// (`hint`) if it is still free, as a backend keeps its `PGPROC`, so
    /// no other session's slot or the slot list's lock is touched; else
    /// the first free one, which becomes the hint. (Taken slots are passed
    /// over with a load: a failed CAS would still take their cache lines.)
    pub(crate) fn claim(&self, owner: u64, hint: &SlotHint<XminSlot>) -> Arc<XminSlot> {
        let free = |s: &XminSlot| {
            s.owner.load(SeqCst) == 0
                && (s.owner).compare_exchange(0, owner, SeqCst, SeqCst).is_ok()
        };
        let mut h = hint.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = h.as_ref().filter(|s| free(s)) {
            return s.clone();
        }
        let slots = self.slots.read().unwrap_or_else(|e| e.into_inner());
        let s = match slots.iter().find(|s| free(s)) {
            Some(s) => s.clone(),
            None => {
                drop(slots);
                let s = Arc::new(XminSlot::default());
                s.owner.store(owner, SeqCst);
                (self.slots.write().unwrap_or_else(|e| e.into_inner())).push(s.clone());
                s
            }
        };
        *h = Some(s.clone());
        s
    }

    /// The slot is free again.
    pub(crate) fn release(&self, s: &XminSlot) {
        s.clear();
        s.owner.store(0, SeqCst);
    }

    /// Each xmin held, as [`XminSlot::held`] reads it.
    pub(crate) fn held(&self) -> impl Iterator<Item = Held> {
        let slots = self.slots.read().unwrap_or_else(|e| e.into_inner());
        (0..slots.len()).filter_map(move |i| slots[i].held())
    }

    /// The slot of lock owner `owner`, if it has one.
    fn slot_of(&self, owner: u64) -> Option<Arc<XminSlot>> {
        let slots = self.slots.read().unwrap_or_else(|e| e.into_inner());
        (slots.iter())
            .find(|s| s.owner.load(SeqCst) == owner)
            .cloned()
    }

    /// Hold `xmin` in `slot` (database `db`), with a new serial and
    /// `nextMXact` (`MultiXactIdSetOldestVisible`); call under the shared
    /// lock at least. Returns the serial.
    fn publish(&self, c: &Cluster, slot: &XminSlot, xmin: TransactionId, db: Oid) -> u64 {
        let serial = self.xmin_serial.fetch_add(1, SeqCst) + 1;
        slot.publish(xmin, serial, db, c.multixact.next());
        serial
    }

    fn xid_gen(&self) -> MutexGuard<'_, ()> {
        self.xid_gen.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn oids(&self) -> MutexGuard<'_, OidGen> {
        self.oids.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Cluster {
    /// The running multixact counters (`MultiXactGetCheckptMulti`).
    pub fn multixact_counters(&self) -> crate::multixact::Counters {
        self.multixact.counters()
    }

    /// On the first write: check the folder was shut down cleanly, find
    /// the end of WAL, and mark `pg_control` "in production" so a crash is
    /// visible to stock (it then replays our WAL; see `Cluster::shutdown`).
    pub(crate) fn begin_writing(&self) -> Result<()> {
        if self.in_recovery() {
            // matches varsup.c GetNewTransactionId
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cannot assign TransactionIds during recovery"
            ));
        }
        self.buffers.with_wal(true, |_, _| Ok(()))
    }

    /// Insert a record without block references (and maybe flush).
    pub(crate) fn log(&self, rec: &Record, flush: bool) -> Result<xlog::Lsn> {
        let end = self.buffers.with_wal(true, |w, smgr| {
            let end = w.insert_simple(smgr, rec)?;
            self.io.add_wal(w.last);
            Ok(end)
        })?;
        if flush {
            self.buffers.flush_wal_to(false, end)?;
        }
        Ok(end)
    }

    /// `CheckPointCLOG`: pages with asynchronous commits wait for their
    /// WAL to be flushed.
    fn flush_clog(&self) -> Result<()> {
        (self.clog).flush_after_wal(&self.smgr, |lsn| self.buffers.flush_wal_to(false, lsn))
    }

    /// Insert a commit or abort record: a commit (`Some((sync, wait))`)
    /// is flushed if `sync`, after `wait`'s group commit sleep
    /// (`XLogFlush`'s `CommitDelay` when `MinimumActiveBackends`). Returns
    /// the record's end.
    fn log_commit(&self, rec: &Record, commit: Option<(bool, CommitWait)>) -> Result<xlog::Lsn> {
        let end = self.log(rec, false)?;
        let Some((true, wait)) = commit else {
            return Ok(end);
        };
        use crate::wait_event as we;
        if wait.delay_us > 0 && self.transam.read().running.len() > wait.siblings as usize {
            let _w = self.io.wait.start(we::COMMIT_DELAY);
            std::thread::sleep(std::time::Duration::from_micros(wait.delay_us as u64));
        }
        // ponytail: the write and the fsync both show as WalSync
        let _w = self.io.wait.start(we::WAL_SYNC);
        self.buffers.flush_wal_to(false, end)?;
        Ok(end)
    }

    /// `GetNewObjectId`: the next OID, wrapping to `FirstNormalObjectId`;
    /// every `VAR_OID_PREFETCH` OIDs an `XLOG_NEXTOID` record, so crash
    /// recovery never hands them out again. Uniqueness within a catalog is
    /// the caller's check (`GetNewOidWithIndex`).
    pub fn new_oid(&self) -> Result<Oid> {
        let mut st = self.transam.oids();
        self.begin_writing()?;
        // standalone, only a wraparound below FirstGenbkiObjectId wraps
        let floor = if st.standalone {
            FIRST_GENBKI_OBJECT_ID
        } else {
            FIRST_NORMAL_OBJECT_ID
        };
        if st.next_oid < floor {
            st.next_oid = FIRST_NORMAL_OBJECT_ID;
            st.oid_count = 0;
        }
        if st.oid_count == 0 {
            let next = st.next_oid.wrapping_add(VAR_OID_PREFETCH);
            self.buffers
                .with_wal(true, |w, smgr| w.put_next_oid(smgr, next))?;
            st.oid_count = VAR_OID_PREFETCH;
        }
        let oid = st.next_oid;
        st.next_oid = st.next_oid.wrapping_add(1);
        st.oid_count -= 1;
        Ok(oid)
    }

    /// Bootstrap or single-user mode (`IsPostmasterEnvironment` false):
    /// [`Cluster::new_oid`] hands out OIDs from `FirstGenbkiObjectId` on.
    pub fn set_standalone(&self) {
        self.transam.oids().standalone = true;
    }

    /// `StopGeneratingPinnedObjectIds`: OIDs from here on are at least
    /// `FirstUnpinnedObjectId` (initdb, after the objects it pins).
    // matches src/backend/access/transam/varsup.c StopGeneratingPinnedObjectIds, SetNextObjectId
    pub fn stop_generating_pinned_oids(&self) -> Result<()> {
        let mut st = self.transam.oids();
        if !st.standalone {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cannot advance OID counter anymore"
            ));
        }
        if st.next_oid > FIRST_UNPINNED_OBJECT_ID {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "too late to advance OID counter to %u, it is now %u",
                FIRST_UNPINNED_OBJECT_ID,
                st.next_oid
            ));
        }
        st.next_oid = FIRST_UNPINNED_OBJECT_ID;
        st.oid_count = 0;
        Ok(())
    }

    /// `GetXLogInsertRecPtr`, which upstream uses as the attribute version
    /// (`GetNextAttributeVersion`).
    pub fn insert_lsn(&self) -> Result<u64> {
        self.buffers.with_wal(true, |w, _| Ok(w.insert_lsn()))
    }

    /// `GetXLogWriteRecPtr` (`pg_current_wal_lsn`): the end of the last record.
    pub fn end_lsn(&self) -> Result<u64> {
        self.buffers.with_wal(true, |w, _| Ok(w.end_lsn()))
    }

    /// `RequestXLogSwitch` (`pg_switch_wal`).
    pub fn switch_wal(&self) -> Result<u64> {
        self.buffers.with_wal(true, |w, smgr| w.switch(smgr))
    }

    /// Walsenders' view of the WAL: `(GetFlushRecPtr, its timeline,
    /// wal_segment_size, RedoRecPtr)`. Opens the WAL without writing.
    pub fn wal_flush_info(&self) -> Result<(u64, u32, u64, u64)> {
        (self.buffers).with_wal(false, |w, _| {
            Ok((w.flushed(), w.timeline(), w.seg_size(), w.redo))
        })
    }

    /// A slot's `wal_status` and `safe_wal_size` (slotfuncs.c, with
    /// `GetWALAvailability`) from its `restart_lsn`; `None` before WAL is
    /// open (a standby).
    pub fn slot_wal_status(
        &self,
        restart: xlog::Lsn,
    ) -> Option<(xlog::WalAvailability, Option<i64>)> {
        if !self.buffers.wal_open() {
            return None;
        }
        let slot_min = self.slots.min_restart_lsn();
        (self.buffers)
            .with_wal(false, |w, _| {
                Ok((
                    w.wal_availability(restart, slot_min),
                    w.safe_wal_size(restart),
                ))
            })
            .ok()
    }

    /// What the WAL wakes after each flush (the walsenders' latches).
    pub fn wal_wakeup(&self) -> &crate::slot::WalSndWakeup {
        &self.buffers.wakeup
    }

    /// `(wal_segment_size, ThisTimeLineID)`.
    pub fn wal_geometry(&self) -> Result<(u64, u32)> {
        self.buffers
            .with_wal(true, |w, _| Ok((w.seg_size(), w.timeline())))
    }

    /// Block I/O and WAL counts since startup, for the statistics.
    pub fn io_counters(&self) -> (crate::bufmgr::IoCounters, crate::xlog::WalStats) {
        self.buffers.io_counters()
    }

    /// `TransactionIdIsInProgress` (callers check their own transaction
    /// first).
    pub fn xid_in_progress(&self, xid: TransactionId) -> bool {
        let mut overflowed = Vec::new();
        {
            let st = self.transam.read();
            for p in &st.running {
                if p.xid == xid || (!xid_precedes(xid, p.xid) && p.subxids.contains(&xid)) {
                    return true;
                }
                if p.overflowed && !xid_precedes(xid, p.xid) {
                    overflowed.push(p.xid);
                }
            }
        }
        if overflowed.is_empty() {
            return false;
        }
        // Some subxids are only in pg_subtrans.
        if self.clog.status(&self.smgr, xid).ok() == Some(XidStatus::Aborted) {
            return false;
        }
        match self.subtrans.topmost(xid) {
            Ok(top) => top != xid && overflowed.contains(&top),
            Err(_) => false,
        }
    }

    /// The lock owner of the running transaction `xid` belongs to (who
    /// holds its transaction lock, lock.c `LOCKTAG_TRANSACTION`).
    pub(crate) fn xid_owner(&self, xid: TransactionId) -> Option<u64> {
        let own = |x: TransactionId| {
            (self.transam.read().running.iter())
                .find(|p| p.xid == x || p.subxids.contains(&x))
                .map(|p| p.owner)
        };
        own(xid).or_else(|| {
            // an overflowed subxid is only in pg_subtrans
            let top = self.subtrans.topmost(xid).ok()?;
            (top != xid && self.xid_in_progress(xid)).then_some(())?;
            own(top)
        })
    }

    /// `BackendXidGetPid`: the pid of the backend running `xid` (0: none).
    pub fn backend_xid_pid(&self, xid: TransactionId) -> i32 {
        self.xid_owner(xid).map_or(0, |o| self.locks.pid_of(o))
    }

    /// The xids running transactions hold locks on: `(owner, xid)` for
    /// each top xid and cached subxid.
    pub(crate) fn running_xids(&self) -> Vec<(u64, TransactionId)> {
        let st = self.transam.read();
        (st.running.iter())
            .flat_map(|p| {
                std::iter::once(p.xid)
                    .chain(p.subxids.iter().copied())
                    .map(|x| (p.owner, x))
            })
            .collect()
    }

    /// `ReadNextFullTransactionId` (for xid8funcs.c, added by P1-134).
    pub fn next_full_xid(&self) -> u64 {
        self.transam.read().next_xid
    }

    /// `GetOldestActiveTransactionId(inCommitOnly, allDbs)`: the oldest
    /// running top xid (of database `db`, `None`: any; with `in_commit`
    /// only those between their commit timestamp and commit record,
    /// `DELAY_CHKPT_IN_COMMIT`), else `nextXid`. Entries of no known
    /// database count everywhere (never too new).
    pub fn oldest_active_xid(&self, db: Option<Oid>, in_commit: bool) -> TransactionId {
        let st = self.transam.read();
        let mut h = st.next_xid as u32;
        for p in &st.running {
            if p.xid >= FIRST_NORMAL_XID
                && (!in_commit || p.in_commit.load(SeqCst))
                && db.is_none_or(|d| p.db == d || p.db == 0)
                && xid_precedes(p.xid, h)
            {
                h = p.xid;
            }
        }
        h
    }

    /// `DELAY_CHKPT_IN_COMMIT` on (`on`) or off for running top xid `xid`.
    pub(crate) fn set_in_commit(&self, xid: TransactionId, on: bool) {
        let st = self.transam.read();
        if let Some(p) = st.running.iter().find(|p| p.xid == xid) {
            p.in_commit.store(on, SeqCst);
        }
    }

    /// `CreateConflictDetectionSlot`: the physical slot (no WAL reserved),
    /// owned by `pid` (the launcher), its xmin at the safe horizon.
    pub fn create_conflict_slot(&self, max: usize, pid: i32) -> Result<()> {
        let name = crate::slot::CONFLICT_DETECTION_SLOT;
        (self.slots).create_unchecked(&self.smgr, (name, false), max, None, pid, None)?;
        self.reset_conflict_slot_xmin()?;
        Ok(())
    }

    /// `reset_conflict_slot_xmin_to_safe_horizon`: the conflict detection
    /// slot's xmin goes back to `GetOldestSafeDecodingTransactionId(false)`
    /// (every database's running xids, the slots' xmins, `nextXid`) unless
    /// already at or before it, and is saved. The new xmin if it changed.
    // matches src/backend/replication/logical/launcher.c reset_conflict_slot_xmin_to_safe_horizon
    pub fn reset_conflict_slot_xmin(&self) -> Result<Option<TransactionId>> {
        let name = crate::slot::CONFLICT_DETECTION_SLOT;
        let new = {
            // the transaction state locked while the xmin changes (stock's
            // ProcArrayLock + XidGenLock): no xid is assigned in between
            let st = self.transam.write();
            let mut h = st.next_xid as u32;
            let slots = self.slots.list();
            let running = st.running.iter().map(|p| p.xid);
            for x in slots.iter().map(|s| s.xmin()).chain(running) {
                if x >= FIRST_NORMAL_XID && xid_precedes(x, h) {
                    h = x;
                }
            }
            let old = (slots.iter().find(|s| s.name() == name)).map_or(0, |s| s.xmin());
            if old != 0 && !xid_precedes(h, old) {
                return Ok(None);
            }
            self.slots.set_xmin(name, h, 0);
            h
        };
        self.slots.save(&self.smgr, name)?;
        Ok(Some(new))
    }

    /// `oldestXid` and its limits (`TransamVariables`).
    pub fn xid_limits(&self) -> XidLimits {
        self.transam.read().limits.clone()
    }

    /// varsup.c `SetTransactionIdLimit`: the new `oldestXid` (the oldest
    /// `datfrozenxid`, of database `db` named `name`) and its limits; the
    /// WARNING if the next xid is past the new warn limit already.
    pub fn set_xid_limit(
        &self,
        oldest: TransactionId,
        db: Oid,
        name: Option<String>,
    ) -> Option<PgError> {
        let l = XidLimits::new(oldest, db, name);
        let mut st = self.transam.write();
        let cur = st.next_xid as u32;
        st.limits = l;
        xid_follows_or_equals(cur, st.limits.warn).then(|| st.limits.warning(cur))
    }

    /// multixact.c `GetOldestMultiXactId`: the oldest multixact a running
    /// transaction may be a member of or may read (`nextMXact` if none).
    pub fn oldest_multixact(&self) -> u32 {
        // exclusive: no snapshot is between reading nextMXact and
        // publishing it (multixacts are made without this lock)
        let st = self.transam.write();
        let mut oldest = self.multixact.counters().next;
        let mine = (st.running.iter().map(|p| p.mxact)).chain(self.transam.held().map(|h| h.mxact));
        for m in mine {
            if m != 0 && crate::multixact::precedes(m, oldest) {
                oldest = m;
            }
        }
        oldest
    }

    /// `GetOldestNonRemovableTransactionId(rel)` (procarray.c
    /// `ComputeXidHorizons`, `GlobalVisHorizonKindForRel`): the oldest xid
    /// a running transaction or snapshot that may read `rel` still sees as
    /// running, `latestCompletedXid + 1` at most. `rel` `None` or shared
    /// (database 0): every database's count (`shared_oldest_nonremovable`);
    /// temporary: only ours (`temp_oldest_nonremovable`); else only those
    /// of `rel`'s database (`data_oldest_nonremovable`; the catalog
    /// horizon is the same without logical slots). `vacuum`'s own snapshot
    /// doesn't count (`PROC_IN_VACUUM`).
    pub fn oldest_nonremovable(
        &self,
        rel: Option<RelFileLocator>,
        vacuum: Option<&Transaction>,
    ) -> TransactionId {
        match rel {
            None => self.horizon(None, vacuum, true),
            Some(r) if r.db == 0 => self.horizon(None, vacuum, true),
            Some(r) if r.backend.is_some() && vacuum.is_some() => {
                self.temp_horizon(vacuum.and_then(|x| x.top_xid_if_any()).unwrap_or(0))
            }
            // (temporary without our xid at hand: the data horizon, which
            // counts our xid too, is no newer)
            Some(r) => self.horizon(Some(r.db), vacuum, true),
        }
    }

    /// `GetOldestTransactionIdConsideredRunning`: like
    /// [`Self::oldest_nonremovable`] for every database, VACUUMs counted.
    pub(crate) fn oldest_considered_running(&self) -> TransactionId {
        self.horizon(None, None, false)
    }

    /// `ComputeXidHorizons`; `db`: count only transactions of that
    /// database (and those of none known: never too new a horizon), `None`:
    /// all; `skip_vacuum`: leave out backends running lazy VACUUM.
    // matches src/backend/storage/ipc/procarray.c ComputeXidHorizons
    // (no hot standby: no KnownAssignedXids; the catalog horizon is the
    // data horizon, slots' catalog_xmin counting for both)
    fn horizon(
        &self,
        db: Option<Oid>,
        vacuum: Option<&Transaction>,
        skip_vacuum: bool,
    ) -> TransactionId {
        let st = self.transam.read();
        let older = |a: TransactionId, b: TransactionId| if xid_precedes(b, a) { b } else { a };
        let counts = |d: Oid| db.is_none_or(|db| d == db || d == 0);
        let mut h = st.latest_completed.wrapping_add(1);
        if h < FIRST_NORMAL_XID {
            h = FIRST_NORMAL_XID;
        }
        for p in st.running.iter().filter(|p| counts(p.db)) {
            h = older(h, p.xid);
        }
        let own = vacuum.map(|x| x.lock_owner);
        // the slots last, under the shared lock (see Transam); ComputeXidHorizons
        // skips backends running lazy VACUUM
        for e in self.transam.held() {
            if Some(e.owner) != own && counts(e.db) && !(skip_vacuum && e.vacuum != 0) {
                h = older(h, e.xmin);
            }
        }
        // replication_slot_xmin, and walsenders' hot standby feedback
        // (a walsender has no database: it counts for all)
        for x in self.slots.xmins().into_iter().chain(self.walsnds.xmins()) {
            h = older(h, x);
        }
        drop(st);
        h
    }

    /// `temp_oldest_nonremovable`: a temporary relation is only ours to
    /// see, so our top xid (`top_xid`, 0: none) or else
    /// `latestCompletedXid + 1`.
    fn temp_horizon(&self, top_xid: TransactionId) -> TransactionId {
        if top_xid != 0 {
            return top_xid;
        }
        let h = self.transam.read().latest_completed.wrapping_add(1);
        h.max(FIRST_NORMAL_XID)
    }

    /// pg_visibility.c `GetStrictOldestNonRemovableTransactionId`: the
    /// oldest xid still running (`GetRunningTransactionData`'s
    /// `oldestRunningXid`, or `oldestDatabaseRunningXid` for a relation
    /// of one database; `nextXid` if none), snapshots not counted; for a
    /// temporary relation [`Self::removable_horizon`].
    pub fn strict_oldest_nonremovable(
        &self,
        rel: RelFileLocator,
        top_xid: TransactionId,
    ) -> TransactionId {
        if rel.backend.is_some() {
            return self.temp_horizon(top_xid);
        }
        let st = self.transam.read();
        let mut h = st.next_xid as u32;
        for p in &st.running {
            if (rel.db == 0 || p.db == rel.db || p.db == 0) && xid_precedes(p.xid, h) {
                h = p.xid;
            }
        }
        h
    }

    /// Whether lock owner `owner` runs a VACUUM for wraparound
    /// (`PROC_VACUUM_FOR_WRAPAROUND`), which lock waiters don't cancel.
    pub fn vacuum_for_wraparound(&self, owner: u64) -> bool {
        (self.transam.slot_of(owner)).is_some_and(|s| s.vacuum.load(SeqCst) == 2)
    }

    /// `GetCurrentVirtualXIDs(limitXmin, excludeXmin0, allDbs = false)`:
    /// the transactions of database `db` (0: any) other than lock owner
    /// `except`'s whose snapshots' xmin is `limit` or older, as
    /// `(owner, serial)`.
    /// Backends running lazy VACUUM don't count (`PROC_IN_VACUUM`).
    // ponytail: no PROC_IN_SAFE_IC exclusion, and the xmin never advances
    // within a transaction: waits for more than stock.
    pub(crate) fn snapshot_holders(
        &self,
        limit: TransactionId,
        except: u64,
        db: Oid,
    ) -> Vec<(u64, u64)> {
        (self.transam.held())
            .filter(|e| e.owner != except && !xid_precedes(limit, e.xmin))
            .filter(|e| db == 0 || e.db == db || e.db == 0)
            .filter(|e| e.vacuum == 0)
            .map(|e| (e.owner, e.serial))
            .collect()
    }

    /// `GlobalVisTestFor(rel)`'s horizon: xids before it are removable
    /// ([`Self::oldest_nonremovable`]; for a temporary relation our top
    /// xid `top_xid`, 0: none).
    pub fn removable_horizon(
        &self,
        rel: crate::RelFileLocator,
        top_xid: TransactionId,
    ) -> TransactionId {
        if rel.backend.is_some() {
            return self.temp_horizon(top_xid);
        }
        self.oldest_nonremovable(Some(rel), None)
    }

    /// `GetSnapshotData` for a transaction whose top xid is `own`; with
    /// `register = Some((slot, db))`, its xmin (if the slot holds none yet)
    /// holds back the horizons of database `db` (0: all) until the owner's
    /// transaction ends or [`Self::forget_scan_snapshot`].
    pub(crate) fn snapshot_for(
        &self,
        own: Option<TransactionId>,
        register: Option<(&XminSlot, Oid)>,
    ) -> Snapshot {
        let st = self.transam.read();
        let xmax = st.next_xid as u32;
        let (mut xip, mut subxip, mut suboverflowed) = (Vec::new(), Vec::new(), false);
        for p in st.running.iter().filter(|p| Some(p.xid) != own) {
            xip.push(p.xid);
            subxip.extend(&p.subxids);
            suboverflowed |= p.overflowed;
        }
        if suboverflowed {
            subxip.clear();
        }
        // Our own xid counts for xmin (procarray.c does it outside the loop).
        let xmin = st
            .running
            .iter()
            .map(|p| p.xid)
            .fold(xmax, |m, x| if xid_precedes(x, m) { x } else { m });
        // MyProc->xmin set under the shared lock (see Transam); with
        // MultiXactIdSetOldestVisible (lock order: transam, multixact)
        if let Some((slot, db)) = register
            && slot.xmin.load(SeqCst) == 0
        {
            self.transam.publish(self, slot, xmin, db);
        }
        drop(st);
        Snapshot {
            xmin,
            xmax,
            xip,
            subxip,
            suboverflowed,
            curcid: 0,
        }
    }

    /// A snapshot for a scan outside any transaction ([`Cluster::scan`]:
    /// catalog loads), registered under a new lock owner so that pruning
    /// keeps what it sees; [`Self::forget_scan_snapshot`] with that owner.
    /// Its xmin holds back database `db`'s horizons (0, a shared catalog:
    /// all), as a backend's catalog snapshot does only its own database's.
    // matches src/backend/utils/time/snapmgr.c GetCatalogSnapshot
    pub(crate) fn scan_snapshot(&self, db: Oid) -> (Snapshot, u64) {
        let owner = self.locks.new_owner();
        let slot = self.transam.claim(owner, &self.io.xmin_hint);
        (self.snapshot_for(None, Some((&slot, db))), owner)
    }

    pub(crate) fn forget_scan_snapshot(&self, owner: u64) {
        if let Some(s) = self.transam.slot_of(owner) {
            self.transam.release(&s);
        }
    }

    /// `TransactionIdDidCommit` (bootstrap and frozen xids always did).
    pub fn xid_did_commit(&self, xid: TransactionId) -> Result<bool> {
        if xid < FIRST_NORMAL_XID {
            return Ok(xid != crate::clog::INVALID_XID);
        }
        Ok(self.clog.status(&self.smgr, xid)? == XidStatus::Committed)
    }

    /// `ProcArrayEndTransaction` / `ProcArrayRemove`: top xid `top` (with
    /// `xids`, itself and its subxids) no longer runs.
    pub(crate) fn proc_array_end(&self, top: TransactionId, xids: &[TransactionId]) {
        let mut st = self.transam.write();
        st.running.retain(|p| p.xid != top);
        for &x in xids {
            if xid_precedes(st.latest_completed, x) {
                st.latest_completed = x;
            }
        }
        drop(st);
        self.transam.notify_ended(Some(xids));
    }

    /// Hot standby's `RecordKnownAssignedTransactionIds`: xids from
    /// `*latest + 1` through `xid` may be running on the primary (seen in
    /// WAL, or assigned before it); each gets a dummy proc array entry
    /// (owner [`KNOWN_ASSIGNED`]) until its commit or abort is replayed,
    /// so snapshots, `TransactionIdIsInProgress` and the horizons see
    /// them. `nextXid` moves past `xid`.
    // ponytail: KnownAssignedXids as proc array entries, one per xid
    // (subxids too, no pg_subtrans); a sorted array if replay of many
    // concurrent transactions gets slow.
    pub(crate) fn known_assigned_add(&self, latest: &mut TransactionId, xid: TransactionId) {
        if xid < FIRST_NORMAL_XID || !xid_precedes(*latest, xid) {
            return;
        }
        let mut st = self.transam.write();
        let mut x = latest.wrapping_add(1);
        loop {
            if x >= FIRST_NORMAL_XID {
                st.running.push(Proc {
                    xid: x,
                    owner: KNOWN_ASSIGNED,
                    subxids: Vec::new(),
                    overflowed: false,
                    prepared: false,
                    mxact: 0,
                    db: 0,
                    in_commit: AtomicBool::new(false),
                });
            }
            if x == xid {
                break;
            }
            x = x.wrapping_add(1);
        }
        crate::xlogrecovery::advance_xid(&mut st.next_xid, xid);
        *latest = xid;
    }

    /// `ExpireTreeKnownAssignedTransactionIds`: `xids` ended (replayed
    /// commit or abort).
    pub(crate) fn known_assigned_end(&self, xids: &[TransactionId]) {
        let mut st = self.transam.write();
        st.running
            .retain(|p| p.owner != KNOWN_ASSIGNED || !xids.contains(&p.xid));
        for &x in xids {
            if xid_precedes(st.latest_completed, x) {
                st.latest_completed = x;
            }
        }
        drop(st);
        self.transam.notify_ended(Some(xids));
    }

    /// `ExpireOldKnownAssignedTransactionIds`: xids before `oldest` (an
    /// `XLOG_RUNNING_XACTS`' oldest running one) ended without a record
    /// (a crash on the primary); `None`: all of them (end of recovery).
    pub(crate) fn known_assigned_expire(&self, oldest: Option<TransactionId>) {
        let mut st = self.transam.write();
        st.running.retain(|p| {
            p.owner != KNOWN_ASSIGNED || oldest.is_some_and(|o| !xid_precedes(p.xid, o))
        });
        drop(st);
        self.transam.notify_ended(None);
    }

    /// Replay moved `nextXid` / `nextOid` on.
    pub(crate) fn set_next_ids(&self, next_xid: u64, next_oid: Oid) {
        let mut st = self.transam.write();
        if next_xid > st.next_xid {
            st.next_xid = next_xid;
        }
        drop(st);
        let mut o = self.transam.oids();
        o.next_oid = next_oid;
        o.oid_count = 0;
    }

    /// The oldest xmin of the snapshots taken here (hot standby feedback's
    /// xmin, `GetOldestXmin` of the standby's own backends): `None` if none.
    pub fn oldest_snapshot_xmin(&self) -> Option<TransactionId> {
        (self.transam.held())
            .map(|e| e.xmin)
            .reduce(|m, x| if xid_precedes(x, m) { x } else { m })
    }

    /// `MarkAsPrepared` for a restored transaction: a dummy proc array
    /// entry for `xid` held by lock owner `owner`, `nextXid` past its
    /// subxids (`PrescanPreparedTransactions`).
    pub(crate) fn proc_array_add_prepared(
        &self,
        xid: TransactionId,
        owner: u64,
        subxids: &[TransactionId],
        oldest_member: Option<u32>,
        db: Oid,
    ) {
        let mut st = self.transam.write();
        for &x in std::iter::once(&xid).chain(subxids) {
            crate::xlogrecovery::advance_xid(&mut st.next_xid, x);
        }
        st.running.push(Proc {
            xid,
            owner,
            subxids: subxids.to_vec(),
            overflowed: false,
            prepared: true,
            mxact: oldest_member.unwrap_or(0),
            db,
            in_commit: AtomicBool::new(false),
        });
    }

    /// `DropRelationFiles` for one relation: the main fork stays as an
    /// empty tombstone until after the next checkpoint if `later`
    /// ([`crate::smgr::Smgr::unlink_later`]).
    pub(crate) fn drop_rel_files(&self, rel: RelFileLocator, later: bool) -> Result<()> {
        // before the unlink: stale catalog snapshots look here
        self.note_dropped(rel);
        self.buffers.write(&self.io).forget(&self.smgr, rel);
        // the file is gone for good: its per-file registries can go too
        self.target_blocks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&rel);
        let mut g = self.target_gens.lock().unwrap_or_else(|e| e.into_inner());
        (self.target_epoch).fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        g.remove(&rel);
        drop(g);
        self.catalog_files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&rel);
        match later {
            true => self.smgr.unlink_later(&rel),
            false => self.smgr.unlink(&rel),
        }
    }

    /// Clean shutdown, as stock's shutdown checkpoint: write all modified
    /// pages and `pg_xact`, fsync, append a shutdown checkpoint record with
    /// our `nextXid`/`nextOid` and write `pg_control` (state "shut down").
    /// After this, stock `postgres` starts on the folder without recovery.
    /// Fails if a transaction is still running. Does nothing if we never
    /// wrote. The cluster stays usable (the next write starts over).
    /// A PANIC (a failed fsync) stops the WAL ([`crate::xlog::Wal::fail`]).
    pub fn shutdown(&self) -> Result<()> {
        (self.shutdown_checkpoint()).map_err(|e| self.buffers.stop_wal_on_panic(e))
    }

    fn shutdown_checkpoint(&self) -> Result<()> {
        let _one = self.lock_checkpoint();
        if !self.buffers.wal_open() || !self.buffers.with_wal(false, |w, _| Ok(w.writing))? {
            return Ok(());
        }
        // xlog.c ShutdownXLOG: with archiving, the last segment is switched
        // out so that every record gets archived
        if self.buffers.wal_settings.archive_mode != crate::xlogarchive::ARCHIVE_MODE_OFF {
            self.buffers.with_wal(true, |w, smgr| w.switch(smgr))?;
        }
        let _gen = self.transam.xid_gen();
        let st = self.transam.read();
        let live = st.running.iter().filter(|p| !p.prepared).count();
        if live > 0 {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot shut down with %d transactions in progress", live as i32
            ));
        }
        // no transaction runs: every tombstone's drop is before this record
        self.smgr.pre_checkpoint();
        // Holding the xact lock while taking the page pool reverses the
        // heapam lock order; safe only because page writers hold an xid,
        // so with none running nobody holds the pool waiting for us.
        self.buffers.flush(&self.smgr, self.checksums())?;
        self.flush_clog()?;
        self.commit_ts.flush(&self.smgr)?;
        self.subtrans.flush(&self.smgr)?;
        self.multixact.flush(&self.smgr)?;
        self.checkpoint_twophase(None)?;
        let multi = self.multixact.counters();
        let mut oids = self.transam.oids();
        let (next_xid, next_oid) = (st.next_xid, oids.next_oid);
        let (oldest, oldest_db) = (st.limits.oldest, st.limits.oldest_db);
        // The record says exactly where OIDs continue.
        oids.oid_count = 0;
        let commit_ts = self.commit_ts.limits();
        let slot_min = self.slots.checkpoint(&self.smgr)?;
        self.origins.checkpoint(&self.smgr)?;
        let logical = self.logical_decoding_for_checkpoint();
        self.buffers.with_wal(false, |w, smgr| {
            w.set_logical_decoding(logical);
            w.set_multi(multi);
            w.set_oldest_xid(oldest, oldest_db);
            w.set_commit_ts(commit_ts);
            w.slot_min_lsn = slot_min;
            w.checkpoint(smgr, true, next_xid, next_oid, 0)?;
            w.writing = false;
            Ok(())
        })?;
        drop((st, oids));
        self.smgr.post_checkpoint();
        self.truncate_subtrans();
        Ok(())
    }

    /// CreateCheckPoint's `TruncateSUBTRANS(GetOldestTransactionIdConsideredRunning())`.
    fn truncate_subtrans(&self) {
        let next = self.next_full_xid() as TransactionId;
        (self.subtrans).truncate(&self.smgr, self.oldest_considered_running(), next);
    }

    /// An online checkpoint (`CreateCheckPoint(0)`): an
    /// `XLOG_CHECKPOINT_REDO` record (the new redo point: pages changed
    /// after it get full-page images again), all modified pages and
    /// `pg_xact` written, `XLOG_RUNNING_XACTS`, then the
    /// `XLOG_CHECKPOINT_ONLINE` record and `pg_control` pointing at it.
    /// Crash recovery then starts at the redo point. Does nothing if we
    /// haven't written since the last checkpoint. A PANIC (a failed
    /// fsync) stops the WAL, so no later checkpoint passes what it lost.
    /// Returns the buffers it wrote (`CheckpointStats.ckpt_bufs_written`).
    pub fn checkpoint(&self) -> Result<u64> {
        self.checkpoint_with(None).map(|s| s.bufs_written)
    }

    /// [`Self::checkpoint`], with what it did. `spread`: the
    /// checkpointer's checkpoint (no `CHECKPOINT_FAST`), paced to finish
    /// its buffer writes within `checkpoint_completion_target` of the
    /// time (`checkpoint_timeout`, the first) and WAL (`CheckPointSegments`)
    /// to the next one: after each buffer, ahead of schedule, it calls the
    /// second (`CheckpointWriteDelay`: the checkpointer's duties and a
    /// 100 ms nap). Pacing stops while another checkpoint waits for this
    /// one.
    pub fn checkpoint_with(
        &self,
        spread: Option<(std::time::Duration, &mut dyn FnMut())>,
    ) -> Result<crate::bufmgr::CheckpointStats> {
        // a standby's CHECKPOINT is a restartpoint
        if self.in_recovery() {
            return self.restartpoint(false).map(|()| Default::default());
        }
        let t0 = std::time::Instant::now();
        let mut st =
            (self.online_checkpoint(spread)).map_err(|e| self.buffers.stop_wal_on_panic(e))?;
        st.total = t0.elapsed();
        Ok(st)
    }

    /// `checkpointing` for a checkpoint that doesn't wait for a spread
    /// one to finish at its pace (`RequestCheckpoint(CHECKPOINT_FAST)`).
    pub(crate) fn lock_checkpoint(&self) -> MutexGuard<'_, ()> {
        self.checkpoint_fast.fetch_add(1, SeqCst);
        let g = self.checkpointing.lock().unwrap_or_else(|e| e.into_inner());
        self.checkpoint_fast.fetch_sub(1, SeqCst);
        g
    }

    fn online_checkpoint(
        &self,
        mut spread: Option<(std::time::Duration, &mut dyn FnMut())>,
    ) -> Result<crate::bufmgr::CheckpointStats> {
        let _one = match spread {
            Some(_) => self.checkpointing.lock().unwrap_or_else(|e| e.into_inner()),
            None => self.lock_checkpoint(),
        };
        if !self.buffers.wal_open() || !self.buffers.with_wal(false, |w, _| Ok(w.writing))? {
            return Ok(Default::default());
        }
        self.smgr.pre_checkpoint();
        let (redo, segs, target) = (self.buffers).with_wal(true, |w, smgr| {
            let redo = w.checkpoint_redo(smgr)?;
            let segs = (w.checkpoint_segments() * w.seg_size()) as f64;
            Ok((redo, segs, w.settings.completion_target))
        })?;
        let started = std::time::Instant::now();
        // Wait for commits logged before the redo point to reach pg_xact
        // (CreateCheckPoint's GetVirtualXIDsDelayingChkpt loop).
        drop(
            self.delay_checkpoint
                .write()
                .unwrap_or_else(|e| e.into_inner()),
        );
        // matches src/backend/postmaster/checkpointer.c IsCheckpointOnSchedule
        let mut cached = 0.0;
        let mut delay = |progress: f64| {
            let Some((timeout, nap)) = spread.as_mut() else {
                return;
            };
            let progress = progress * target;
            if progress < cached || self.checkpoint_fast.load(SeqCst) > 0 {
                return;
            }
            let lsn = self.insert_lsn().unwrap_or(redo);
            let elapsed_wal = lsn.saturating_sub(redo) as f64 / segs;
            let elapsed_time = started.elapsed().as_secs_f64() / timeout.as_secs_f64();
            match elapsed_wal.max(elapsed_time) {
                behind if progress < behind => cached = behind,
                _ => nap(),
            }
        };
        let mut stats = self.buffers.flush_paced(&self.smgr, &mut delay)?;
        self.flush_clog()?;
        self.commit_ts.flush(&self.smgr)?;
        self.subtrans.flush(&self.smgr)?;
        self.multixact.flush(&self.smgr)?;
        self.checkpoint_twophase(Some(redo))?;
        // KeepLogSeg + InvalidateObsoleteReplicationSlots, before the WAL
        // goes: done here, with no lock held, since a slot's process is
        // waited for. ponytail: as of the WAL's end now, not of the
        // checkpoint record (stock's recptr), a few records earlier.
        let slot_min = self.slots.min_restart_lsn();
        let (oldest, idle) = (self.buffers)
            .with_wal(false, |w, _| Ok(w.slot_limits(redo, w.end_lsn(), slot_min)))?;
        (self.slots).invalidate_obsolete(&self.smgr, oldest, idle, false);
        let multi = self.multixact.counters();
        let _gen = self.transam.xid_gen();
        let st = self.transam.read();
        let (r, xids) = running_xacts(&st);
        let locks = self.running_locks(&st);
        let next = st.next_xid as u32;
        let next_oid = {
            let o = self.transam.oids();
            o.next_oid.wrapping_add(o.oid_count)
        };
        let next_xid = st.next_xid;
        let (oldest_xid, oldest_db) = (st.limits.oldest, st.limits.oldest_db);
        // GetOldestActiveTransactionId: top-level xids only.
        let active = xids
            .iter()
            .copied()
            .fold(next, |m, x| if xid_precedes(x, m) { x } else { m });
        let commit_ts = self.commit_ts.limits();
        let slot_min = self.slots.checkpoint(&self.smgr)?;
        self.origins.checkpoint(&self.smgr)?;
        let logical = self.logical_decoding_for_checkpoint();
        self.buffers.with_wal(true, |w, smgr| {
            w.set_logical_decoding(logical);
            if let Some(l) = &locks {
                w.insert_simple(smgr, l)?;
            }
            w.insert_simple(smgr, &r)?;
            w.set_multi(multi);
            w.set_oldest_xid(oldest_xid, oldest_db);
            w.set_commit_ts(commit_ts);
            w.slot_min_lsn = slot_min;
            w.checkpoint(smgr, false, next_xid, next_oid, active)?;
            [stats.segs_added, stats.segs_removed, stats.segs_recycled] = w.ckpt_segs;
            (stats.distance, stats.estimate) = (w.prev_distance, w.distance_estimate());
            Ok(())
        })?;
        drop(st);
        self.smgr.post_checkpoint();
        self.truncate_subtrans();
        Ok(stats)
    }

    /// `LogStandbySnapshot`'s `XLOG_RUNNING_XACTS` (logical decoding builds
    /// its snapshots from them): written with the transaction state locked,
    /// so no transaction ends between what it lists and its place in WAL.
    /// Returns its start and end.
    /// Also `oldestRunningXid` (`GetOldestSafeDecodingTransactionId`).
    pub fn log_standby_snapshot(&self) -> Result<(xlog::Lsn, xlog::Lsn, TransactionId)> {
        let st = self.transam.read();
        let (r, _) = running_xacts(&st);
        let locks = self.running_locks(&st);
        let oldest = u32::from_le_bytes(r.main[16..20].try_into().unwrap());
        let lsns = self.buffers.with_wal(true, |w, smgr| {
            if let Some(l) = &locks {
                w.insert_simple(smgr, l)?;
            }
            let end = w.insert_simple(smgr, &r)?;
            self.io.add_wal(w.last);
            Ok((w.prev(), end, oldest))
        })?;
        drop(st);
        Ok(lsns)
    }

    /// `LogStandbySnapshot`'s `XLOG_STANDBY_LOCK` before its
    /// `XLOG_RUNNING_XACTS`: the relations' AccessExclusiveLocks held by
    /// transactions with an xid (`GetRunningTransactionLocks`), if any.
    fn running_locks(&self, st: &TransamState) -> Option<Record> {
        let locks: Vec<_> = (self.locks.ae_relation_locks().into_iter())
            .filter_map(|(o, db, rel)| {
                let p = st.running.iter().find(|p| p.owner == o)?;
                Some((p.xid, db, rel))
            })
            .collect();
        (!locks.is_empty()).then(|| crate::standby::lock_record(&locks, 0))
    }

    /// A PANIC (or a failed WAL write) stopped the WAL: nothing more can
    /// be written or checkpointed; the server must restart into crash
    /// recovery (stock's postmaster does on a backend's PANIC).
    pub fn crashed(&self) -> bool {
        self.buffers.wal_open()
            && (self.buffers.with_wal(false, |w, _| Ok(w.failed()))).unwrap_or(false)
    }

    /// The `pg_control` bytes we last wrote (`ControlFile.raw` layout), if
    /// we wrote one.
    pub fn written_control(&self) -> Option<Vec<u8>> {
        if !self.buffers.wal_open() {
            return None;
        }
        self.buffers
            .with_wal(false, |w, _| Ok(w.control.clone()))
            .ok()
    }
}

/// An MVCC snapshot (`SnapshotData` for `SNAPSHOT_MVCC`): xids `< xmin` are
/// finished, `>= xmax` not yet started, `xip` running at the time; the own
/// transaction is not in `xip` (see `Transaction::is_current`). `subxip`:
/// the running subxids, unless some transaction had too many
/// (`suboverflowed`: look up the top xid in `pg_subtrans`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub xmin: TransactionId,
    pub xmax: TransactionId,
    pub xip: Vec<TransactionId>,
    pub subxip: Vec<TransactionId>,
    pub suboverflowed: bool,
    /// Changes by our own commands `>= curcid` are not visible.
    pub curcid: CommandId,
}

impl Snapshot {
    /// `XidInMVCCSnapshot`: was `xid` still running for this snapshot?
    pub fn xid_in_snapshot(&self, c: &Cluster, xid: TransactionId) -> bool {
        self.in_snapshot(&c.subtrans, xid)
    }

    fn in_snapshot(&self, subtrans: &crate::subtrans::Subtrans, xid: TransactionId) -> bool {
        if xid_precedes(xid, self.xmin) {
            return false;
        }
        if !xid_precedes(xid, self.xmax) {
            return true;
        }
        if !self.suboverflowed {
            return self.subxip.contains(&xid) || self.xip.contains(&xid);
        }
        let Ok(top) = subtrans.topmost(xid) else {
            return true;
        };
        !xid_precedes(top, self.xmin) && self.xip.contains(&top)
    }
}

/// Combo cid → (cmin, cmax), and the reverse.
type Combos = (
    Vec<(CommandId, CommandId)>,
    HashMap<(CommandId, CommandId), CommandId>,
);

/// What a pending delete removes.
#[derive(Clone, Copy, Debug)]
enum Pending {
    Rel(RelFileLocator),
    /// A database directory (createdb's failure callback, dropdb's
    /// `remove_dbtablespaces`).
    Db(Db),
}

/// A transaction end past its outcome ([`Transaction::hold_visibility`]).
struct Ending {
    commit: bool,
    /// The top xid and all, still in the running set.
    xids: Option<(TransactionId, Vec<TransactionId>)>,
    /// Recording the outcome failed.
    r: Result<()>,
}

/// A top-level transaction (xact.c `TransactionState`, without the block
/// state machine, which is the server's). Methods take `&self` so a scan
/// (borrowing the transaction) can run while the same transaction updates
/// rows, as the executor does. Dropping it unfinished aborts it.
/// pg_upgrade's "next OID" values (catalog/binary_upgrade.h), set by the
/// `binary_upgrade_set_next_*` functions and consumed (reset to 0) by the
/// next CREATE that needs one. Per session, like stock's backend globals.
#[derive(Default, Debug)]
pub struct BinaryUpgrade {
    pub tablespace: Cell<Oid>,
    pub pg_type: Cell<Oid>,
    pub array_type: Cell<Oid>,
    pub mrng_type: Cell<Oid>,
    pub mrng_array_type: Cell<Oid>,
    pub heap_class: Cell<Oid>,
    pub heap_relfilenumber: Cell<Oid>,
    pub index_class: Cell<Oid>,
    pub index_relfilenumber: Cell<Oid>,
    pub toast_class: Cell<Oid>,
    pub toast_relfilenumber: Cell<Oid>,
    pub pg_enum: Cell<Oid>,
    pub authid: Cell<Oid>,
    /// `binary_upgrade_next_attribute_versions`.
    pub attribute_versions: RefCell<Option<Vec<u64>>>,
    /// `binary_upgrade_record_init_privs`.
    pub record_init_privs: Cell<bool>,
}

pub struct Transaction {
    cluster: Arc<Cluster>,
    /// The top transaction, then each open subtransaction.
    levels: RefCell<Vec<Level>>,
    /// The last `SubTransactionId` handed out.
    last_subid: Cell<SubTransactionId>,
    cid: Cell<CommandId>,
    cid_used: Cell<bool>,
    /// Combo cid → (cmin, cmax), and the reverse map (combocid.c).
    combos: RefCell<Combos>,
    /// Files to remove: (what, at commit?, nest level)
    /// (`PendingRelDelete`).
    pending_deletes: RefCell<Vec<(Pending, bool, usize)>>,
    done: Cell<bool>,
    /// A main fork made by `create_storage` whose `XLOG_SMGR_CREATE` waits
    /// for the next storage call: none if `create_init_fork` follows (an
    /// unlogged relation's main fork is not logged).
    unlogged_check: Cell<Option<RelFileLocator>>,
    /// Something in this transaction wrote a catalog every database
    /// reads (roles, databases, tablespaces): other sessions must reread.
    shared_catalogs: Cell<bool>,
    /// A catalog row was written (stock: `transInvalInfo` is set).
    catalog_wrote: Cell<bool>,
    /// `on_commit_launcher_wakeup` ([`Transaction::launcher_wakeup_at_commit`]).
    launcher_wakeup: Cell<bool>,
    /// `default_toast_compression`: `p` (pglz) or `l` (lz4, the default as in
    /// a stock build with lz4).
    toast_compression: Cell<u8>,
    /// How the commit waits for its WAL ([`Transaction::set_commit_wait`]).
    commit_wait: Cell<CommitWait>,
    /// `replorigin_xact_state` ([`Transaction::set_origin`]).
    pub(crate) origin: Cell<(u16, u64, i64)>,
    /// [`Transaction::hold_visibility`]: the next end stops before
    /// others see it and leaves the rest here.
    held: RefCell<Option<Option<Ending>>>,
    /// Heap reloption `fillfactor` (percent) of the relations written,
    /// where not 100 (the relcache's `rd_options`).
    fillfactors: RefCell<Vec<(RelFileLocator, u8)>>,
    /// The REPLICA IDENTITY of the heaps written, where logical decoding
    /// needs old rows logged ([`Transaction::set_replica_identity`]).
    repl_idents: RefCell<HashMap<RelFileLocator, crate::heapam::ReplIdent>>,
    /// Relations written without logical decoding info
    /// ([`Transaction::set_no_logical`]).
    no_logical: RefCell<Vec<RelFileLocator>>,
    /// The session's heap insert target blocks.
    targets: RefCell<std::rc::Rc<crate::TargetBlocks>>,
    /// The session's pg_upgrade "next OID" values, in binary upgrade mode.
    binary_upgrade: RefCell<Option<std::rc::Rc<BinaryUpgrade>>>,
    /// The TOAST tables of the heaps written, as their callers' catalog
    /// snapshots had them ([`Transaction::set_toast`]).
    toast_infos: RefCell<crate::FastMap<RelFileLocator, std::rc::Rc<crate::toast::ToastInfo>>>,
    /// `xactStartTimestamp`: microseconds since 2000-01-01 (a timestamptz).
    start_time: Cell<i64>,
    /// Who holds this transaction's relation locks in the shared table.
    pub(crate) lock_owner: u64,
    /// Where its snapshots' xmin is held ([`Transaction::xmin_slot`]).
    xmin_slot: std::cell::OnceCell<Arc<XminSlot>>,
    /// The fast-path relation locks' slot, claimed on first use.
    pub(crate) fast_slot: std::cell::OnceCell<Arc<crate::lmgr::FastSlot>>,
    /// The relation locks held (`LOCALLOCK`s): tag, mode, the nest level
    /// that took it.
    pub(crate) rel_locks: RefCell<Vec<(crate::lmgr::RelTag, i32, usize)>>,
    pub(crate) lock_wait: RefCell<crate::lmgr::LockWait>,
    /// Where in the statement the relation being locked is named
    /// (`errposition` of the parser's callback): `log_lock_waits` lines
    /// carry it.
    pub(crate) wait_position: Cell<Option<u32>>,
    /// [`Transaction::arm_lock_retry`]'s mark, whether any wait (not
    /// only one on a changed relation) asks, and whether one asked.
    pub(crate) retry_mark: Cell<Option<crate::lmgr::WriteMark>>,
    pub(crate) retry_any_wait: Cell<bool>,
    pub(crate) retry_wanted: Cell<bool>,
    /// Calls of [`Transaction::xid`]: every write makes one.
    writes: Cell<u64>,
    /// Catalog row writes for pg_stat: (relation, 0 insert / 1 update / 2
    /// delete, nest level + 1). The session drains it into its pgstat.
    catalog_stats: RefCell<Vec<(Oid, u8, usize)>>,
    /// Catalog rows updated in place, as (catalog, row oid): their
    /// invalidation goes out at once, not at commit (inval.c
    /// `CacheInvalidateHeapTupleInplace`). The session drains it.
    inplace: RefCell<Vec<(Oid, Oid)>>,
    /// Inheritance children lists read before a wait asked for a retry
    /// ([`Transaction::pin_inh_for_retry`]).
    pub(crate) inh_pins: RefCell<HashMap<Oid, Vec<Oid>>>,
    /// `XACT_FLAGS_ACCESSEDTEMPNAMESPACE`: temp objects were used.
    accessed_temp: Cell<bool>,
    /// `XACT_FLAGS_ACQUIREDACCESSEXCLUSIVELOCK`: a Standby LOCK record was
    /// logged, so the end record tells standbys to release (`XACT_XINFO_HAS_AE_LOCKS`).
    pub(crate) ae_locks: Cell<bool>,
    /// `MySerializableXact`: our id in the predicate lock manager, once a
    /// serializable snapshot was taken ([`crate::predicate`]).
    pub(crate) sxact: Cell<Option<u64>>,
    /// [`Transaction::stable_latest_xid`]'s value once read (0: not yet).
    stable_xid: Cell<TransactionId>,
    /// `OldestMemberMXactId` of our backend: the next multixact at our
    /// first row lock, update or delete; we are a member of none older.
    oldest_member: Cell<Option<u32>>,
    /// WARNINGs raised below the executor (the xid wraparound warning),
    /// for the session to send ([`Transaction::take_notices`]).
    notices: RefCell<Vec<PgError>>,
    /// `MXactCache`: the multixacts this transaction created, by their
    /// sorted members, newest first ([`Cluster::multi_create`]).
    pub(crate) mxact_cache:
        RefCell<std::collections::VecDeque<(Vec<crate::multixact::Member>, u32)>>,
    /// A parallel worker's copy of its leader's transaction
    /// ([`Transaction::parallel_worker`]): it reads, never writes or ends.
    worker: bool,
    /// `MyDatabaseId` (0: none set): recorded with our xid and xmin.
    pub(crate) db: Cell<Oid>,
}

/// How a commit waits for its WAL: `synchronous_commit` (`local`,
/// `remote_write`, `remote_apply` and `on` are all `sync` without
/// synchronous replication), and the group commit sleep `commit_delay`
/// (microseconds) when at least `commit_siblings` other transactions run.
#[derive(Clone, Copy, Debug)]
pub struct CommitWait {
    pub sync: bool,
    pub delay_us: u32,
    pub siblings: u32,
    /// `SyncRepWaitMode` when synchronous replication is asked for
    /// (`synchronous_commit` above local, `max_wal_senders` > 0):
    /// [`crate::syncrep::WAIT_WRITE`] and so on.
    pub remote: Option<u8>,
}

impl Default for CommitWait {
    fn default() -> Self {
        CommitWait {
            sync: true,
            delay_us: 0,
            siblings: 5,
            remote: None,
        }
    }
}

/// What a parallel worker's transaction copies of its leader's
/// (`SerializeTransactionState`, `SerializeComboCIDState`): the xids
/// that count as current, the command id and the combo cids.
#[derive(Clone, Debug)]
pub struct ParallelXact {
    levels: Vec<Level>,
    cid: CommandId,
    combos: Combos,
    start_time: i64,
    toast_compression: u8,
    db: Oid,
}

/// One level of a transaction (`TransactionStateData`'s xid parts).
#[derive(Clone, Debug, Default)]
struct Level {
    xid: Option<TransactionId>,
    subid: SubTransactionId,
    /// `childXids`: xids of committed subtransactions (ascending, as
    /// children get theirs after their parents).
    children: Vec<TransactionId>,
    /// Ids of committed subtransactions (ascending).
    child_subids: Vec<SubTransactionId>,
}

impl std::fmt::Debug for Transaction {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("levels", &self.levels.borrow())
            .field("cid", &self.cid.get())
            .finish()
    }
}

impl Transaction {
    /// `StartTransaction`: no xid until the first write.
    pub fn start(cluster: &Arc<Cluster>) -> Transaction {
        let d = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        // Unix epoch to 2000-01-01 is 946684800 s.
        let now = (d.as_secs() as i64 - 946_684_800) * 1_000_000 + d.subsec_micros() as i64;
        Self::start_at(cluster, now)
    }

    /// `StartTransaction` with `xactStartTimestamp` = `start_time`, a
    /// timestamptz (an implicit transaction starts when its statement did).
    pub fn start_at(cluster: &Arc<Cluster>, start_time: i64) -> Transaction {
        Transaction {
            cluster: cluster.clone(),
            levels: RefCell::new(vec![Level {
                subid: 1,
                ..Level::default()
            }]),
            last_subid: Cell::new(1),
            cid: Cell::new(FIRST_COMMAND_ID),
            cid_used: Cell::new(false),
            combos: RefCell::default(),
            pending_deletes: RefCell::default(),
            unlogged_check: Cell::new(None),
            shared_catalogs: Cell::new(false),
            catalog_wrote: Cell::new(false),
            launcher_wakeup: Cell::new(false),
            done: Cell::new(false),
            toast_compression: Cell::new(b'l'),
            commit_wait: Cell::new(CommitWait::default()),
            origin: Cell::new((0, 0, 0)),
            held: RefCell::new(None),
            fillfactors: RefCell::default(),
            repl_idents: RefCell::default(),
            no_logical: RefCell::default(),
            targets: RefCell::default(),
            binary_upgrade: RefCell::default(),
            toast_infos: RefCell::default(),
            start_time: Cell::new(start_time),
            lock_owner: cluster.locks.new_owner(),
            xmin_slot: Default::default(),
            fast_slot: Default::default(),
            rel_locks: RefCell::default(),
            lock_wait: RefCell::default(),
            wait_position: Cell::new(None),
            retry_mark: Cell::new(None),
            retry_any_wait: Cell::new(false),
            retry_wanted: Cell::new(false),
            writes: Cell::new(0),
            catalog_stats: RefCell::default(),
            inplace: RefCell::default(),
            inh_pins: RefCell::default(),
            accessed_temp: Cell::new(false),
            ae_locks: Cell::new(false),
            sxact: Cell::new(None),
            stable_xid: Cell::new(0),
            oldest_member: Cell::new(None),
            notices: RefCell::default(),
            mxact_cache: RefCell::default(),
            worker: false,
            db: Cell::new(0),
        }
    }

    /// The state a parallel worker restores ([`Self::parallel_worker`]).
    // matches src/backend/access/transam/xact.c SerializeTransactionState
    pub fn parallel_state(&self) -> ParallelXact {
        ParallelXact {
            levels: self.levels.borrow().clone(),
            cid: self.cid.get(),
            combos: self.combos.borrow().clone(),
            start_time: self.start_time.get(),
            toast_compression: self.toast_compression.get(),
            db: self.db.get(),
        }
    }

    /// A parallel worker's transaction: the leader's xids, command id and
    /// combo cids, for reading only (no xid, no commit or abort of its own;
    /// its locks are its own and go when it is dropped).
    // matches src/backend/access/transam/xact.c StartParallelWorkerTransaction
    pub fn parallel_worker(cluster: &Arc<Cluster>, p: &ParallelXact) -> Transaction {
        let mut x = Self::start_at(cluster, p.start_time);
        *x.levels.get_mut() = p.levels.clone();
        x.cid.set(p.cid);
        *x.combos.get_mut() = p.combos.clone();
        x.toast_compression.set(p.toast_compression);
        x.db.set(p.db);
        x.worker = true;
        x
    }

    /// `IsParallelWorker`.
    pub fn is_parallel_worker(&self) -> bool {
        self.worker
    }

    /// A parallel worker may not write (`AssignTransactionId`,
    /// `GetCurrentCommandId(true)`).
    fn check_not_worker(&self, depth: usize) -> Result<()> {
        if !self.worker {
            return Ok(());
        }
        Err(if self.levels.borrow()[depth].xid.is_some() {
            error!(
                sqlstate::INVALID_TRANSACTION_STATE,
                "cannot modify data in a parallel worker"
            )
        } else {
            error!(
                sqlstate::INVALID_TRANSACTION_STATE,
                "cannot assign transaction IDs during a parallel operation"
            )
        })
    }

    /// `MultiXactIdSetOldestMember`: before an operation that may put our
    /// xid in a multixact.
    pub(crate) fn set_oldest_member(&self) {
        if self.oldest_member.get().is_none() {
            self.oldest_member
                .set(Some(self.cluster.multixact_counters().next));
        }
    }

    /// Note that this transaction used temp objects
    /// (`MyXactFlags |= XACT_FLAGS_ACCESSEDTEMPNAMESPACE`).
    pub fn note_temp_access(&self) {
        self.accessed_temp.set(true);
    }

    /// Whether [`Self::note_temp_access`] was called.
    pub fn accessed_temp(&self) -> bool {
        self.accessed_temp.get()
    }

    /// `MyDatabaseId`: the database this transaction runs in, before its
    /// first snapshot or xid. Its xid and xmin then hold back only that
    /// database's horizons (and the shared one).
    pub fn set_database(&self, db: Oid) {
        self.db.set(db);
    }

    /// Set `default_toast_compression` (`p` or `l`) for this transaction's
    /// writes; the session passes its GUC value in.
    pub fn set_default_toast_compression(&self, method: u8) {
        self.toast_compression.set(method);
    }

    /// The session's `synchronous_commit`, `commit_delay` and
    /// `commit_siblings` as of the commit (set before it).
    pub fn set_commit_wait(&self, w: CommitWait) {
        self.commit_wait.set(w);
    }

    /// `replorigin_xact_state`, set before the commit: the session's
    /// replication origin (0: none), the remote commit's LSN and time
    /// (0: unknown). The end record carries them and the origin's
    /// progress moves to them.
    pub fn set_origin(&self, origin: (u16, u64, i64)) {
        self.origin.set(origin);
    }

    /// The next end (commit, restart) stops once it is durable and, if
    /// synchronous, replicated: still running for everyone else, its locks
    /// held, until [`Transaction::end_held`]. So a caller can wait for the
    /// standbys without holding what others need meanwhile (the catalogs
    /// a commit publishes) and still publish atomically with visibility.
    pub fn hold_visibility(&self) {
        *self.held.borrow_mut() = Some(None);
    }

    /// `AtEOXact_Inval`'s injection point, run by the committer once the
    /// commit is visible and published (stock: visible, invalidations not
    /// yet sent). ponytail: ours runs after the locks are released and
    /// not for aborts; waiting inside the end would hold the catalog lock.
    pub fn eoxact_inval_point(&self) -> Result<()> {
        if self.catalog_wrote.replace(false) {
            crate::injection_point!(self, "transaction-end-process-inval")?;
        }
        Ok(())
    }

    /// Finish what [`Transaction::hold_visibility`] held: the transaction
    /// leaves the running set, its locks go. Returns the end's outcome.
    pub fn end_held(&self) -> Result<()> {
        match self.held.take() {
            Some(Some(e)) => self.end(e),
            _ => Ok(()),
        }
    }

    /// What [`Transaction::set_origin`] set (the session's origin from
    /// the start).
    pub fn origin(&self) -> (u16, u64, i64) {
        self.origin.get()
    }

    pub fn default_toast_compression(&self) -> u8 {
        self.toast_compression.get()
    }

    /// Heap `rel`'s fillfactor reloption for this transaction's inserts
    /// (the executor passes it in when it opens the relation).
    pub fn set_fillfactor(&self, rel: RelFileLocator, fillfactor: u8) {
        let mut f = self.fillfactors.borrow_mut();
        f.retain(|(r, _)| *r != rel);
        if fillfactor < 100 {
            f.push((rel, fillfactor));
        }
    }

    /// Heap `rel`'s REPLICA IDENTITY for this transaction's updates and
    /// deletes (the executor passes it in when it opens the relation, like
    /// [`Transaction::set_fillfactor`]); unset: no old row is logged.
    pub fn set_replica_identity(&self, rel: RelFileLocator, ident: crate::heapam::ReplIdent) {
        self.repl_idents.borrow_mut().insert(rel, ident);
    }

    /// This transaction's writes to `rel` aren't for logical decoding
    /// (`TABLE_{INSERT,UPDATE,DELETE}_NO_LOGICAL`: REPACK (CONCURRENTLY)'s
    /// transient table).
    pub fn set_no_logical(&self, rel: RelFileLocator) {
        self.no_logical.borrow_mut().push(rel);
    }

    pub(crate) fn no_logical(&self, rel: RelFileLocator) -> bool {
        self.no_logical.borrow().contains(&rel)
    }

    pub(crate) fn replica_identity(&self, rel: RelFileLocator) -> crate::heapam::ReplIdent {
        let m = self.repl_idents.borrow();
        m.get(&rel)
            .cloned()
            .unwrap_or(crate::heapam::ReplIdent::Nothing)
    }

    /// Heap `rel`'s TOAST table for this transaction's writes (`None`: it
    /// has none); the caller passes it in when it opens the relation, like
    /// [`Transaction::set_fillfactor`]. A heap never set stores big values
    /// inline only.
    pub fn set_toast(&self, rel: RelFileLocator, info: Option<crate::toast::ToastInfo>) {
        let mut m = self.toast_infos.borrow_mut();
        match info {
            Some(i) => m.insert(rel, std::rc::Rc::new(i)),
            None => m.remove(&rel),
        };
    }

    pub(crate) fn toast_info(
        &self,
        rel: RelFileLocator,
    ) -> Option<std::rc::Rc<crate::toast::ToastInfo>> {
        self.toast_infos.borrow().get(&rel).cloned()
    }

    /// The session's insert target blocks, kept across its transactions
    /// (else this transaction has its own).
    pub fn set_target_blocks(&self, t: std::rc::Rc<crate::TargetBlocks>) {
        *self.targets.borrow_mut() = t;
    }

    /// Binary upgrade mode (`IsBinaryUpgrade`): the session's pending
    /// "next OID" values, kept across its transactions.
    pub fn set_binary_upgrade(&self, b: std::rc::Rc<BinaryUpgrade>) {
        *self.binary_upgrade.borrow_mut() = Some(b);
    }

    /// The session's pending "next OID" values; `None` unless in binary
    /// upgrade mode (`IsBinaryUpgrade`).
    pub fn binary_upgrade(&self) -> Option<std::rc::Rc<BinaryUpgrade>> {
        self.binary_upgrade.borrow().clone()
    }

    pub(crate) fn target_blocks(&self) -> std::rc::Rc<crate::TargetBlocks> {
        self.targets.borrow().clone()
    }

    /// `RelationGetTargetPageFreeSpace(rel, HEAP_DEFAULT_FILLFACTOR)`.
    pub fn target_page_free_space(&self, rel: RelFileLocator) -> usize {
        let f = self.fillfactors.borrow();
        let ff = f.iter().find(|(r, _)| *r == rel).map_or(100, |(_, ff)| *ff);
        crate::BLCKSZ * (100 - ff as usize) / 100
    }

    /// A number no other transaction of this cluster has had (its lock
    /// owner id): tells transactions apart where addresses get reused.
    pub fn serial(&self) -> u64 {
        self.lock_owner
    }

    /// `GetCurrentTransactionStartTimestamp`: a timestamptz.
    pub fn start_timestamp(&self) -> i64 {
        self.start_time.get()
    }

    pub fn cluster(&self) -> &Arc<Cluster> {
        &self.cluster
    }

    /// `GetCurrentTransactionIdIfAny`: the current (sub)transaction's xid.
    pub fn xid_if_any(&self) -> Option<TransactionId> {
        self.levels.borrow().last().and_then(|l| l.xid)
    }

    /// `GetTopTransactionIdIfAny`.
    pub fn top_xid_if_any(&self) -> Option<TransactionId> {
        self.levels.borrow()[0].xid
    }

    /// `GetStableLatestTransactionId`: the top xid if assigned, else the
    /// next xid, read once per transaction.
    pub fn stable_latest_xid(&self) -> TransactionId {
        if self.stable_xid.get() == 0 {
            let xid = (self.top_xid_if_any())
                .unwrap_or_else(|| self.cluster.next_full_xid() as TransactionId);
            self.stable_xid.set(xid);
        }
        self.stable_xid.get()
    }

    /// `GetTopTransactionId`: the top transaction's xid, assigned on first
    /// use.
    pub fn top_xid(&self) -> Result<TransactionId> {
        self.check_not_worker(0)?;
        self.assign_xid(0)
    }

    /// Bootstrap mode's xid: `GetNewTransactionId` hands out
    /// `BootstrapTransactionId` (rows count as frozen; no xid consumed).
    // matches src/backend/access/transam/varsup.c GetNewTransactionId
    pub fn use_bootstrap_xid(&self) {
        self.levels.borrow_mut()[0].xid = Some(crate::clog::BOOTSTRAP_XID);
    }

    /// `GetCurrentTransactionId`: the current (sub)transaction's xid,
    /// assigned on first use.
    pub fn xid(&self) -> Result<TransactionId> {
        let depth = self.levels.borrow().len() - 1;
        self.check_not_worker(depth)?;
        self.writes.set(self.writes.get() + 1);
        self.assign_xid(depth)
    }

    /// `AssignTransactionId`: parents first (`GetNewTransactionId`,
    /// `ExtendCLOG`, `ExtendSUBTRANS`, `SubTransSetParent`, the proc
    /// array's subxid cache).
    pub(crate) fn assign_xid(&self, depth: usize) -> Result<TransactionId> {
        if let Some(x) = self.levels.borrow()[depth].xid {
            return Ok(x);
        }
        let parent = match depth {
            0 => None,
            d => Some(self.assign_xid(d - 1)?),
        };
        let c = &self.cluster;
        c.begin_writing()?;
        // matches src/backend/access/transam/varsup.c GetNewTransactionId:
        // the pages for the xid are made under XidGenLock only; the
        // transaction state is locked just to publish it
        let _gen = c.transam.xid_gen();
        let mut st = loop {
            let xid = {
                let st = c.transam.read();
                let xid = st.next_xid as u32;
                if xid_follows_or_equals(xid, st.limits.vac) {
                    if xid_follows_or_equals(xid, st.limits.stop) {
                        return Err(st.limits.stop_error());
                    }
                    if xid_follows_or_equals(xid, st.limits.warn) {
                        self.notices.borrow_mut().push(st.limits.warning(xid));
                    }
                }
                xid
            };
            self.extend_for_xid(xid)?;
            let st = c.transam.write();
            // (only replay moves nextXid otherwise)
            if st.next_xid as u32 == xid {
                break st;
            }
        };
        let xid = st.next_xid as u32;
        // FullTransactionIdAdvance: skip the special xids after wraparound.
        st.next_xid += 1;
        while (st.next_xid as u32) < FIRST_NORMAL_XID {
            st.next_xid += 1;
        }
        drop(_gen);
        match parent {
            None => st.running.push(Proc {
                xid,
                owner: self.lock_owner,
                subxids: Vec::new(),
                overflowed: false,
                prepared: false,
                mxact: c.multixact.counters().next,
                db: self.db.get(),
                in_commit: AtomicBool::new(false),
            }),
            Some(p) => {
                c.subtrans.set_parent(xid, p);
                let top = self.levels.borrow()[0].xid;
                if let Some(proc) = st.running.iter_mut().find(|r| Some(r.xid) == top) {
                    if proc.subxids.len() < MAX_CACHED_SUBXIDS {
                        proc.subxids.push(xid);
                    } else {
                        proc.overflowed = true;
                    }
                }
            }
        }
        self.levels.borrow_mut()[depth].xid = Some(xid);
        drop(st);
        if depth == 0 {
            crate::predicate::register_xid(self, xid);
        } else if c.slots.logical_info_active()
            && let Some(top) = self.levels.borrow()[0].xid
        {
            // Logical decoding must know a subtransaction's top-level
            // transaction before it ends (to stream it as part of it).
            // Stock tags the subtransaction's first record with
            // XLR_BLOCK_ID_TOPLEVEL_XID (IsSubxactTopXidLogPending); we log
            // an XLOG_XACT_ASSIGNMENT (xtop, nsubxacts, xsub[]) instead,
            // which stock's decoder and redo read too.
            let mut r = Record::new(xlog::RM_XACT_ID, 0x50, xid);
            r.main.u32(top).u32(1).u32(xid);
            c.log(&r, false)?;
        }
        Ok(xid)
    }

    /// `ExtendCLOG`, `ExtendCommitTs`, `ExtendSUBTRANS` for `xid`.
    fn extend_for_xid(&self, xid: TransactionId) -> Result<()> {
        let c = &self.cluster;
        if xid.is_multiple_of(crate::clog::XACTS_PER_PAGE) || xid == FIRST_NORMAL_XID {
            // ExtendCLOG's CLOG_ZEROPAGE
            let mut r = Record::new(xlog::RM_CLOG_ID, 0x00, 0);
            r.main.u64((xid / crate::clog::XACTS_PER_PAGE) as u64);
            c.log(&r, false)?;
        }
        c.clog.extend(xid);
        if c.commit_ts.extend(xid) {
            // ExtendCommitTs's COMMIT_TS_ZEROPAGE
            let mut r = Record::new(xlog::RM_COMMIT_TS_ID, crate::commit_ts::ZEROPAGE, 0);
            r.main.u64((xid / crate::commit_ts::XACTS_PER_PAGE) as u64);
            c.log(&r, false)?;
        }
        c.subtrans.extend(xid);
        Ok(())
    }

    /// `TransactionIdIsCurrentTransactionId`: ours, the top transaction's
    /// or an open or committed subtransaction's (not an aborted one's).
    pub fn is_current(&self, xid: TransactionId) -> bool {
        let l = self.levels.borrow();
        l.iter()
            .any(|l| l.xid == Some(xid) || l.children.binary_search(&xid).is_ok())
    }

    /// Whether `xid` is the innermost level's own or one of its committed
    /// children's (`rd_createSubid == GetCurrentSubTransactionId()` once
    /// committed subtransactions' ids are folded into the parent).
    pub fn is_current_level(&self, xid: TransactionId) -> bool {
        let l = self.levels.borrow();
        l.last()
            .is_some_and(|l| l.xid == Some(xid) || l.children.binary_search(&xid).is_ok())
    }

    /// `LockAcquireExtended`'s fast-path test for a weak relation lock on
    /// a relation of this database: a backend keeps 16 fast-path slots per
    /// group of relations, and a lock wanting one when its group is full
    /// is counted in `pg_stat_lock.fastpath_exceeded`.
    // matches src/backend/storage/lmgr/lock.c LockAcquireExtended
    pub(crate) fn count_fastpath_exceeded(&self, tag: crate::lmgr::RelTag, mode: i32) {
        use std::sync::atomic::Ordering::Relaxed;
        const SLOTS_PER_GROUP: usize = 16;
        if tag.3 != 0 || tag.0 == 0 || mode > crate::lmgr::ROW_EXCLUSIVE {
            return;
        }
        let locks = &self.cluster.locks;
        let groups = match locks.fp_groups.load(Relaxed) {
            0 => 4,
            n => n as u64,
        };
        let group = |rel: Oid| (rel as u64 * 49157) & (groups - 1);
        let g = group(tag.1);
        // each relation holding a weak lock has a slot, until the group is full
        let mut rels: Vec<Oid> = (self.rel_locks.borrow().iter())
            .filter(|l| l.0.0 != 0 && l.0.3 == 0 && l.1 <= crate::lmgr::ROW_EXCLUSIVE)
            .filter(|l| group(l.0.1) == g)
            .map(|l| l.0.1)
            .collect();
        rels.sort_unstable();
        rels.dedup();
        if rels.len() >= SLOTS_PER_GROUP {
            locks.fastpath_exceeded.fetch_add(1, Relaxed);
        }
    }

    /// `pgstat_count_heap_insert/update/delete` of a catalog write
    /// (kind 0/1/2): queued for the session's pgstat.
    pub fn count_catalog_write(&self, rel: Oid, kind: u8) {
        self.catalog_wrote.set(true);
        let nest = self.nest_level() + 1;
        self.catalog_stats.borrow_mut().push((rel, kind, nest));
    }

    /// The queued catalog writes (see [`Transaction::count_catalog_write`]).
    pub fn take_catalog_stats(&self) -> Vec<(Oid, u8, usize)> {
        std::mem::take(&mut *self.catalog_stats.borrow_mut())
    }

    /// `CacheInvalidateHeapTupleInplace`: row `oid` of catalog `rel` was
    /// updated in place (queued for the session, [`Self::take_inplace`]).
    pub fn note_inplace(&self, rel: Oid, oid: Oid) {
        self.inplace.borrow_mut().push((rel, oid));
    }

    /// The rows noted by [`Self::note_inplace`] since the last call.
    pub fn take_inplace(&self) -> Vec<(Oid, Oid)> {
        std::mem::take(&mut *self.inplace.borrow_mut())
    }

    /// The WARNINGs queued since the last call (the xid and multixact
    /// wraparound warnings).
    pub fn take_notices(&self) -> Vec<PgError> {
        std::mem::take(&mut *self.notices.borrow_mut())
    }

    /// Whether [`Self::take_notices`] has anything.
    pub fn has_notices(&self) -> bool {
        !self.notices.borrow().is_empty()
    }

    /// Queue a WARNING for the session ([`Self::take_notices`]).
    pub fn notice(&self, e: PgError) {
        self.notices.borrow_mut().push(e);
    }

    /// `GetCurrentTransactionNestLevel` - 1: 0 at top level.
    pub fn nest_level(&self) -> usize {
        self.levels.borrow().len() - 1
    }

    /// `GetCurrentSubTransactionId`.
    pub fn subid(&self) -> SubTransactionId {
        self.levels.borrow().last().unwrap().subid
    }

    /// Whether work done in subtransaction `id` still stands: it is open,
    /// or committed into one that is (not rolled back).
    pub fn subid_live(&self, id: SubTransactionId) -> bool {
        let l = self.levels.borrow();
        l.iter()
            .any(|l| l.subid == id || l.child_subids.binary_search(&id).is_ok())
    }

    /// `StartSubTransaction` (SAVEPOINT, `BeginInternalSubTransaction`):
    /// no xid until it writes.
    pub fn begin_sub(&self) {
        let subid = self.last_subid.get() + 1;
        self.last_subid.set(subid);
        self.levels.borrow_mut().push(Level {
            subid,
            ..Level::default()
        });
    }

    /// `CommitSubTransaction` (RELEASE): its xids and pending file
    /// deletions become the parent's (`AtSubCommit_childXids`,
    /// `AtSubCommit_smgr`). Nothing goes to `pg_xact` until the top
    /// transaction ends.
    pub fn commit_sub(&self) {
        let depth = self.nest_level();
        if depth == 0 {
            return;
        }
        // An unlogged check pending is moot: the relation is logged.
        let _ = self.log_pending_create();
        let mut l = self.levels.borrow_mut();
        let sub = l.pop().unwrap();
        let parent = l.last_mut().unwrap();
        parent.children.extend(sub.xid);
        parent.children.extend(sub.children);
        parent.child_subids.push(sub.subid);
        parent.child_subids.extend(sub.child_subids);
        for p in self.pending_deletes.borrow_mut().iter_mut() {
            if p.2 == depth {
                p.2 = depth - 1;
            }
        }
        self.locks_to_parent(depth);
    }

    /// `AbortSubTransaction` + `CleanupSubTransaction` (ROLLBACK TO, an
    /// error in an exception block): its xids are aborted in `pg_xact`
    /// right away (`RecordTransactionAbort(true)`) and leave the proc
    /// array (`XidCacheRemoveRunningXids`); its new files go.
    pub fn abort_sub(&self) -> Result<()> {
        let depth = self.nest_level();
        if depth == 0 {
            return Ok(());
        }
        let _ = self.log_pending_create();
        let sub = self.levels.borrow_mut().pop().unwrap();
        let c = &self.cluster;
        let mut r = Ok(());
        if let Some(x) = sub.xid {
            let mut xids = vec![x];
            xids.extend(&sub.children);
            let rels = self.pending_rels(false, depth);
            r = c
                .log(
                    &end_record(false, x, &sub.children, &rels, None, self.ae_locks.get()),
                    false,
                )
                .and_then(|_| c.clog.set_tree(&c.smgr, &xids, XidStatus::Aborted));
            let top = self.top_xid_if_any();
            let mut st = c.transam.write();
            if let Some(proc) = st.running.iter_mut().find(|p| Some(p.xid) == top) {
                proc.subxids.retain(|s| !xids.contains(s));
            }
            drop(st);
            c.transam.notify_ended(Some(&xids));
        }
        let mut mine = Vec::new();
        self.pending_deletes.borrow_mut().retain(|p| {
            if p.2 == depth {
                mine.push(*p);
            }
            p.2 != depth
        });
        self.release_locks(depth);
        for (p, at_commit, _) in mine {
            if !at_commit {
                self.do_pending(p)?;
            }
        }
        r
    }

    /// How far the transaction has written ([`crate::lmgr::WriteMark`]).
    pub(crate) fn write_mark(&self) -> crate::lmgr::WriteMark {
        (
            self.cid.get(),
            self.writes.get(),
            self.nest_level(),
            self.pending_deletes.borrow().len(),
        )
    }

    /// `GetCurrentCommandId(used)`: `used` = this command writes.
    pub fn command_id(&self, used: bool) -> CommandId {
        if used {
            self.cid_used.set(true);
        }
        self.cid.get()
    }

    /// `CommandCounterIncrement`: make this command's changes visible to
    /// the next one (only if it changed anything).
    pub fn command_counter_increment(&self) -> Result<()> {
        if !self.cid_used.get() {
            return Ok(());
        }
        let next = self.cid.get() + 1;
        if next == INVALID_COMMAND_ID {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "cannot have more than 2^32-2 commands in a transaction"
            ));
        }
        self.cid.set(next);
        self.cid_used.set(false);
        Ok(())
    }

    /// `SnapshotResetXmin` once no snapshot is left: until its next one,
    /// the transaction holds back no horizon and no WaitForOlderSnapshots.
    pub fn reset_xmin(&self) {
        if let Some(s) = self.xmin_slot.get() {
            s.clear();
        }
    }

    /// Our xmin slot (claimed on first use, freed when dropped).
    fn xmin_slot(&self) -> &XminSlot {
        (self.xmin_slot).get_or_init(|| {
            (self.cluster.transam).claim(self.lock_owner, &self.cluster.io.xmin_hint)
        })
    }

    /// vacuum.c `vacuum_rel`'s `PROC_IN_VACUUM` (and, `wraparound`,
    /// `PROC_VACUUM_FOR_WRAPAROUND`) for lazy VACUUM, until the
    /// transaction ends: other vacuums and pruning ignore its xmin.
    pub fn set_in_vacuum(&self, wraparound: bool) {
        (self.xmin_slot().vacuum).store(1 + wraparound as u8, SeqCst);
    }

    /// `GetSnapshotData` (`GetTransactionSnapshot` / `GetLatestSnapshot`):
    /// the caller decides when to take a new one.
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot_data(true)
    }

    /// `RestoreTransactionSnapshot`: take `s` as the transaction's
    /// snapshot, our xmin held at its xmin.
    pub fn import_snapshot(&self, s: &Snapshot) {
        let _st = self.cluster.transam.read();
        self.install_xmin(s.xmin);
    }

    /// Our xmin is `xmin` from now on (call with the transaction state
    /// locked); returns its serial.
    fn install_xmin(&self, xmin: TransactionId) -> u64 {
        let c = &self.cluster;
        c.transam.publish(c, self.xmin_slot(), xmin, self.db.get())
    }

    /// `ImportSnapshot`'s `ProcArrayInstallImportedXmin` +
    /// `RestoreTransactionSnapshot`: take `s` as our snapshot if the
    /// exporting transaction `src` ([`Transaction::export_vxid`]) still
    /// runs in our database with an xmin that covers `s`'s; atomically, so
    /// the horizon never goes back. `false`: the source is gone.
    // matches src/backend/storage/ipc/procarray.c ProcArrayInstallImportedXmin
    pub fn import_snapshot_from(&self, s: &Snapshot, src: (u64, u64)) -> bool {
        // exclusive, so no horizon is computed between seeing the
        // source's xmin and holding ours (the source may let go any time)
        self.xmin_slot();
        let _st = self.cluster.transam.write();
        let db = self.db.get();
        let ok = self.cluster.transam.held().any(|e| {
            (e.owner, e.serial) == src
                && e.vacuum == 0
                && e.db == db
                && e.xmin >= FIRST_NORMAL_XID
                && !xid_precedes(s.xmin, e.xmin)
        });
        if ok {
            self.install_xmin(s.xmin);
        }
        ok
    }

    /// `ExportSnapshot`: this transaction's virtual xid as (lock owner,
    /// serial of its xmin), its xmin held until it ends (registered at
    /// `xmin` if it holds none). The caller must not reset the xmin later.
    pub fn export_vxid(&self, xmin: TransactionId) -> (u64, u64) {
        let _st = self.cluster.transam.read();
        let serial = match self.xmin_slot().held() {
            Some(e) => e.serial,
            None => self.install_xmin(xmin),
        };
        (self.lock_owner, serial)
    }

    /// `xactGetCommittedChildren` of the top transaction.
    pub fn committed_children(&self) -> Vec<TransactionId> {
        self.levels.borrow()[0].children.clone()
    }

    /// A snapshot that doesn't set our xmin: for the utility statements
    /// stock runs without one (pquery.c `PlannedStmtRequiresSnapshot`:
    /// LOCK, SET CONSTRAINTS, ...), which read no table data with it.
    pub fn unregistered_snapshot(&self) -> Snapshot {
        self.snapshot_data(false)
    }

    fn snapshot_data(&self, register: bool) -> Snapshot {
        let own = self.top_xid_if_any();
        let reg = register.then(|| (self.xmin_slot(), self.db.get()));
        Snapshot {
            curcid: self.cid.get(),
            ..self.cluster.snapshot_for(own, reg)
        }
    }

    /// `GetComboCommandId`.
    pub(crate) fn combo_cid(&self, cmin: CommandId, cmax: CommandId) -> CommandId {
        let mut c = self.combos.borrow_mut();
        if let Some(&id) = c.1.get(&(cmin, cmax)) {
            return id;
        }
        let id = c.0.len() as CommandId;
        c.0.push((cmin, cmax));
        c.1.insert((cmin, cmax), id);
        id
    }

    /// `GetRealCmin` / `GetRealCmax` of a combo cid.
    pub(crate) fn combo_parts(&self, combo: CommandId) -> (CommandId, CommandId) {
        self.combos
            .borrow()
            .0
            .get(combo as usize)
            .copied()
            .unwrap_or((INVALID_COMMAND_ID, INVALID_COMMAND_ID))
    }

    /// Sequential scan with this snapshot (`table_beginscan`).
    pub fn scan(&self, rel: RelFileLocator, snapshot: &Snapshot) -> Result<HeapScan<'_>> {
        HeapScan::new(&self.cluster, rel, Vis::Mvcc(self, snapshot.clone()))
    }

    /// `heap_fetch`: the tuple at `tid` if visible to `snapshot`; a
    /// serializable transaction takes its SIREAD lock and checks for a
    /// conflict out ([`crate::predicate`]).
    pub fn fetch(
        &self,
        rel: RelFileLocator,
        tid: heap::Tid,
        snapshot: &Snapshot,
    ) -> Result<Option<heap::HeapTuple>> {
        let Some(t) = crate::heapam::read_tuple(&self.cluster, rel, tid)? else {
            return Ok(None);
        };
        let valid = heap::satisfies_mvcc(&t, snapshot, self)?;
        if valid {
            self.lock_and_recheck(rel, &t)?;
        }
        crate::predicate::check_conflict_out(self, valid, &t)?;
        Ok(valid.then_some(t))
    }

    /// `PredicateLockTID` on visible tuple `t`. Stock holds the buffer
    /// lock from reading the tuple to taking the lock; here a writer may
    /// have checked for SIREAD locks in between, so the tuple is read
    /// again for its xmax (a writer's conflict-in check and change happen
    /// with the pages locked, so this read sees the change).
    fn lock_and_recheck(&self, rel: RelFileLocator, t: &heap::HeapTuple) -> Result<()> {
        if !self.is_serializable() {
            return Ok(());
        }
        crate::predicate::lock_tuple(self, t);
        match crate::heapam::read_tuple(&self.cluster, rel, t.tid)? {
            Some(again) if again.xmin == t.xmin => {
                crate::predicate::check_conflict_out(self, true, &again)
            }
            _ => Ok(()),
        }
    }

    /// `heap_hot_search_buffer`: the member of the HOT chain an index
    /// entry `tid` points at that is visible to `snapshot` (with SSI as
    /// [`Transaction::fetch`]).
    pub fn fetch_hot(
        &self,
        f: &crate::heapam::IndexFetch,
        tid: heap::Tid,
        snapshot: &Snapshot,
    ) -> Result<Option<heap::HeapTuple>> {
        let rel = f.rel();
        let t = f.hot_search(tid, |t| {
            let valid = heap::satisfies_mvcc(t, snapshot, self)?;
            crate::predicate::check_conflict_out(self, valid, t)?;
            Ok(valid)
        })?;
        if let Some(t) = &t {
            self.lock_and_recheck(rel, t)?;
        }
        Ok(t)
    }

    /// [`Self::fetch_hot`] made into `make(tuple)` and the tuple's tid.
    /// Outside SSI the common case (the entry's tuple, hinted, no TOAST
    /// pointers) is read in place under the pin, as
    /// `heapam_index_fetch_tuple` stores the buffer's tuple in the slot
    /// (`make` then runs under the frame's share lock: it must not touch
    /// the buffer pool); otherwise the tuple is copied out first.
    pub fn fetch_hot_with<R>(
        &self,
        f: &crate::heapam::IndexFetch,
        tid: heap::Tid,
        snapshot: &Snapshot,
        mut make: impl FnMut(&heap::HeapTuple<&[u8]>) -> Result<R>,
    ) -> Result<Option<(R, heap::Tid)>> {
        if !self.is_serializable() {
            let visible =
                |t: &heap::HeapTuple<&[u8]>| heap::satisfies_mvcc_no_hints(t, snapshot, self);
            if let Some(r) = f.hot_search_in_place(tid, snapshot, visible, &mut make) {
                return Ok(r?.map(|r| (r, tid)));
            }
        }
        let Some(t) = self.fetch_hot(f, tid, snapshot)? else {
            return Ok(None);
        };
        Ok(Some((make(&t.view())?, t.tid)))
    }

    /// `heap_hot_search_buffer`'s `all_dead` for an index entry pointing
    /// at `tid` (none of whose HOT chain is visible): every member of the
    /// chain is dead to every transaction (`HeapTupleIsSurelyDead`), or
    /// pruned away, so the entry can be killed.
    pub fn surely_dead(&self, rel: RelFileLocator, tid: heap::Tid) -> Result<bool> {
        // HeapTupleIsSurelyDead with GlobalVisTestFor(rel)
        let oldest = (self.cluster).removable_horizon(rel, self.top_xid_if_any().unwrap_or(0));
        let c = &self.cluster;
        let not_dead = |t: &heap::HeapTuple| {
            Ok(heap::satisfies_vacuum(t, c, oldest)? != heap::VacStatus::Dead)
        };
        Ok(crate::heapam::hot_search(c, rel, tid, not_dead)?.is_none())
    }

    /// Create a relation's main fork, removed again if we abort
    /// (`RelationCreateStorage`).
    pub fn create_storage(&self, rel: RelFileLocator) -> Result<()> {
        self.log_pending_create()?;
        self.cluster.smgr.create(&rel, crate::Fork::Main)?;
        self.pending_deletes
            .borrow_mut()
            .push((Pending::Rel(rel), false, self.nest_level()));
        if rel.backend.is_none() {
            self.unlogged_check.set(Some(rel));
        }
        Ok(())
    }

    /// `log_smgrcreate` for the main fork `create_storage` made, now that
    /// we know it is not unlogged.
    fn log_pending_create(&self) -> Result<()> {
        match self.unlogged_check.take() {
            Some(rel) => self.log_smgrcreate(rel, crate::Fork::Main),
            None => Ok(()),
        }
    }

    /// `log_smgrcreate`: `XLOG_SMGR_CREATE`.
    fn log_smgrcreate(&self, rel: RelFileLocator, fork: crate::Fork) -> Result<()> {
        let mut r = Record::new(
            xlog::RM_SMGR_ID,
            0x10 | xlog::XLR_SPECIAL_REL_UPDATE,
            self.xid_if_any().unwrap_or(0),
        );
        r.main.locator(&rel).u32(fork as u32);
        self.cluster.log(&r, false).map(drop)
    }

    /// The relations whose files go if the transaction ends this way, from
    /// nest level `depth` down (`smgrGetPendingDeletes`; temp ones aren't
    /// logged).
    fn pending_rels(&self, commit: bool, depth: usize) -> Vec<RelFileLocator> {
        (self.pending_deletes.borrow().iter())
            .filter_map(|(p, at_commit, d)| match p {
                Pending::Rel(r) if *at_commit == commit && *d >= depth && r.backend.is_none() => {
                    Some(*r)
                }
                _ => None,
            })
            .collect()
    }

    /// Whether any open (sub)transaction made the relation's current files
    /// (`rd_createSubid` or `rd_firstRelfilelocatorSubid` set): COPY then
    /// skips the FSM.
    pub fn storage_made_in_xact(&self, rel: RelFileLocator) -> bool {
        (self.pending_deletes.borrow().iter())
            .any(|(p, at_commit, _)| !at_commit && matches!(p, Pending::Rel(r) if *r == rel))
    }

    /// Whether this (sub)transaction, or a committed child of it, made the
    /// relation's current files (`rd_createSubid` or
    /// `rd_newRelfilelocatorSubid` equal to the current subtransaction):
    /// COPY FREEZE's test.
    pub fn storage_made_here(&self, rel: RelFileLocator) -> bool {
        let depth = self.nest_level();
        self.pending_deletes
            .borrow()
            .iter()
            .any(|(p, at_commit, d)| {
                !at_commit && *d == depth && matches!(p, Pending::Rel(r) if *r == rel)
            })
    }

    /// Copy every block of `src` to `dst`, whose main fork exists
    /// (`RelationCopyStorage`).
    pub fn copy_storage(&self, src: RelFileLocator, dst: RelFileLocator) -> Result<()> {
        self.log_pending_create()?;
        let c = &self.cluster;
        c.buffers
            .write(&c.io)
            .copy_rel(&c.smgr, c.checksums(), src, dst)
    }

    /// Create the init fork of an unlogged relation (`smgrcreate(...,
    /// INIT_FORKNUM)`); it goes with the relation's other files.
    pub fn create_init_fork(&self, rel: RelFileLocator) -> Result<()> {
        if self.unlogged_check.get() == Some(rel) {
            self.unlogged_check.set(None);
        }
        self.cluster.smgr.create(&rel, crate::Fork::Init)?;
        self.log_smgrcreate(rel, crate::Fork::Init)
    }

    /// Empty a relation right away, whatever happens to the transaction
    /// (`heap_truncate_one_rel`: only for relations this transaction
    /// created, or ON COMMIT DELETE ROWS).
    pub fn truncate_storage(&self, rel: RelFileLocator) -> Result<()> {
        self.log_pending_create()?;
        let c = &self.cluster;
        let mut pool = c.buffers.write(&c.io);
        if pool.needs_wal(&c.smgr, rel, crate::Fork::Main) {
            // RelationTruncate: xl_smgr_truncate {blkno, rlocator, flags},
            // flushed before the files shrink.
            let mut r = Record::new(
                xlog::RM_SMGR_ID,
                0x20 | xlog::XLR_SPECIAL_REL_UPDATE,
                self.xid_if_any().unwrap_or(0),
            );
            r.main.u32(0).locator(&rel).u32(7); // SMGR_TRUNCATE_ALL
            c.log(&r, true)?;
        }
        pool.truncate(&c.smgr, rel)
    }

    /// Remove a relation's files when we commit (`RelationDropStorage`).
    pub fn drop_storage(&self, rel: RelFileLocator) {
        self.pending_deletes
            .borrow_mut()
            .push((Pending::Rel(rel), true, self.nest_level()));
    }

    /// Remove a relation's files now (`RelationSetNewRelfilenumber` in
    /// binary upgrade mode, where the new relfilenumber may be the old one;
    /// a failed pg_upgrade remakes the cluster anyway).
    pub fn drop_storage_now(&self, rel: RelFileLocator) -> Result<()> {
        self.cluster.drop_rel_files(rel, false)
    }

    /// `RelationPreserveStorage`: keep a file a drop of this transaction
    /// would remove at commit (ALTER TYPE gives a dropped index's file to
    /// its re-made index).
    pub fn preserve_storage(&self, rel: RelFileLocator) {
        self.pending_deletes
            .borrow_mut()
            .retain(|(p, at_commit, _)| !(*at_commit && matches!(p, Pending::Rel(r) if *r == rel)));
    }

    /// `RelationMapUpdateMap`: mapped relation `relid` of `db` (`None`:
    /// shared) gets file `node`, for us right away
    /// ([`Cluster::pending_relmap`]), for everyone when we commit.
    pub fn relmap_update(&self, db: Option<Db>, relid: Oid, node: Oid) -> Result<()> {
        if self.nest_level() > 0 {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cannot change relation mapping within subtransaction"
            ));
        }
        let xid = self.xid()?;
        let e = crate::relmap::Pending {
            xid,
            db,
            relid,
            node,
        };
        self.cluster.add_pending_relmap(e);
        Ok(())
    }

    /// `AtEOXact_RelationMap` at commit: write the changed maps, then keep
    /// their new files whatever happens next (`RelationPreserveStorage`).
    // A crash between the map write and the commit record leaves the
    // maps pointing at the new files: their rows keep their xmins
    // (rewriteheap), so the catalogs read as before the rewrite.
    fn write_relmaps(&self, xid: TransactionId) -> Result<()> {
        let mine = self.cluster.take_pending_relmap(xid);
        let mut dbs: Vec<Option<Db>> = Vec::new();
        for e in &mine {
            if !dbs.contains(&e.db) {
                dbs.push(e.db);
            }
        }
        for db in dbs {
            let ups: Vec<(Oid, Oid)> = (mine.iter())
                .filter(|e| e.db == db)
                .map(|e| (e.relid, e.node))
                .collect();
            self.cluster.write_relmap(xid, db, &ups)?;
        }
        self.pending_deletes
            .borrow_mut()
            .retain(|(p, at_commit, _)| {
                *at_commit
                    || !matches!(p, Pending::Rel(r)
                    if mine.iter().any(|e| e.node == r.rel && e.db.map_or(0, |d| d.oid) == r.db))
            });
        Ok(())
    }

    /// CREATE DATABASE's copy (file-copy strategy): `dst`'s directory gets
    /// `src`'s files, its dirty pages written first (`PoolGuard::flush_db`);
    /// removed again if we abort. Only the default tablespace: a database
    /// with relations in other tablespaces isn't copied whole.
    // ponytail: no pg_tblspc walk (remove_dbtablespaces/CreateDatabaseUsingFileCopy
    // loop over pg_tablespace); add with CREATE TABLESPACE.
    pub fn create_database_dir(&self, src: Db, dst: Db) -> Result<()> {
        let c = &self.cluster;
        let from = crate::smgr::db_path(src.tablespace, src.oid);
        let to = crate::smgr::db_path(dst.tablespace, dst.oid);
        // Registered first: a half-done copy goes too.
        self.pending_deletes
            .borrow_mut()
            .push((Pending::Db(dst), false, self.nest_level()));
        // Hold the pool so nobody changes src's pages mid-copy (stock has
        // no connection to src instead: CountOtherDBBackends + its lock).
        let mut pool = c.buffers.lock(&c.io);
        pool.flush_db(&c.smgr, src)?;
        c.smgr.copy_dir(&from, &to)?;
        // XLOG_DBASE_CREATE_FILE_COPY: replay copies src as it is then,
        // which is what we copied.
        let mut r = Record::new(
            xlog::RM_DBASE_ID,
            xlog::XLR_SPECIAL_REL_UPDATE,
            self.xid_if_any().unwrap_or(0),
        );
        r.main
            .u32(dst.oid)
            .u32(dst.tablespace)
            .u32(src.oid)
            .u32(src.tablespace);
        c.log(&r, true)?;
        // The fsyncs take long and need no pool: every session's next page
        // read waits on it (P1-140). Replay redoes the copy if we crash first.
        drop(pool);
        c.smgr.sync_dir(&to)
    }

    /// tablespace.c's `XLOG_TBLSPC_CREATE` (with the `location`) or,
    /// with `None`, `XLOG_TBLSPC_DROP`: the directories made or removed.
    pub fn log_tablespace(&self, oid: Oid, location: Option<&str>) -> Result<()> {
        use crate::xlogrecovery::{XLOG_TBLSPC_CREATE, XLOG_TBLSPC_DROP};
        let op = if location.is_some() {
            XLOG_TBLSPC_CREATE
        } else {
            XLOG_TBLSPC_DROP
        };
        let mut r = Record::new(xlog::RM_TBLSPC_ID, op, self.xid_if_any().unwrap_or(0));
        r.main.u32(oid);
        if let Some(l) = location {
            r.main.extend_from_slice(l.as_bytes());
            r.main.push(0);
        }
        self.cluster.log(&r, false).map(|_| ())
    }

    /// DROP DATABASE: remove the directory and forget its pages when we
    /// commit.
    pub fn drop_database_dir(&self, db: Db) {
        self.pending_deletes
            .borrow_mut()
            .push((Pending::Db(db), true, self.nest_level()));
    }

    /// `smgrDoPendingDeletes` for one entry.
    fn do_pending(&self, p: Pending) -> Result<()> {
        let c = &self.cluster;
        match p {
            // md.c mdunlinkfork: no tombstone in binary upgrade mode
            Pending::Rel(rel) => c.drop_rel_files(rel, self.binary_upgrade().is_none())?,
            Pending::Db(db) => {
                // XLOG_DBASE_DROP (remove_dbtablespaces), flushed first.
                let mut r = Record::new(
                    xlog::RM_DBASE_ID,
                    0x20 | xlog::XLR_SPECIAL_REL_UPDATE,
                    self.xid_if_any().unwrap_or(0),
                );
                r.main.u32(db.oid).u32(1).u32(db.tablespace);
                c.log(&r, true)?;
                c.buffers.write(&c.io).forget_db(db);
                c.forget_dropped_db(db.oid);
                let path = crate::smgr::db_path(db.tablespace, db.oid);
                let removed = c.smgr.remove_dir(&path);
                c.smgr.forget_tombstones(db.oid, db.tablespace);
                if removed.is_err() {
                    // remove_dbtablespaces: a WARNING, the commit stands.
                    // ponytail: goes to the server log, not to the client.
                    let w = errors::report!(
                        Warning,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "some useless files may be left behind in old database directory \"%s\"",
                        path
                    );
                    eprintln!("{w}");
                }
            }
        }
        Ok(())
    }

    /// The end of the top transaction; subtransactions still open end
    /// with it. Its relation locks go last (`ProcReleaseLocks` after
    /// `ProcArrayEndTransaction`), so a waiter sees what it waited for.
    fn finish(&self, commit: bool) -> Result<()> {
        // PreCommit_CheckForSerializationFailure: a failure rolls back.
        if commit && let Err(e) = crate::predicate::pre_commit(self) {
            let ending = self.finish_xact(false);
            let _ = self.end(ending);
            return Err(e);
        }
        let ending = self.finish_xact(commit);
        if let Some(slot) = self.held.borrow_mut().as_mut() {
            *slot = Some(ending);
            return Ok(());
        }
        self.end(ending)
    }

    /// The end after the outcome is recorded: out of the running set
    /// (`ProcArrayEndTransaction`), files dropped, locks released.
    fn end(&self, e: Ending) -> Result<()> {
        let r = (|| {
            if let Some((top, xids)) = &e.xids {
                self.cluster.proc_array_end(*top, xids);
            }
            e.r?;
            for (p, at_commit, _) in self.pending_deletes.take() {
                if at_commit == e.commit {
                    self.do_pending(p)?;
                }
            }
            Ok(())
        })();
        crate::predicate::release(self, e.commit && r.is_ok());
        self.release_locks(0);
        r
    }

    /// The outcome recorded (and a commit flushed and replicated as
    /// configured); [`Transaction::end`] does the rest.
    fn finish_xact(&self, commit: bool) -> Ending {
        let mut ending = Ending {
            commit,
            xids: None,
            r: Ok(()),
        };
        self.done.set(true);
        let c = &self.cluster;
        self.reset_xmin();
        let mut pending = self.log_pending_create();
        if let Some(top) = self.top_xid_if_any() {
            if commit && pending.is_ok() {
                pending = self.write_relmaps(top);
            } else {
                c.take_pending_relmap(top);
            }
        }
        let rels = self.pending_rels(commit, 0);
        let levels = self.levels.take();
        if let Some(top) = levels[0].xid {
            let status = if commit {
                XidStatus::Committed
            } else {
                XidStatus::Aborted
            };
            let xids: Vec<TransactionId> = levels
                .iter()
                .flat_map(|l| l.xid.into_iter().chain(l.children.iter().copied()))
                .collect();
            // Record the outcome before leaving the running set, as
            // `RecordTransactionCommit` precedes `ProcArrayEndTransaction`;
            // a synchronous commit is flushed first. Deleting files or
            // changing shared catalogs (CREATE/DROP DATABASE, tablespaces:
            // `ForceSyncCommit`) always is.
            let delay =
                commit.then(|| (c.delay_checkpoint.read()).unwrap_or_else(|e| e.into_inner()));
            if commit && pending.is_ok() {
                pending = crate::injection_point!(c, "commit-before-record");
            }
            // DELAY_CHKPT_IN_COMMIT before the commit timestamp (the
            // record's) is taken, until it is in WAL and pg_commit_ts
            if commit {
                c.set_in_commit(top, true);
            }
            let wait = self.commit_wait.get();
            let sync = wait.sync
                || !rels.is_empty()
                || !self.pending_deletes.borrow().is_empty()
                || self.shared_catalogs.get();
            let mut rec = end_record(commit, top, &xids[1..], &rels, None, self.ae_locks.get());
            if c.slots.logical_info_active() && self.db.get() != 0 {
                add_dbinfo(&mut rec, self.db.get());
            }
            let origin = self.origin.get();
            if origin.0 != 0 {
                add_origin(&mut rec, origin);
            }
            let mut commit_end = 0;
            let r = pending
                .and_then(|_| c.log_commit(&rec, commit.then_some((sync, wait))))
                .and_then(|end| {
                    commit_end = end;
                    if commit {
                        let ts = if origin.0 != 0 && origin.2 != 0 {
                            origin.2
                        } else {
                            xact_time(&rec)
                        };
                        c.commit_ts.set_tree(&c.smgr, &xids, ts, origin.0);
                    }
                    if origin.0 != 0 {
                        // replorigin_session_advance
                        c.origins.advance(origin.0, origin.1, end, false);
                    }
                    // matches xact.c RecordTransactionCommit
                    // (TransactionIdAsyncCommitTree)
                    let lsn = if commit && !sync { end } else { 0 };
                    if commit {
                        // the commit record is on disk, not in pg_xact yet
                        crate::injection_point!(self, "commit-before-clog-update")?;
                    }
                    c.clog.set_tree_lsn(&c.smgr, &xids, status, lsn)?;
                    if !commit {
                        // aborted in pg_xact, still running in the ProcArray
                        crate::injection_point!(self, "transaction-abort-after-clog")?;
                    }
                    Ok(())
                });
            if commit {
                c.set_in_commit(top, false);
            }
            drop(delay);
            // xact.c RecordTransactionCommit's SyncRepWaitForLSN: still
            // running for everyone else until the standbys have it
            if commit
                && r.is_ok()
                && let Some(mode) = wait.remote
            {
                self.sync_rep_wait(commit_end, mode);
            }
            ending.xids = Some((top, xids));
            ending.r = r;
        }
        // matches xact.c RecordTransactionCommit: a commit without an xid
        // flushes nothing; what it logged (pruning, hint FPIs, in-place
        // updates) is the WAL writer's within wal_writer_delay
        ending
    }

    /// A procedure's COMMIT or ROLLBACK (`SPI_commit`/`SPI_rollback`): end
    /// the transaction and start the next one in place, so borrowers of
    /// this object carry on in the new transaction.
    pub fn restart(&self, commit: bool, start_time: i64) -> Result<()> {
        let r = self.finish(commit);
        self.shared_catalogs.set(false);
        self.launcher_wakeup.set(false);
        *self.levels.borrow_mut() = vec![Level {
            subid: 1,
            ..Level::default()
        }];
        self.last_subid.set(1);
        self.cid.set(FIRST_COMMAND_ID);
        self.cid_used.set(false);
        self.oldest_member.set(None);
        *self.combos.borrow_mut() = Combos::default();
        self.done.set(false);
        self.start_time.set(start_time);
        // what the statement did is committed: a later lock wait can't
        // start it over
        self.retry_mark.set(None);
        r
    }

    /// `ApplyLauncherWakeupAtCommit`: whoever commits this transaction
    /// wakes the logical replication launcher once the commit is
    /// published ([`Transaction::take_launcher_wakeup`]).
    pub fn launcher_wakeup_at_commit(&self) {
        self.launcher_wakeup.set(true);
    }

    /// Whether [`Self::launcher_wakeup_at_commit`] was asked (and reset).
    pub fn take_launcher_wakeup(&self) -> bool {
        self.launcher_wakeup.replace(false)
    }

    /// This transaction changes shared catalogs.
    pub fn note_shared_catalogs(&self) {
        self.shared_catalogs.set(true);
    }

    /// Whether [`Self::note_shared_catalogs`] was called (a rolled back
    /// subtransaction's too, which only costs a needless reread).
    pub fn shared_catalogs_changed(&self) -> bool {
        self.shared_catalogs.get()
    }

    /// `SyncRepWaitForLSN(lsn)` after our commit record: a cancel or
    /// termination ends the wait with stock's WARNING (the commit stands).
    // matches src/backend/replication/syncrep.c SyncRepWaitForLSN
    pub fn sync_rep_wait(&self, lsn: xlog::Lsn, mode: u8) {
        use crate::syncrep::Waited;
        // unlocked, as stock reads sync_standbys_status: none defined, no
        // wait
        if !self.cluster.syncrep.defined() {
            return;
        }
        let (interrupted, notice) = {
            let w = self.lock_wait.borrow();
            (w.sync_rep_interrupt.clone(), w.notice.clone())
        };
        let check = || interrupted.as_ref().and_then(|f| f());
        let w = self.cluster.io.wait.start(crate::wait_event::SYNC_REP);
        let waited = self.cluster.syncrep.wait(lsn, mode, &check);
        drop(w);
        let warning = match waited {
            Waited::Done => return,
            Waited::Canceled => errors::report!(
                Warning,
                sqlstate::WARNING,
                "canceling wait for synchronous replication due to user request"
            ),
            Waited::Terminated => errors::report!(
                Warning,
                sqlstate::ADMIN_SHUTDOWN,
                "canceling the wait for synchronous replication and terminating connection due to administrator command"
            ),
        };
        let warning = warning.detail(
            "The transaction has already committed locally, but might not have been replicated to the standby.",
            vec![],
        );
        match notice {
            Some(f) => f(warning),
            None => self.notice(warning),
        }
    }

    /// `CommitTransaction`: durable once this returns (WAL flushed).
    pub fn commit(self) -> Result<()> {
        self.finish(true)
    }

    /// [`Self::commit`] for a caller that still holds `&self`.
    pub fn commit_ref(&self) -> Result<()> {
        self.finish(true)
    }

    /// `AbortTransaction`: our tuples become dead, our new files go.
    pub fn abort(self) -> Result<()> {
        self.finish(false)
    }

    /// `PrepareTransaction`'s storage part (open subtransactions must be
    /// committed first): the transaction is logged as prepared under
    /// `gid` (`owner`: the user, `db`: its database) and flushed; its xid
    /// keeps running and its locks stay held, by a dummy owner, until
    /// [`Cluster::finish_prepared`]. On error it is rolled back.
    pub fn prepare(self, args: crate::twophase::PrepareArgs<'_>) -> Result<()> {
        let crate::twophase::PrepareArgs {
            gid,
            owner,
            db,
            catalog_changes,
            rel_oid,
            tabstats,
            commit_stats,
            abort_stats,
        } = args;
        let c = self.cluster.clone();
        // a failed PREPARE's abort doesn't move the origin: the remote
        // transaction comes again (start_apply's replorigin_xact_clear)
        let fail = |e| {
            self.origin.set((0, 0, 0));
            let _ = self.finish(false);
            Err(e)
        };
        if let Err(e) = crate::predicate::pre_commit(&self) {
            return fail(e);
        }
        let mut prepared_end = 0;
        let r = c.prepare_with(gid, catalog_changes, || {
            let top = self.top_xid()?;
            // matches src/backend/utils/cache/relmapper.c AtPrepare_RelationMap
            let relmap = (c.relmap_pending.lock().unwrap_or_else(|e| e.into_inner()))
                .iter()
                .any(|e| e.xid == top);
            if relmap {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot PREPARE a transaction that modified relation mapping"
                ));
            }
            // matches src/backend/storage/lmgr/lock.c CheckForSessionAndXactLocks
            let tags: Vec<crate::lmgr::RelTag> = (self.rel_locks.borrow().iter())
                .map(|l| l.0)
                .collect();
            if c.locks.session_also_holds(self.lock_owner, &tags) {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot PREPARE while holding both session-level and transaction-level locks on the same object"
                ));
            }
            self.log_pending_create()?;
            let levels = self.levels.borrow();
            let subxids: Vec<TransactionId> = (levels.iter())
                .flat_map(|l| l.xid.into_iter().chain(l.children.iter().copied()))
                .filter(|&x| x != top)
                .collect();
            drop(levels);
            let mut locks: Vec<(crate::lmgr::RelTag, i32)> = Vec::new();
            for l in self.rel_locks.borrow().iter() {
                // Stock's catalog code releases its weak catalog locks at
                // table_close; ours are held to the end, but a prepared
                // transaction keeps (and records) none, like stock's.
                // ponytail: an explicit LOCK TABLE of a catalog in these
                // modes is dropped too.
                let catalog = l.0.3 == 0 && l.0.1 < 10000 && l.1 <= crate::lmgr::ROW_EXCLUSIVE;
                if !catalog && !locks.contains(&(l.0, l.1)) {
                    locks.push((l.0, l.1));
                }
            }
            let pred = crate::predicate::at_prepare(&self, rel_oid);
            let info = crate::twophase::PreparedXact {
                xid: top,
                gid: gid.into(),
                prepared_at: xlog::timestamp_now(),
                owner,
                db,
            };
            let state = crate::twophase::State {
                xid: top,
                db,
                prepared_at: info.prepared_at,
                owner,
                gid: gid.into(),
                subxids: subxids.clone(),
                commit_rels: self.pending_rels(true, 0),
                abort_rels: self.pending_rels(false, 0),
                locks: locks.clone(),
                // AtPrepare_MultiXact
                oldest_member: self.oldest_member.get(),
                pred_xact: pred.as_ref().map(|p| p.0),
                pred_locks: pred.map(|p| p.1).unwrap_or_default(),
                commit_stats,
                abort_stats,
                tabstats,
            }
            .build();
            // StartPrepare: the replication origin's position and time
            let origin = self.origin.get();
            let mut state = state;
            if origin.0 != 0 {
                state[56..64].copy_from_slice(&origin.1.to_le_bytes());
                state[64..72].copy_from_slice(&origin.2.to_le_bytes());
            }
            // EndPrepare: XLOG_XACT_PREPARE, flushed.
            let mut rec = Record::new(xlog::RM_XACT_ID, 0x10, top);
            rec.main = state.clone();
            rec.origin = origin.0;
            let end = c.log(&rec, true)?;
            prepared_end = end;
            if origin.0 != 0 {
                // replorigin_session_advance
                c.origins.advance(origin.0, origin.1, end, false);
            }
            // MarkAsPrepared + PostPrepare_Locks: the dummy owner runs the
            // xid and holds the locks.
            let dummy = c.locks.new_owner();
            let fast = self.fast_slot.get().map(|s| &**s);
            c.locks.transfer(self.lock_owner, fast, dummy, &locks);
            let mut st = c.transam.write();
            let fxid = crate::twophase::full_xid(st.next_xid, top);
            if let Some(p) = st.running.iter_mut().find(|p| p.xid == top) {
                p.owner = dummy;
                p.subxids = subxids;
                p.overflowed = false;
                p.prepared = true;
            }
            drop(st);
            self.reset_xmin();
            Ok((fxid, info, dummy, state, end))
        });
        if let Err(e) = r {
            return fail(e);
        }
        // EndPrepare's SyncRepWaitForLSN (not a commit: flush at most)
        if let Some(mode) = self.commit_wait.get().remote {
            self.sync_rep_wait(prepared_end, mode.min(crate::syncrep::WAIT_FLUSH));
        }
        // PostPrepare_*: nothing of it is this session's any more.
        self.done.set(true);
        // what wasn't handed to the dummy owner (weak catalog locks) goes
        self.release_locks(0);
        self.pending_deletes.borrow_mut().clear();
        self.levels.take();
        crate::predicate::post_prepare(&self);
        Ok(())
    }
}

/// The `xact_time` of an [`end_record`] (`xactStopTimestamp`).
pub(crate) fn xact_time(rec: &Record) -> i64 {
    i64::from_le_bytes(rec.main[..8].try_into().unwrap())
}

/// `XactLogCommitRecord` / `XactLogAbortRecord` for `xid` with its
/// committed (or aborting) subtransactions and the relations to remove.
/// `twophase`: COMMIT/ROLLBACK PREPARED of the prepared `xid`, logged by
/// a session whose own xid (0: none) is given, with its GID if logged
/// (`XACT_XINFO_HAS_GID`); `ae_locks`: `XACT_XINFO_HAS_AE_LOCKS`. Not
/// here: invalidation messages and dropped stats (hot standby and logical
/// decoding need them, crash recovery not).
pub(crate) fn end_record(
    commit: bool,
    xid: TransactionId,
    subxacts: &[TransactionId],
    rels: &[RelFileLocator],
    twophase: Option<(TransactionId, Option<&str>)>,
    ae_locks: bool,
) -> Record {
    let mut info = match (commit, twophase.is_some()) {
        (true, false) => 0x00,
        (false, false) => 0x20,
        (true, true) => 0x30,  // XLOG_XACT_COMMIT_PREPARED
        (false, true) => 0x40, // XLOG_XACT_ABORT_PREPARED
    };
    let mut xinfo = 0u32;
    if !subxacts.is_empty() {
        xinfo |= 1 << 1; // XACT_XINFO_HAS_SUBXACTS
    }
    if !rels.is_empty() {
        xinfo |= 1 << 2; // XACT_XINFO_HAS_RELFILELOCATORS
        info |= xlog::XLR_SPECIAL_REL_UPDATE;
    }
    if ae_locks {
        xinfo |= 1 << 6; // XACT_XINFO_HAS_AE_LOCKS
    }
    if let Some((_, gid)) = twophase {
        xinfo |= 1 << 4; // XACT_XINFO_HAS_TWOPHASE
        if gid.is_some() {
            xinfo |= 1 << 7; // XACT_XINFO_HAS_GID
        }
    }
    if xinfo != 0 {
        info |= 0x80; // XLOG_XACT_HAS_INFO
    }
    let mut r = Record::new(xlog::RM_XACT_ID, info, twophase.map_or(xid, |t| t.0));
    r.main.u64(xlog::timestamp_now() as u64);
    if xinfo != 0 {
        r.main.u32(xinfo);
    }
    if !subxacts.is_empty() {
        r.main.u32(subxacts.len() as u32);
        for &s in subxacts {
            r.main.u32(s);
        }
    }
    if !rels.is_empty() {
        r.main.u32(rels.len() as u32);
        for rel in rels {
            r.main.locator(rel);
        }
    }
    if let Some((_, gid)) = twophase {
        r.main.u32(xid); // xl_xact_twophase
        if let Some(g) = gid {
            r.main.extend_from_slice(g.as_bytes());
            r.main.push(0);
        }
    }
    r
}

/// standby.c `LogCurrentRunningXacts`'s `xl_running_xacts` of `st`, and
/// its top-level xids.
fn running_xacts(st: &TransamState) -> (Record, Vec<TransactionId>) {
    let next = st.next_xid as u32;
    let (mut xids, mut subxids, mut overflow) = (Vec::new(), Vec::new(), false);
    for p in &st.running {
        xids.push(p.xid);
        subxids.extend(&p.subxids);
        overflow |= p.overflowed;
    }
    let oldest = (xids.iter().chain(&subxids))
        .copied()
        .fold(next, |m, x| if xid_precedes(x, m) { x } else { m });
    let mut r = Record::new(xlog::RM_STANDBY_ID, 0x10, 0);
    (r.main)
        .u32(xids.len() as u32)
        .u32(if overflow { 0 } else { subxids.len() as u32 })
        .u32(overflow as u32)
        .u32(next)
        .u32(oldest)
        .u32(st.latest_completed);
    for x in xids
        .iter()
        .chain(if overflow { &[][..] } else { &subxids[..] })
    {
        r.main.u32(*x);
    }
    (r, xids)
}

/// `XACT_XINFO_HAS_DBINFO` on an [`end_record`]: the database (and the
/// default tablespace) right after `xinfo`, as logical decoding wants.
pub(crate) fn add_dbinfo(rec: &mut Record, db: Oid) {
    let mut m = rec.main[..8].to_vec();
    let xinfo = if rec.info & 0x80 != 0 {
        u32::from_le_bytes(rec.main[8..12].try_into().unwrap())
    } else {
        0
    };
    m.u32(xinfo | 1).u32(db).u32(1663);
    let rest = if rec.info & 0x80 != 0 { 12 } else { 8 };
    m.extend_from_slice(&rec.main[rest..]);
    rec.main = m;
    rec.info |= 0x80;
}

/// `XACT_XINFO_HAS_ORIGIN` on an [`end_record`] (`xl_xact_origin` last,
/// the origin in the record's header).
pub(crate) fn add_origin(rec: &mut Record, (id, lsn, ts): (u16, u64, i64)) {
    if rec.info & 0x80 == 0 {
        let mut m = rec.main[..8].to_vec();
        m.u32(0);
        m.extend_from_slice(&rec.main[8..]);
        rec.main = m;
        rec.info |= 0x80;
    }
    let xinfo = u32::from_le_bytes(rec.main[8..12].try_into().unwrap()) | 1 << 5;
    rec.main[8..12].copy_from_slice(&xinfo.to_le_bytes());
    rec.main.u64(lsn).u64(ts as u64);
    rec.origin = id;
}

impl Drop for Transaction {
    fn drop(&mut self) {
        // a held end isn't left running (and nothing is held from here)
        let _ = self.end_held();
        if !self.done.get() && !self.worker {
            let _ = self.finish(false);
        }
        if self.worker {
            // a worker's exit: its locks go
            self.release_locks(0);
            self.reset_xmin();
        }
        if let Some(s) = self.xmin_slot.get() {
            self.cluster.transam.release(s);
        }
        if let Some(s) = self.fast_slot.get() {
            self.cluster.locks.free_fast(s);
        }
        self.cluster.locks.forget_owner(self.lock_owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedes_wraps() {
        assert!(xid_precedes(3, 4));
        assert!(!xid_precedes(4, 4));
        assert!(xid_precedes(u32::MAX - 5, 10)); // across wraparound
        assert!(xid_precedes(2, 3)); // frozen precedes everything normal
    }

    #[test]
    fn snapshot_membership() {
        let st = crate::subtrans::Subtrans::default();
        let mut s = Snapshot {
            xmin: 100,
            xmax: 110,
            xip: vec![100, 105],
            subxip: vec![107],
            suboverflowed: false,
            curcid: 0,
        };
        assert!(!s.in_snapshot(&st, 99));
        assert!(s.in_snapshot(&st, 100));
        assert!(!s.in_snapshot(&st, 101));
        assert!(s.in_snapshot(&st, 105));
        assert!(s.in_snapshot(&st, 107));
        assert!(!s.in_snapshot(&st, 108));
        assert!(s.in_snapshot(&st, 110));
        // Overflowed: 108's top (via 106) is 105, still running.
        st.set_parent(106, 105);
        st.set_parent(108, 106);
        s.suboverflowed = true;
        assert!(s.in_snapshot(&st, 108));
        assert!(!s.in_snapshot(&st, 107));
    }
}
