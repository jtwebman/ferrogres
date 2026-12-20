//! Waiting for another transaction to end (src/backend/storage/lmgr/lmgr.c
//! `XactLockTableWait`). Stock takes a share lock on the xid's lock tag;
//! we block on the cluster's end-of-transaction condition variable until
//! the xid leaves the running set. A subtransaction's xid counts as running
//! until its top transaction ends (or it aborts), which is where stock ends
//! up after `SubTransGetTopmostTransaction`.
//!
//!
//! Relation locks (lock.c, lmgr.c `LockRelationOid`): the eight table lock
//! modes with stock's conflict table, owned by a [`Transaction`] until it
//! ends (a subtransaction's own go when it aborts), waiters queued in
//! arrival order.
//!
//! Introspection (lock.c `GetLockStatusData`, `GetBlockerStatusData`):
//! [`Cluster::lock_status`], [`Cluster::blocking_pids`] by backend pid.
//!
//! Deadlock detection: [`deadlock`].
//!
//! Speculative insertion tokens (`SpeculativeInsertionLockAcquire`) are
//! lock tags of the same table.
//!
//! Tuple locks (lmgr.c `LockTuple`, `SET_LOCKTAG_TUPLE`): taken by row
//! lockers, updaters and deleters before sleeping on a row's xmax, so
//! waiters queue in arrival order ([`Transaction::tuple_lock`]).

mod deadlock;

use crate::wait_event as we;
use crate::{Cluster, Oid, Result, Tid, Transaction, TransactionId};
use errors::{Msg, PgError, error, sqlstate};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// What a wait honours (`CHECK_FOR_INTERRUPTS`, `lock_timeout`) and what
/// its errors name (`XactLockTableWaitErrorCb`).
#[derive(Clone, Copy)]
pub struct Wait<'a> {
    /// The session's cancel flag (also set by `statement_timeout`).
    pub cancel: &'a AtomicBool,
    /// `lock_timeout` in ms; 0 waits forever.
    pub lock_timeout: u32,
    /// The relation's name, for the error context.
    pub rel: &'a str,
}

/// `LockWaitPolicy`: what a row lock does when the row is locked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitPolicy {
    Block,
    /// SKIP LOCKED
    Skip,
    /// NOWAIT
    Error,
}

/// `XLTW_Oper`: what the waiter was doing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Oper {
    Update,
    Delete,
    Lock,
    InsertIndex,
    RecheckExclusion,
    /// `XLTW_None`: no tuple to name (e.g. waiting for a snapshot).
    None,
}

impl Wait<'_> {
    fn context(&self, oper: Oper, tid: Tid) -> Option<Msg> {
        // matches src/backend/storage/lmgr/lmgr.c XactLockTableWaitErrorCb
        let id = match oper {
            Oper::Update => "while updating tuple (%u,%u) in relation \"%s\"",
            Oper::Delete => "while deleting tuple (%u,%u) in relation \"%s\"",
            Oper::Lock => "while locking tuple (%u,%u) in relation \"%s\"",
            Oper::InsertIndex => "while inserting index tuple (%u,%u) in relation \"%s\"",
            Oper::RecheckExclusion => {
                "while checking exclusion constraint on tuple (%u,%u) in relation \"%s\""
            }
            Oper::None => return None,
        };
        Some(Msg {
            id,
            args: errors::args![tid.0, tid.1 as u32, self.rel],
        })
    }
}

impl Transaction {
    /// `XactLockTableWait`: block until `xid` is no longer running. A query
    /// cancel or `lock_timeout` ends the wait with stock's errors. While
    /// it waits, [`Cluster::lock_status`] shows it wanting ShareLock on the
    /// xid.
    pub fn xact_wait(&self, xid: TransactionId, w: &Wait, oper: Oper, tid: Tid) -> Result<()> {
        let c = self.cluster();
        let _waiting = XidWait::new(&c.locks, self.lock_owner, xid);
        let _w = c.io.wait.start(we::LOCK_TRANSACTIONID);
        let deadline = (w.lock_timeout > 0)
            .then(|| Instant::now() + Duration::from_millis(w.lock_timeout.into()));
        let mut check_at = Some(self.lock_wait.borrow().check_at());
        let fail = |mut e: PgError| {
            // lock.c waitonlock_error_callback, then XactLockTableWait's
            let waiting = Msg {
                id: "waiting for %s on %s",
                args: errors::args![
                    "ShareLock",
                    Msg {
                        id: "transaction %u",
                        args: errors::args![xid],
                    }
                ],
            };
            e.context = Some(match w.context(oper, tid) {
                Some(cx) => Msg {
                    id: "%s\n%s",
                    args: errors::args![waiting, cx],
                },
                None => waiting,
            });
            Err(e)
        };
        let mut told = false;
        let mut wl = WaitLog::new(self);
        let lw = self.lock_wait.borrow().clone();
        let me = c.locks.pid_of(self.lock_owner);
        let what = (SHARE, LockTag::Xid(xid));
        let shard = crate::xact::XidWaits::of(&c.transam, xid);
        let _counted = Counted::new(&shard.waiters);
        loop {
            if !c.xid_in_progress(xid) {
                wl.report(&lw, me, WaitEvent::Acquired, what, Default::default);
                return Ok(());
            }
            if !std::mem::replace(&mut told, true) {
                self.lock_wait.borrow().before_wait();
            }
            let cancel = self.lock_wait.borrow().cancel.clone();
            if w.cancel.load(Ordering::Relaxed) || cancel.is_some_and(|c| c()) {
                return fail(error!(
                    sqlstate::QUERY_CANCELED,
                    "canceling statement due to user request"
                ));
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return fail(error!(
                    sqlstate::LOCK_NOT_AVAILABLE,
                    "canceling statement due to lock timeout"
                ));
            }
            if check_at.take_if(|t| Instant::now() >= *t).is_some() {
                let lists = || {
                    let procs = c.locks.procs();
                    let held: Vec<u64> = (c.running_xids().into_iter())
                        .filter(|r| r.1 == xid)
                        .map(|r| r.0)
                        .collect();
                    let mut waiting: Vec<(i32, u64)> = (procs.iter())
                        .filter(|p| p.1.1 == Some(xid))
                        .map(|(o, p)| (p.0, *o))
                        .collect();
                    waiting.sort();
                    let holders = pid_list(held.into_iter(), &procs, me);
                    let waiters = pid_list(waiting.into_iter().map(|w| w.1), &procs, -1);
                    (join_pids(&holders), join_pids(&waiters), holders.len())
                };
                match c.check_deadlock(self.lock_owner) {
                    Err(mut e) => {
                        wl.report(&lw, me, WaitEvent::Deadlock, what, lists);
                        // (DeadLockReport runs after WaitOnLock pops its context)
                        e.context = w.context(oper, tid);
                        return Err(e);
                    }
                    Ok(()) => wl.report(&lw, me, WaitEvent::Check, what, lists),
                }
            }
            // The cancel flag isn't tied to the condition variable: wake
            // now and then to look at it. Looked at again under the lock
            // [`Transam::notify_ended`] takes, so an end between the look
            // above and the wait isn't missed (a 10 ms stall).
            let st = shard.lock.lock().unwrap_or_else(|e| e.into_inner());
            if !c.xid_in_progress(xid) {
                continue;
            }
            let _ = shard.cv.wait_timeout(st, Duration::from_millis(10));
        }
    }
}

/// Counts a waiter in [`crate::xact::XidWaits::waiters`] until dropped.
struct Counted<'a>(&'a std::sync::atomic::AtomicUsize);

impl<'a> Counted<'a> {
    fn new(n: &'a std::sync::atomic::AtomicUsize) -> Counted<'a> {
        n.fetch_add(1, Ordering::SeqCst);
        // pairs with the fence in Transam::notify_ended
        std::sync::atomic::fence(Ordering::SeqCst);
        Counted(n)
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Marks an owner as waiting for `xid` until dropped (`PGPROC.waitLock`
/// on the xid's lock tag).
struct XidWait<'a>(&'a LockTable, u64);

impl<'a> XidWait<'a> {
    fn new(lt: &'a LockTable, owner: u64, xid: TransactionId) -> XidWait<'a> {
        if let Some(p) = lt.proc(owner).get_mut(&owner) {
            p.1 = Some(xid);
        }
        XidWait(lt, owner)
    }
}

impl Drop for XidWait<'_> {
    fn drop(&mut self) {
        if let Some(p) = self.0.proc(self.1).get_mut(&self.1) {
            p.1 = None;
        }
    }
}

// Table lock modes (lockdefs.h).
pub const ACCESS_SHARE: i32 = 1;
pub const ROW_SHARE: i32 = 2;
pub const ROW_EXCLUSIVE: i32 = 3;
pub const SHARE_UPDATE_EXCLUSIVE: i32 = 4;
pub const SHARE: i32 = 5;
pub const SHARE_ROW_EXCLUSIVE: i32 = 6;
pub const EXCLUSIVE: i32 = 7;
pub const ACCESS_EXCLUSIVE: i32 = 8;

const fn bit(m: i32) -> u16 {
    1 << m
}

// matches src/backend/storage/lmgr/lock.c LockConflicts
const CONFLICTS: [u16; 9] = {
    let (as_, rs, re, sue) = (
        bit(ACCESS_SHARE),
        bit(ROW_SHARE),
        bit(ROW_EXCLUSIVE),
        bit(SHARE_UPDATE_EXCLUSIVE),
    );
    let (s, sre, e, ae) = (
        bit(SHARE),
        bit(SHARE_ROW_EXCLUSIVE),
        bit(EXCLUSIVE),
        bit(ACCESS_EXCLUSIVE),
    );
    [
        0,
        ae,
        e | ae,
        s | sre | e | ae,
        sue | s | sre | e | ae,
        re | sue | sre | e | ae,
        re | sue | s | sre | e | ae,
        rs | re | sue | s | sre | e | ae,
        as_ | rs | re | sue | s | sre | e | ae,
    ]
};

/// `GetLockmodeName` for the table lock modes.
pub fn mode_name(mode: i32) -> &'static str {
    match mode {
        ACCESS_SHARE => "AccessShareLock",
        ROW_SHARE => "RowShareLock",
        ROW_EXCLUSIVE => "RowExclusiveLock",
        SHARE_UPDATE_EXCLUSIVE => "ShareUpdateExclusiveLock",
        SHARE => "ShareLock",
        SHARE_ROW_EXCLUSIVE => "ShareRowExclusiveLock",
        EXCLUSIVE => "ExclusiveLock",
        _ => "AccessExclusiveLock",
    }
}

/// The `Lock` wait event for a wait on `tag` (`PG_WAIT_LOCK | locktag_type`,
/// proc.c ProcSleep via WaitOnLock).
fn wait_event(tag: LockTag) -> we::WaitEvent {
    match tag {
        LockTag::Xid(_) => we::LOCK_TRANSACTIONID,
        LockTag::Rel(t) if t.3 == 0 => we::LOCK_RELATION,
        LockTag::Rel(t) if t.3 == SPEC_TOKEN => we::LOCK_SPECTOKEN,
        LockTag::Rel(t) if t.3 == OBJECT => we::LOCK_OBJECT,
        LockTag::Rel(t) if t.3 & TUPLE != 0 => we::LOCK_TUPLE,
        LockTag::Rel(_) => we::LOCK_ADVISORY,
    }
}

/// lmgr.c `DescribeLockTag`.
fn describe(tag: LockTag) -> Msg {
    match tag {
        LockTag::Xid(xid) => Msg {
            id: "transaction %u",
            args: errors::args![xid],
        },
        LockTag::Rel(t) if t.3 == 0 => Msg {
            id: "relation %u of database %u",
            args: errors::args![t.1, t.0],
        },
        LockTag::Rel(t) if t.3 == SPEC_TOKEN => Msg {
            id: "speculative token %u of transaction %u",
            args: errors::args![t.1, t.0],
        },
        LockTag::Rel(t) if t.3 == OBJECT => Msg {
            id: "object %u of class %u of database %u",
            args: errors::args![t.2, t.1, t.0],
        },
        LockTag::Rel(t) if t.3 & TUPLE != 0 => Msg {
            id: "tuple (%u,%u) of relation %u of database %u",
            args: errors::args![t.2, (t.3 & !TUPLE) as u32, t.1, t.0],
        },
        LockTag::Rel(t) => Msg {
            id: "advisory lock [%u,%u,%u,%u]",
            args: errors::args![t.0, t.1, t.2, t.3 as u32],
        },
    }
}

/// A lock tag: `(database, relation, 0, 0)` (`SET_LOCKTAG_RELATION`; database
/// 0 for a shared relation) or an advisory lock `(database, key1, key2,
/// key4)` with `key4` 1 or 2 (`SET_LOCKTAG_ADVISORY`), or a speculative
/// insertion token `(xid, token, 0, SPEC_TOKEN)`, or a tuple
/// `(database, relfilenode, block, TUPLE | offset)`.
pub type RelTag = (Oid, Oid, Oid, u16);

/// The `key4` of a speculative insertion token's [`RelTag`]
/// (`SET_LOCKTAG_SPECULATIVE_INSERTION`).
pub const SPEC_TOKEN: u16 = 3;

/// The flag in a tuple lock's `key4`, whose other bits are the line
/// pointer's offset (`SET_LOCKTAG_TUPLE`; database 0 for a shared
/// relation). The relation is named by its relfilenode (heapam has no
/// relation OID); `pg_locks` maps it back.
pub const TUPLE: u16 = 0x8000;

/// The `key4` of an object lock's [`RelTag`] `(database, classid, objid,
/// OBJECT)` (`SET_LOCKTAG_OBJECT`; database 0 for a shared object).
// ponytail: objsubid is always 0 (every stock caller we port locks the whole
// object); widen RelTag if a sub-object lock is ever needed.
pub const OBJECT: u16 = 4;

/// The `key4` of a parallel apply stream lock's and transaction lock's
/// [`RelTag`] `(database, subscription, remote xid, APPLY_*)`
/// (`SET_LOCKTAG_APPLY_TRANSACTION`, `PARALLEL_APPLY_LOCK_STREAM` /
/// `_XACT`).
pub const APPLY_STREAM: u16 = 5;
pub const APPLY_XACT: u16 = 6;

/// The shared lock table (`LockMethodLockHash` for relation tags).
///
/// Fast path (lock.c `FastPathGrantRelationLock`): a transaction's weak
/// relation locks (AccessShare, RowShare, RowExclusive) go to its own
/// [`FastSlot`] instead of `map`, unless a strong lock (Share or above) on
/// a relation of the same `strong` partition is held or being taken. A
/// strong locker counts itself in `strong` under `map`'s lock, then moves
/// every slot's locks on its relation into `map`
/// (`FastPathTransferRelationLocks`); a weak locker reads the count under
/// its slot's lock, so either it sees the count or its lock gets moved.
/// Lock order: `map`, then a slot. Whoever needs every lock (pg_locks)
/// reads the slots too; the rest only care about locks that conflict with
/// a strong one, which are in `map` by then.
#[derive(Default, Debug)]
pub(crate) struct LockTable {
    map: Mutex<HashMap<RelTag, Entry>>,
    /// Per partition of relation tags: strong modes granted in `map`, plus
    /// strong acquisitions under way (`FastPathStrongRelationLocks`).
    strong: StrongCounts,
    /// The transactions' fast-path slots, claimed per lock owner.
    fast: std::sync::RwLock<Vec<std::sync::Arc<FastSlot>>>,
    changed: Condvar,
    /// Owners asleep on `changed` ([`Self::sleep`]): a release wakes
    /// them only if there are any (std's notify is a futex call even
    /// with nobody waiting).
    sleepers: AtomicU32,
    next_owner: AtomicU64,
    /// The last speculative insertion token handed out.
    spec_token: AtomicU32,
    /// `pg_stat_lock.fastpath_exceeded` of relation locks, and
    /// `FastPathLockGroupsPerBackend` (0: not set, stock's default).
    pub(crate) fastpath_exceeded: AtomicU64,
    pub(crate) fp_groups: AtomicU32,
    /// Lock owners' backend pids (`PGPROC.pid`) and the xid each waits
    /// for in [`Transaction::xact_wait`], if any.
    /// Sharded by owner: every transaction names its pid.
    procs: [Mutex<Procs>; PROC_SHARDS],
    /// The owners in [`Transaction::wait_for_lockers`].
    lockers_waits: Mutex<LockersWaits>,
    /// The owners in [`Transaction::wait_for_older_snapshots`] and the
    /// snapshot holders they wait for.
    snapshot_waits: Mutex<HashMap<u64, Vec<u64>>>,
}

type Procs = HashMap<u64, (i32, Option<TransactionId>)>;

const PROC_SHARDS: usize = 32;

/// `FAST_PATH_STRONG_LOCK_HASH_PARTITIONS`
const STRONG_PARTS: usize = 1024;

#[derive(Debug)]
struct StrongCounts(Box<[AtomicU32]>);

impl Default for StrongCounts {
    fn default() -> Self {
        StrongCounts((0..STRONG_PARTS).map(|_| AtomicU32::new(0)).collect())
    }
}

/// A transaction's fast-path relation locks (`PGPROC.fpRelId`,
/// `fpLockBits`): (tag, held modes' bits).
#[derive(Debug, Default)]
#[repr(align(128))] // a cache line each, like XminSlot
pub(crate) struct FastSlot {
    /// The lock owner using the slot (0: free).
    owner: AtomicU64,
    locks: Mutex<Vec<(RelTag, u16)>>,
}

impl FastSlot {
    fn locks(&self) -> MutexGuard<'_, Vec<(RelTag, u16)>> {
        self.locks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Drop `mode` of `tag` if held here.
    fn ungrant(&self, tag: RelTag, mode: i32) -> bool {
        let mut l = self.locks();
        let Some(i) = l.iter().position(|e| e.0 == tag && e.1 & bit(mode) != 0) else {
            return false;
        };
        l[i].1 &= !bit(mode);
        if l[i].1 == 0 {
            l.swap_remove(i);
        }
        true
    }
}

const fn is_rel(tag: RelTag) -> bool {
    tag.2 == 0 && tag.3 == 0
}

/// `EligibleForRelationFastPath`'s mode test.
const fn weak(mode: i32) -> bool {
    mode <= ROW_EXCLUSIVE
}

/// `ConflictsWithRelationFastPath`'s modes.
const STRONG: u16 = bit(SHARE) | bit(SHARE_ROW_EXCLUSIVE) | bit(EXCLUSIVE) | bit(ACCESS_EXCLUSIVE);

/// Per waiting owner: the relation tags, the mode, the holders awaited.
type LockersWaits = HashMap<u64, (Vec<RelTag>, i32, Vec<u64>)>;

/// One lockable relation: who holds which modes (bit masks) and who
/// waits for what, in arrival order.
#[derive(Default, Debug)]
struct Entry {
    granted: Vec<(u64, u16)>,
    waiting: Vec<(u64, i32)>,
}

impl Entry {
    fn held_by(&self, owner: u64) -> u16 {
        self.granted
            .iter()
            .find(|g| g.0 == owner)
            .map_or(0, |g| g.1)
    }

    /// Whether an owner of backend `own` (its owners: the transaction's,
    /// its session locks', [`LockTable::own`]) must wait for `mode`: an
    /// owner of another backend holds a conflicting mode, or (lock.c's
    /// `waitMask` test) one of the first `ahead` waiters wants one. A
    /// backend never waits for itself (lock.c `LockCheckConflicts` leaves
    /// out its own holdings). A backend already holding a lock here goes
    /// ahead of the queue (ProcSleep puts it before the waiters its locks
    /// block), as a session lock taken while the transaction holds the
    /// mode (`LockRelationIdForSession` in DefineIndex).
    fn blocked(&self, own: &[u64], mode: i32, ahead: usize) -> bool {
        let c = CONFLICTS[mode as usize];
        let others = |o: &u64| !own.contains(o);
        self.granted.iter().any(|(o, m)| others(o) && m & c != 0)
            || (!self.granted.iter().any(|(o, _)| !others(o))
                && self.waiting[..ahead]
                    .iter()
                    .any(|(o, m)| others(o) && bit(*m) & c != 0))
    }

    /// Whether `owner` didn't hold `mode` yet.
    fn grant(&mut self, owner: u64, mode: i32) -> bool {
        match self.granted.iter_mut().find(|g| g.0 == owner) {
            Some(g) => {
                let new = g.1 & bit(mode) == 0;
                g.1 |= bit(mode);
                new
            }
            None => {
                self.granted.push((owner, bit(mode)));
                true
            }
        }
    }

    fn unused(&self) -> bool {
        self.granted.is_empty() && self.waiting.is_empty()
    }
}

impl LockTable {
    fn lock(&self) -> MutexGuard<'_, HashMap<RelTag, Entry>> {
        self.map.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits on `changed` with `map` (`m`) held, at most `d`.
    fn sleep<'a>(
        &self,
        m: MutexGuard<'a, HashMap<RelTag, Entry>>,
        d: Duration,
    ) -> MutexGuard<'a, HashMap<RelTag, Entry>> {
        // counted under `map`: a waker that changes the table under
        // `map` afterwards sees the count (the mutex orders them)
        self.sleepers.fetch_add(1, Ordering::Relaxed);
        let m = (self.changed.wait_timeout(m, d))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        self.sleepers.fetch_sub(1, Ordering::Relaxed);
        m
    }

    /// Wakes the [`Self::sleep`]ers after a change made under `map`.
    fn wake(&self) {
        if self.sleepers.load(Ordering::Relaxed) > 0 {
            self.changed.notify_all();
        }
    }

    pub(crate) fn new_owner(&self) -> u64 {
        self.next_owner.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// `owner`'s shard of the owners' pids.
    fn proc(&self, owner: u64) -> MutexGuard<'_, Procs> {
        (self.procs[owner as usize % PROC_SHARDS])
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Every owner's pid and awaited xid.
    fn procs(&self) -> Procs {
        let mut all = HashMap::new();
        for p in &self.procs {
            all.extend(p.lock().unwrap_or_else(PoisonError::into_inner).iter());
        }
        all
    }

    fn strong_count(&self, tag: RelTag) -> &AtomicU32 {
        let h = (tag.0.wrapping_mul(0x9E37_79B1) ^ tag.1).wrapping_mul(0x85EB_CA6B);
        &self.strong.0[(h >> 22) as usize % STRONG_PARTS]
    }

    /// Count the strong modes of `mask` on `tag` as granted (`n` 1) or
    /// gone (`n` -1).
    fn count_strong(&self, tag: RelTag, mask: u16, n: i32) {
        if is_rel(tag) && mask & STRONG != 0 {
            let k = (mask & STRONG).count_ones();
            let c = self.strong_count(tag);
            match n > 0 {
                true => c.fetch_add(k, Ordering::SeqCst),
                false => c.fetch_sub(k, Ordering::SeqCst),
            };
        }
    }

    /// [`Entry::grant`] in `map`, counted if strong.
    fn grant_in(&self, e: &mut Entry, tag: RelTag, owner: u64, mode: i32) {
        if e.grant(owner, mode) {
            self.count_strong(tag, bit(mode), 1);
        }
    }

    /// A free slot for `owner`: the session's last one (`hint`) if free,
    /// else the first free one (see [`crate::xact::Transam::claim`]).
    fn claim_fast(
        &self,
        owner: u64,
        hint: &crate::xact::SlotHint<FastSlot>,
    ) -> std::sync::Arc<FastSlot> {
        let free = |s: &FastSlot| {
            s.owner.load(Ordering::SeqCst) == 0
                && (s.owner)
                    .compare_exchange(0, owner, Ordering::SeqCst, Ordering::Relaxed)
                    .is_ok()
        };
        let mut h = hint.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(s) = h.as_ref().filter(|s| free(s)) {
            return s.clone();
        }
        let fast = self.fast.read().unwrap_or_else(PoisonError::into_inner);
        let s = match fast.iter().find(|s| free(s)) {
            Some(s) => s.clone(),
            None => {
                drop(fast);
                let s = std::sync::Arc::new(FastSlot {
                    owner: AtomicU64::new(owner),
                    locks: Default::default(),
                });
                (self.fast.write().unwrap_or_else(PoisonError::into_inner)).push(s.clone());
                s
            }
        };
        *h = Some(s.clone());
        s
    }

    /// The slot is free again (its owner is gone; anything left in it goes).
    pub(crate) fn free_fast(&self, s: &FastSlot) {
        s.locks().clear();
        s.owner.store(0, Ordering::SeqCst);
    }

    /// `FastPathTransferRelationLocks`: every slot's locks on `tag` move to
    /// `map` (whose lock the caller holds).
    fn transfer_fast(&self, m: &mut HashMap<RelTag, Entry>, tag: RelTag) {
        for s in self
            .fast
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            let mut l = s.locks();
            let Some(i) = l.iter().position(|e| e.0 == tag) else {
                continue;
            };
            let (_, mask) = l.swap_remove(i);
            let owner = s.owner.load(Ordering::SeqCst);
            let e = m.entry(tag).or_default();
            for mode in (ACCESS_SHARE..=ROW_EXCLUSIVE).filter(|&md| mask & bit(md) != 0) {
                e.grant(owner, mode);
            }
        }
    }

    /// The fast-path locks: (owner, tag, modes' bits).
    fn fast_locks(&self) -> Vec<(u64, RelTag, u16)> {
        let slots = self.fast.read().unwrap_or_else(PoisonError::into_inner);
        (slots.iter())
            .flat_map(|s| {
                // (the owner read under the slot's lock: it holds these)
                let l = s.locks();
                let owner = s.owner.load(Ordering::SeqCst);
                l.iter().map(|l| (owner, l.0, l.1)).collect::<Vec<_>>()
            })
            .collect()
    }

    fn snapshot_waits(&self) -> MutexGuard<'_, HashMap<u64, Vec<u64>>> {
        self.snapshot_waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn lockers_waits(&self) -> MutexGuard<'_, LockersWaits> {
        self.lockers_waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn set_pid(&self, owner: u64, pid: i32) {
        self.proc(owner).insert(owner, (pid, None));
    }

    /// The owners of `owner`'s backend: itself, `peer` (0: none) and every
    /// owner with the same pid (its session locks, its transaction).
    fn own(&self, owner: u64, peer: u64) -> Vec<u64> {
        let pid = self.pid_of(owner);
        let mut v = vec![owner, peer];
        if pid != 0 {
            for p in &self.procs {
                let p = p.lock().unwrap_or_else(PoisonError::into_inner);
                v.extend((p.iter()).filter(|p| p.1.0 == pid).map(|p| *p.0));
            }
        }
        v
    }

    /// Whether another owner of `owner`'s backend (its session locks)
    /// holds a lock on any of `tags` (lock.c `CheckForSessionAndXactLocks`).
    pub(crate) fn session_also_holds(&self, owner: u64, tags: &[RelTag]) -> bool {
        let others: Vec<u64> = (self.own(owner, 0).into_iter())
            .filter(|&o| o != owner && o != 0)
            .collect();
        let m = self.lock();
        (tags.iter()).any(|t| {
            m.get(t)
                .is_some_and(|e| e.granted.iter().any(|g| others.contains(&g.0)))
        })
    }

    /// The pid `owner` runs in (0 if not named).
    pub(crate) fn pid_of(&self, owner: u64) -> i32 {
        self.proc(owner).get(&owner).map_or(0, |p| p.0)
    }

    /// The owner is gone: its pid is no longer shown.
    pub(crate) fn forget_owner(&self, owner: u64) {
        self.proc(owner).remove(&owner);
    }

    /// `PostPrepare_Locks`: `from`'s `locks` become `to`'s.
    /// `from`'s fast-path locks (`fast`) move to `map` first.
    pub(crate) fn transfer(
        &self,
        from: u64,
        fast: Option<&FastSlot>,
        to: u64,
        locks: &[(RelTag, i32)],
    ) {
        let mut m = self.lock();
        for (tag, mask) in fast
            .map(|s| std::mem::take(&mut *s.locks()))
            .unwrap_or_default()
        {
            let e = m.entry(tag).or_default();
            for mode in (ACCESS_SHARE..=ROW_EXCLUSIVE).filter(|&md| mask & bit(md) != 0) {
                e.grant(from, mode);
            }
        }
        for &(tag, mode) in locks {
            let Some(e) = m.get_mut(&tag) else { continue };
            if let Some(g) = e.granted.iter_mut().find(|g| g.0 == from)
                && g.1 & bit(mode) != 0
            {
                g.1 &= !bit(mode);
                self.count_strong(tag, bit(mode), -1);
            }
            e.granted.retain(|g| g.1 != 0);
            self.grant_in(e, tag, to, mode);
        }
    }

    /// `lock_twophase_recover`: grant at startup, before anyone else can
    /// hold a conflicting lock.
    pub(crate) fn grant_now(&self, owner: u64, tag: RelTag, mode: i32) {
        let mut m = self.lock();
        if is_rel(tag) && bit(mode) & STRONG != 0 {
            self.transfer_fast(&mut m, tag);
        }
        self.grant_in(m.entry(tag).or_default(), tag, owner, mode);
    }

    /// `lock_twophase_postcommit`: everything `owner` holds goes.
    pub(crate) fn release_all(&self, owner: u64) {
        let mut m = self.lock();
        m.retain(|&tag, e| {
            e.granted.retain(|g| {
                if g.0 == owner {
                    self.count_strong(tag, g.1, -1);
                }
                g.0 != owner
            });
            !e.unused()
        });
        drop(m);
        self.wake();
        self.forget_owner(owner);
    }

    /// The relations' AccessExclusiveLocks granted: (owner, database,
    /// relation) (standby.c `GetRunningTransactionLocks`).
    pub(crate) fn ae_relation_locks(&self) -> Vec<(u64, Oid, Oid)> {
        let m = self.lock();
        let rels = m.iter().filter(|(t, _)| t.2 == 0 && t.3 == 0);
        rels.flat_map(|(t, e)| {
            (e.granted.iter())
                .filter(|g| g.1 & bit(ACCESS_EXCLUSIVE) != 0)
                .map(|g| (g.0, t.0, t.1))
        })
        .collect()
    }

    /// The startup thread's `LockAcquire` of AccessExclusiveLock on `tag`
    /// for `owner` (standby.c `StandbyAcquireAccessExclusiveLock`; `own`:
    /// all of the startup thread's owners, which never wait for each
    /// other). It queues like any waiter; while it waits, `resolve` runs
    /// every 10 ms with the pids of the backends holding the lock
    /// (`GetLockConflicts`), until it is granted or `resolve` says to stop.
    pub(crate) fn acquire_for_recovery(
        &self,
        owner: u64,
        own: &[u64],
        tag: RelTag,
        resolve: &mut dyn FnMut(&[i32]) -> bool,
    ) {
        let mode = ACCESS_EXCLUSIVE;
        let mut m = self.lock();
        let _strong = StrongTry::new(self, &mut m, tag, mode);
        let e = m.entry(tag).or_default();
        if !e.blocked(own, mode, e.waiting.len()) {
            self.grant_in(e, tag, owner, mode);
            return;
        }
        e.waiting.push((owner, mode));
        loop {
            let e = m.get_mut(&tag).unwrap();
            let pos = e.waiting.iter().position(|q| q.0 == owner).unwrap();
            if !e.blocked(own, mode, pos) {
                e.waiting.remove(pos);
                self.grant_in(e, tag, owner, mode);
                return;
            }
            let holders: Vec<u64> = (e.granted.iter())
                .filter(|g| !own.contains(&g.0))
                .map(|g| g.0)
                .collect();
            drop(m);
            let procs = self.procs();
            let pids = pid_list(holders.into_iter(), &procs, 0);
            let go_on = resolve(&pids);
            m = self.lock();
            if !go_on {
                let e = m.get_mut(&tag).unwrap();
                e.waiting.retain(|q| q.0 != owner);
                if e.unused() {
                    m.remove(&tag);
                }
                drop(m);
                self.wake();
                return;
            }
            m = self.sleep(m, Duration::from_millis(10));
        }
    }

    /// `owner`'s `locks` go, from its fast-path slot `fast` if there.
    fn release(&self, owner: u64, fast: Option<&FastSlot>, locks: &[(RelTag, i32)]) {
        let rest: Vec<(RelTag, i32)> = match fast {
            Some(s) => (locks.iter().copied())
                .filter(|&(tag, mode)| !(is_rel(tag) && weak(mode) && s.ungrant(tag, mode)))
                .collect(),
            None => locks.to_vec(),
        };
        if rest.is_empty() {
            return;
        }
        let mut m = self.lock();
        for &(tag, mode) in &rest {
            let Some(e) = m.get_mut(&tag) else { continue };
            if let Some(g) = e.granted.iter_mut().find(|g| g.0 == owner)
                && g.1 & bit(mode) != 0
            {
                g.1 &= !bit(mode);
                self.count_strong(tag, bit(mode), -1);
            }
            e.granted.retain(|g| g.1 != 0);
            if e.unused() {
                m.remove(&tag);
            }
        }
        drop(m);
        self.wake();
    }
}

/// A strong relation lock being taken: counted in [`LockTable`]'s
/// `strong` until dropped (a grant counts on its own), the fast-path locks
/// on its relation moved to `map` (lock.c `BeginStrongLockAcquire`,
/// `FastPathTransferRelationLocks`).
struct StrongTry<'a>(Option<&'a AtomicU32>);

impl<'a> StrongTry<'a> {
    fn new(
        lt: &'a LockTable,
        m: &mut HashMap<RelTag, Entry>,
        tag: RelTag,
        mode: i32,
    ) -> StrongTry<'a> {
        if !is_rel(tag) || bit(mode) & STRONG == 0 {
            return StrongTry(None);
        }
        let c = lt.strong_count(tag);
        c.fetch_add(1, Ordering::SeqCst);
        lt.transfer_fast(m, tag);
        StrongTry(Some(c))
    }
}

impl Drop for StrongTry<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.0 {
            c.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// What a lock wait honours: the session's cancel request (also set by
/// `statement_timeout`), `lock_timeout` in ms (0: none) and
/// `deadlock_timeout` in ms (0: the default, 1 s).
#[derive(Clone, Default)]
pub struct LockWait {
    pub cancel: Option<std::rc::Rc<dyn Fn() -> bool>>,
    pub lock_timeout: u32,
    pub deadlock_timeout: u32,
    /// Runs before a wait sleeps: the session sends its queued notices
    /// (elog.c sends each one at once; ours are queued).
    pub before_wait: Option<std::rc::Rc<dyn Fn()>>,
    /// `AcceptInvalidationMessages`, run after a relation lock is newly
    /// granted (`true`: after a wait): the session takes up the catalogs
    /// committed meanwhile. Returns whether the relation itself changed
    /// since the statement read its catalogs.
    pub accept_invalidations: Option<AcceptInvalidations>,
    /// Cost-based vacuum delay, if on ([`Transaction::vacuum_delay_point`]).
    pub vacuum_cost: Option<VacuumCost>,
    /// Cancels backend `pid` if it is an autovacuum worker; whether it
    /// was one (proc.c ProcSleep's `DS_BLOCKED_BY_AUTOVACUUM` case).
    pub cancel_autovacuum: Option<std::rc::Rc<dyn Fn(i32) -> bool>>,
    /// A wait for synchronous replication's interrupts: `Some(false)` a
    /// cancel (taken: `QueryCancelPending = false`), `Some(true)` a
    /// termination.
    pub sync_rep_interrupt: Option<std::rc::Rc<dyn Fn() -> Option<bool>>>,
    /// Sends a WARNING to the client now (after the commit, the
    /// transaction's own queue is gone).
    pub notice: Option<std::rc::Rc<dyn Fn(PgError)>>,
    /// `log_lock_waits`, and where its LOG lines go (the server log, at
    /// once: the wait is still going on).
    pub log_lock_waits: bool,
    pub log: Option<std::rc::Rc<dyn Fn(PgError)>>,
}

/// What proc.c `ProcSleep` reports under `log_lock_waits` for one wait.
struct WaitLog {
    start: Instant,
    /// `deadlock_timeout` passed (`deadlock_state != DS_NOT_YET_CHECKED`).
    checked: bool,
    /// "still waiting" was logged (`logged_lock_wait`).
    logged: bool,
    position: Option<u32>,
}

/// What [`WaitLog::report`] is told happened.
enum WaitEvent {
    /// The deadlock check ran and found nothing: still waiting.
    Check,
    /// The lock was granted.
    Acquired,
    /// The deadlock check found a hard deadlock.
    Deadlock,
}

impl WaitLog {
    fn new(x: &Transaction) -> WaitLog {
        WaitLog {
            start: Instant::now(),
            checked: false,
            logged: false,
            position: x.wait_position.get(),
        }
    }

    /// `lists`: the pids of the holders, of the waiters (as
    /// `GetLockHoldersAndWaiters`) and the number of holders.
    // matches src/backend/storage/lmgr/proc.c ProcSleep
    fn report(
        &mut self,
        w: &LockWait,
        me: i32,
        ev: WaitEvent,
        (mode, tag): (i32, LockTag),
        lists: impl FnOnce() -> (String, String, usize),
    ) {
        match ev {
            WaitEvent::Check => self.checked = true,
            WaitEvent::Acquired if !self.checked => return,
            _ => {}
        }
        let Some(log) = w.log.as_ref().filter(|_| w.log_lock_waits) else {
            return;
        };
        if matches!(ev, WaitEvent::Check) && std::mem::replace(&mut self.logged, true) {
            return;
        }
        let us = self.start.elapsed().as_micros() as i64;
        let id = match ev {
            WaitEvent::Check => "process %d still waiting for %s on %s after %ld.%03d ms",
            WaitEvent::Acquired => "process %d acquired %s on %s after %ld.%03d ms",
            WaitEvent::Deadlock => {
                "process %d detected deadlock while waiting for %s on %s after %ld.%03d ms"
            }
        };
        let mut e = PgError::new(
            errors::Severity::Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            id,
            errors::args![
                me,
                mode_name(mode),
                describe(tag),
                us / 1000,
                (us % 1000) as i32
            ],
        );
        e.position = self.position;
        if !matches!(ev, WaitEvent::Acquired) {
            let (holders, waiters, n) = lists();
            e = e.detail(
                if n == 1 {
                    "Process holding the lock: %s. Wait queue: %s."
                } else {
                    "Processes holding the lock: %s. Wait queue: %s."
                },
                errors::args![holders, waiters],
            );
        }
        log(e);
    }
}

/// The pids of `owners`, once each, in order, as `GetLockHoldersAndWaiters`
/// lists them.
fn pid_list(
    owners: impl Iterator<Item = u64>,
    procs: &HashMap<u64, (i32, Option<TransactionId>)>,
    skip: i32,
) -> Vec<i32> {
    let mut v: Vec<i32> = Vec::new();
    for o in owners {
        if let Some(&(pid, _)) = procs.get(&o)
            && pid != skip
            && !v.contains(&pid)
        {
            v.push(pid);
        }
    }
    v
}

fn join_pids(v: &[i32]) -> String {
    let v: Vec<String> = v.iter().map(i32::to_string).collect();
    v.join(", ")
}

/// `VacuumCostDelay` (ms), `VacuumCostLimit`, `VacuumCostPageHit`,
/// `_Miss`, `_Dirty`, and `VacuumCostBalance` with the thread's buffer
/// usage it was last brought up to date at.
#[derive(Clone, Default)]
pub struct VacuumCost {
    pub delay_ms: f64,
    pub limit: u32,
    pub page_hit: u32,
    pub page_miss: u32,
    pub page_dirty: u32,
    pub balance: std::rc::Rc<std::cell::Cell<(u64, crate::bufmgr::BufferUsage)>>,
    /// The session whose buffer usage the balance follows.
    pub io: std::sync::Arc<crate::bufmgr::SessionIo>,
}

/// [`LockWait::accept_invalidations`]: (relation, waited) -> relation changed.
pub type AcceptInvalidations = std::rc::Rc<dyn Fn(Oid, bool) -> Result<bool>>;

impl LockWait {
    /// When a wait that starts now runs its deadlock check.
    fn before_wait(&self) {
        if let Some(f) = &self.before_wait {
            f();
        }
    }

    fn check_at(&self) -> Instant {
        let ms = match self.deadlock_timeout {
            0 => 1000,
            ms => ms,
        };
        Instant::now() + Duration::from_millis(ms.into())
    }
}

/// What a statement has written so far: command id, writes made, nest
/// level, files made or dropped.
pub(crate) type WriteMark = (crate::CommandId, u64, usize, usize);

/// How a relation lock request ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Got {
    /// Already held, or granted at once.
    Now,
    /// Granted after waiting for others.
    Waited,
    /// Not available, and the caller doesn't wait.
    No,
}

/// What a lock is on, as `pg_locks` shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LockTag {
    /// A relation or advisory lock tag ([`RelTag`]).
    Rel(RelTag),
    /// A transaction's xid (`LOCKTAG_TRANSACTION`).
    Xid(TransactionId),
}

/// One holder or waiter of a lock (`LockInstanceData`, one per mode).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockInstance {
    /// 0 for a prepared transaction.
    pub pid: i32,
    pub tag: LockTag,
    pub mode: i32,
    pub granted: bool,
    /// The xid of the prepared transaction holding it (its vxid is
    /// `-1/<xid>`).
    pub prepared: Option<TransactionId>,
}

impl Cluster {
    /// `GetLockStatusData` for the backends with a pid and the prepared
    /// transactions: relation and advisory locks held and awaited, each
    /// running xid held in ExclusiveLock by its backend, and
    /// `XactLockTableWait`'s waiters wanting ShareLock on the xid.
    pub fn lock_status(&self) -> Vec<LockInstance> {
        let procs = self.locks.procs();
        let prepared = self.prepared_lock_owners();
        // (pid, prepared xid) of a lock owner
        let who = |o: &u64| match procs.get(o) {
            Some(&(pid, _)) => Some((pid, None)),
            None => prepared.get(o).map(|&x| (0, Some(x))),
        };
        let mut out = Vec::new();
        for (o, tag, mask) in self.locks.fast_locks() {
            let Some((pid, prepared)) = who(&o) else {
                continue;
            };
            for mode in (ACCESS_SHARE..=ROW_EXCLUSIVE).filter(|&m| mask & bit(m) != 0) {
                let tag = LockTag::Rel(tag);
                out.push(LockInstance {
                    pid,
                    tag,
                    mode,
                    granted: true,
                    prepared,
                });
            }
        }
        for (tag, e) in self.locks.lock().iter() {
            let tag = LockTag::Rel(*tag);
            for &(o, mask) in &e.granted {
                let Some((pid, prepared)) = who(&o) else {
                    continue;
                };
                for mode in (ACCESS_SHARE..=ACCESS_EXCLUSIVE).filter(|&m| mask & bit(m) != 0) {
                    out.push(LockInstance {
                        pid,
                        tag,
                        mode,
                        granted: true,
                        prepared,
                    });
                }
            }
            for &(o, mode) in &e.waiting {
                if let Some(&(pid, _)) = procs.get(&o) {
                    out.push(LockInstance {
                        pid,
                        tag,
                        mode,
                        granted: false,
                        prepared: None,
                    });
                }
            }
        }
        for (o, xid) in self.running_xids() {
            // a prepared transaction's subtransactions all ended: their
            // xid locks went at subcommit (xact.c CommitSubTransaction)
            if let Some((pid, prepared)) = who(&o)
                && prepared.is_none_or(|p| p == xid)
            {
                let tag = LockTag::Xid(xid);
                out.push(LockInstance {
                    pid,
                    tag,
                    mode: EXCLUSIVE,
                    granted: true,
                    prepared,
                });
            }
        }
        for &(pid, xid) in procs.values() {
            if let Some(xid) = xid {
                let tag = LockTag::Xid(xid);
                out.push(LockInstance {
                    pid,
                    tag,
                    mode: SHARE,
                    granted: false,
                    prepared: None,
                });
            }
        }
        out
    }

    /// The pids blocking backend `pid`'s lock wait (lock.c
    /// `GetBlockerStatusData` + lockfuncs.c `pg_blocking_pids`): holders
    /// of a conflicting mode (hard blocks) and waiters ahead of it wanting
    /// one (soft blocks); for a wait on an xid, the backend running it.
    /// Each pid once.
    pub fn blocking_pids(&self, pid: i32) -> Vec<i32> {
        let mut out = Vec::new();
        for e in self.waits_for().edges.remove(&pid).unwrap_or_default() {
            if !out.contains(&e.to) {
                out.push(e.to);
            }
        }
        // WaitForOlderSnapshots' VirtualXactLock waits
        let procs = self.locks.procs();
        for (o, holders) in self.locks.snapshot_waits().iter() {
            if procs.get(o).is_some_and(|p| p.0 == pid) {
                for to in holders.iter().filter_map(|h| procs.get(h).map(|p| p.0)) {
                    if to != pid && !out.contains(&to) {
                        out.push(to);
                    }
                }
            }
        }
        out
    }
}

impl Transaction {
    /// Name the backend this transaction runs in (`MyProcPid`), for
    /// `pg_locks` and `pg_blocking_pids`.
    pub fn set_pid(&self, pid: i32) {
        // replorigin_session_origin: the session's, if it set one up
        (self.origin).set((self.cluster().origins.session_origin(pid), 0, 0));
        self.cluster().locks.set_pid(self.lock_owner, pid);
    }

    /// vacuum.c `vacuum_delay_point`: a cancel ends VACUUM here; with a
    /// cost delay on, the buffers hit, read and dirtied since the last
    /// call are charged, and once the balance reaches the limit we sleep
    /// (`compute_vacuum_delay`; `capped`: at most 4 x the delay, as stock
    /// sleeps at every page; else the whole balance at once).
    // ponytail: index scans hold the buffer pool's writer lock across the
    // scan, so their delay point comes after each index (uncapped), not
    // at every page.
    pub fn vacuum_delay_point(&self, capped: bool) -> Result<()> {
        let (cancel, cost) = {
            let w = self.lock_wait.borrow();
            (w.cancel.clone(), w.vacuum_cost.clone())
        };
        if cancel.is_some_and(|c| c()) {
            return Err(error!(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            ));
        }
        let Some(v) = cost.filter(|v| v.delay_ms > 0.0 && v.limit > 0) else {
            return Ok(());
        };
        let (bal, last) = v.balance.get();
        let now = v.io.buffer_usage();
        let b = bal
            + (now.hits - last.hits) * u64::from(v.page_hit)
            + (now.reads - last.reads) * u64::from(v.page_miss)
            + (now.dirtied - last.dirtied) * u64::from(v.page_dirty);
        if b < u64::from(v.limit) {
            v.balance.set((b, now));
            return Ok(());
        }
        v.balance.set((0, now));
        let mut ms = v.delay_ms * b as f64 / f64::from(v.limit);
        if capped {
            ms = ms.min(v.delay_ms * 4.0);
        }
        // matches src/backend/commands/vacuum.c vacuum_delay_point
        let _w = self.cluster().io.wait.start(we::VACUUM_DELAY);
        std::thread::sleep(Duration::from_secs_f64(ms / 1000.0));
        Ok(())
    }

    /// proc.c ProcSleep after a deadlock check that found none: an
    /// autovacuum worker holding a lock that blocks ours is cancelled,
    /// unless its VACUUM is for wraparound
    /// (`GetBlockingAutoVacuumPgproc`, `PROC_VACUUM_FOR_WRAPAROUND`).
    fn cancel_blocking_autovacuum(
        &self,
        tag: RelTag,
        mode: i32,
        own: &[u64],
        f: &dyn Fn(i32) -> bool,
    ) {
        let c = self.cluster();
        let lt = &c.locks;
        let holders: Vec<u64> = (lt.lock().get(&tag))
            .map(|e| {
                (e.granted.iter())
                    .filter(|(o, m)| !own.contains(o) && m & CONFLICTS[mode as usize] != 0)
                    .map(|g| g.0)
                    .collect()
            })
            .unwrap_or_default();
        let procs = lt.procs();
        for o in holders {
            if let Some(&(pid, _)) = procs.get(&o)
                && !c.vacuum_for_wraparound(o)
                && f(pid)
            {
                return;
            }
        }
    }

    /// The statement position of the relation about to be locked (parse
    /// analysis); `log_lock_waits` reports it. `None` after.
    pub fn set_wait_position(&self, pos: Option<u32>) {
        self.wait_position.set(pos);
    }

    /// Set what lock waits honour from now on.
    pub fn set_lock_wait(&self, w: LockWait) {
        *self.lock_wait.borrow_mut() = w;
    }

    /// `ereport(LOG, ...)` from inside a statement: to the server log at
    /// once ([`LockWait::log`]; dropped if the session gave none).
    pub fn log_now(&self, e: PgError) {
        if let Some(log) = self.lock_wait.borrow().log.clone() {
            log(e);
        }
    }

    /// `CHECK_FOR_INTERRUPTS` for a cancel (or terminate) request.
    pub fn check_cancel(&self) -> Result<()> {
        let cancel = self.lock_wait.borrow().cancel.clone();
        if cancel.is_some_and(|c| c()) {
            return Err(error!(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            ));
        }
        Ok(())
    }

    /// `LockRelationOid`: lock relation `relid` of database `db` (0 for a
    /// shared relation) in `mode` until the transaction ends, waiting for
    /// conflicting holders. A lock not held before runs
    /// [`LockWait::accept_invalidations`]; while
    /// [`Transaction::arm_lock_retry`]'s mark holds, a changed relation
    /// (or with `any_wait`, a wait) ends in an error and a retry request
    /// instead: the caller redoes the statement on the catalogs committed
    /// meanwhile.
    // matches src/backend/storage/lmgr/lmgr.c LockRelationOid
    pub fn lock_relation(&self, db: Oid, relid: Oid, mode: i32) -> Result<Got> {
        let tag = (db, relid, 0, 0);
        let held = (self.rel_locks.borrow().iter()).any(|l| l.0 == tag && l.1 == mode);
        let got = self.acquire(tag, mode, true, 0)?;
        if held {
            return Ok(got);
        }
        let accept = self.lock_wait.borrow().accept_invalidations.clone();
        let changed = match accept {
            Some(f) => f(relid, got == Got::Waited)?,
            None => false,
        };
        self.retry_after(got, changed)
    }

    /// A wait (or a changed relation) while the retry mark holds asks for
    /// a retry.
    fn retry_after(&self, got: Got, changed: bool) -> Result<Got> {
        let asks = changed || (got == Got::Waited && self.retry_any_wait.get());
        if asks && self.retry_mark.get() == Some(self.write_mark()) {
            self.retry_wanted.set(true);
            // never reaches the client: the server runs the statement again
            return Err(error!(sqlstate::INTERNAL_ERROR, "cache lookup failed"));
        }
        Ok(got)
    }

    /// `ConditionalLockRelationOid`: [`Got::No`] instead of waiting.
    pub fn try_lock_relation(&self, db: Oid, relid: Oid, mode: i32) -> Result<Got> {
        self.acquire((db, relid, 0, 0), mode, false, 0)
    }

    /// An advisory lock (lock.c on `USER_LOCKMETHOD`) until the transaction
    /// ends: false if `wait` is off and it's not available. `peer` is the
    /// session's [`SessionLocks`] owner.
    pub fn lock_advisory(&self, tag: RelTag, mode: i32, wait: bool, peer: u64) -> Result<bool> {
        Ok(self.acquire(tag, mode, wait, peer)? != Got::No)
    }

    /// lock.c `GetAnyGrantedHeavyweightLock`, described (`DescribeLockTag`).
    pub fn any_granted_lock(&self) -> Option<Msg> {
        (self.rel_locks.borrow().first()).map(|l| describe(LockTag::Rel(l.0)))
    }

    /// The advisory locks this transaction holds.
    pub fn advisory_locks(&self) -> Vec<(RelTag, i32)> {
        (self.rel_locks.borrow().iter())
            .filter(|l| l.0.3 != 0 && l.0.3 != SPEC_TOKEN && l.0.3 != OBJECT && l.0.3 & TUPLE == 0)
            .map(|l| (l.0, l.1))
            .collect()
    }

    /// Until [`Transaction::take_lock_retry`], a relation lock taken
    /// before the statement writes anything (same command id, same
    /// nesting) asks for the statement to start over if the relation
    /// changed since the statement read the catalogs, or with `any_wait`
    /// if the lock had to wait (parse analysis and utility statements,
    /// which read data with the snapshot taken before the wait).
    pub fn arm_lock_retry(&self, any_wait: bool) {
        self.retry_mark.set(Some(self.write_mark()));
        self.retry_any_wait.set(any_wait);
        self.retry_wanted.set(false);
    }

    /// Whether a lock wait asked for the statement to start over (and it
    /// still wrote nothing); disarms.
    pub fn take_lock_retry(&self) -> bool {
        let mark = self.retry_mark.take();
        let retry = self.retry_wanted.replace(false) && mark == Some(self.write_mark());
        if !retry {
            self.inh_pins.borrow_mut().clear();
        }
        retry
    }

    /// Keep inheritance children lists (parent, children) a statement
    /// read before a lock wait that asked for a retry: the retry expands
    /// those parents to the same children (stock expands inheritance once,
    /// before waiting on the children). Kept until the statement ends.
    pub fn pin_inh_for_retry(&self, read: Vec<(Oid, Vec<Oid>)>) {
        if self.retry_wanted.get() {
            let mut m = self.inh_pins.borrow_mut();
            for (p, kids) in read {
                m.entry(p).or_insert(kids);
            }
        }
    }

    /// The lists [`Transaction::pin_inh_for_retry`] kept.
    pub fn inh_pins(&self) -> HashMap<Oid, Vec<Oid>> {
        self.inh_pins.borrow().clone()
    }

    fn acquire(&self, tag: RelTag, mode: i32, wait: bool, peer: u64) -> Result<Got> {
        if (self.rel_locks.borrow().iter()).any(|l| l.0 == tag && l.1 == mode) {
            return Ok(Got::Now);
        }
        self.count_fastpath_exceeded(tag, mode);
        // lock.c LockAcquireExtended: a relation's AccessExclusiveLock is
        // replayed on hot standbys, under an xid assigned before the lock
        // is taken (LogAccessExclusiveLockPrepare)
        let c = self.cluster();
        let depth = self.nest_level();
        let xid = match mode == ACCESS_EXCLUSIVE && tag.2 == 0 && tag.3 == 0 {
            true if c.standby_info_active()? => Some(self.assign_xid(depth)?),
            _ => None,
        };
        let got = self.acquire_as(self.lock_owner, peer, tag, mode, wait)?;
        if got != Got::No {
            self.rel_locks.borrow_mut().push((tag, mode, depth));
            if let Some(xid) = xid {
                // standby.c LogAccessExclusiveLock
                c.log(
                    &crate::standby::lock_record(&[(xid, tag.0, tag.1)], xid),
                    false,
                )?;
                self.ae_locks.set(true);
            }
        }
        Ok(got)
    }

    /// Take `tag` in `mode` for lock owner `owner` (waiting if `wait`),
    /// without recording it as this transaction's.
    fn acquire_as(&self, owner: u64, peer: u64, tag: RelTag, mode: i32, wait: bool) -> Result<Got> {
        assert!((ACCESS_SHARE..=ACCESS_EXCLUSIVE).contains(&mode));
        let lt = &self.cluster().locks;
        // lock.c LockAcquireExtended: the fast path, unless a strong lock
        // in the relation's partition is held or under way
        if owner == self.lock_owner && is_rel(tag) && weak(mode) {
            let slot =
                (self.fast_slot).get_or_init(|| lt.claim_fast(owner, &self.cluster().io.fast_hint));
            let mut l = slot.locks();
            if lt.strong_count(tag).load(Ordering::SeqCst) == 0 {
                match l.iter_mut().find(|e| e.0 == tag) {
                    Some(e) => e.1 |= bit(mode),
                    None => l.push((tag, bit(mode))),
                }
                return Ok(Got::Now);
            }
        }
        let own = lt.own(owner, peer);
        let mut m = lt.lock();
        let _strong = StrongTry::new(lt, &mut m, tag, mode);
        let e = m.entry(tag).or_default();
        let got = if !e.blocked(&own, mode, e.waiting.len()) {
            lt.grant_in(e, tag, owner, mode);
            Got::Now
        } else if !wait {
            if e.unused() {
                m.remove(&tag);
            }
            return Ok(Got::No);
        } else if let Some(err) = deadlock::simple_deadlock(lt, e, owner, &own, tag, mode) {
            if e.unused() {
                m.remove(&tag);
            }
            return Err(err);
        } else {
            e.waiting.push((owner, mode));
            let _w = self.cluster().io.wait.start(wait_event(LockTag::Rel(tag)));
            let w = self.lock_wait.borrow().clone();
            // the hook writes to the client: not under the table's mutex
            drop(m);
            w.before_wait();
            m = lt.lock();
            let mut check_at = Some(w.check_at());
            let deadline = (w.lock_timeout > 0)
                .then(|| Instant::now() + Duration::from_millis(w.lock_timeout.into()));
            let mut wl = WaitLog::new(self);
            let me = lt.pid_of(owner);
            let what = (mode, LockTag::Rel(tag));
            loop {
                let e = m.get_mut(&tag).unwrap();
                let pos = e.waiting.iter().position(|q| q.0 == owner).unwrap();
                if !e.blocked(&own, mode, pos) {
                    e.waiting.remove(pos);
                    lt.grant_in(e, tag, owner, mode);
                    break;
                }
                let err = if w.cancel.as_ref().is_some_and(|c| c()) {
                    Some(error!(
                        sqlstate::QUERY_CANCELED,
                        "canceling statement due to user request"
                    ))
                } else if deadline.is_some_and(|d| Instant::now() >= d) {
                    Some(error!(
                        sqlstate::LOCK_NOT_AVAILABLE,
                        "canceling statement due to lock timeout"
                    ))
                } else if check_at.take_if(|t| Instant::now() >= *t).is_some() {
                    // the check reads the whole lock table and may reorder
                    // this queue
                    drop(m);
                    let r = self.cluster().check_deadlock(owner);
                    if r.is_ok()
                        && let Some(f) = &w.cancel_autovacuum
                    {
                        self.cancel_blocking_autovacuum(tag, mode, &own, &**f);
                    }
                    let procs = lt.procs();
                    m = lt.lock();
                    let lists = || {
                        let e = m.get(&tag);
                        let granted = e.iter().flat_map(|e| e.granted.iter().map(|g| g.0));
                        let holders = pid_list(granted, &procs, me);
                        let waiting = e.iter().flat_map(|e| e.waiting.iter().map(|q| q.0));
                        // a deadlock victim is off the queue already
                        let waiters = pid_list(waiting, &procs, if r.is_err() { me } else { -1 });
                        (join_pids(&holders), join_pids(&waiters), holders.len())
                    };
                    match &r {
                        Ok(()) => wl.report(&w, me, WaitEvent::Check, what, lists),
                        Err(e) if e.code == sqlstate::T_R_DEADLOCK_DETECTED => {
                            wl.report(&w, me, WaitEvent::Deadlock, what, lists)
                        }
                        Err(_) => {}
                    }
                    r.err()
                } else {
                    None
                };
                if let Some(mut err) = err {
                    let e = m.get_mut(&tag).unwrap();
                    let pos = e.waiting.iter().position(|q| q.0 == owner).unwrap();
                    e.waiting.remove(pos);
                    if e.unused() {
                        m.remove(&tag);
                    }
                    drop(m);
                    // the queue moved
                    lt.wake();
                    // lock.c waitonlock_error_callback, lmgr.c DescribeLockTag
                    // (DeadLockReport runs after WaitOnLock pops it)
                    if err.code != sqlstate::T_R_DEADLOCK_DETECTED {
                        err.context = Some(Msg {
                            id: "waiting for %s on %s",
                            args: errors::args![mode_name(mode), describe(LockTag::Rel(tag))],
                        });
                    }
                    return Err(err);
                }
                // The cancel flag isn't tied to the condition variable:
                // wake now and then to look at it.
                m = lt.sleep(m, Duration::from_millis(10));
            }
            wl.report(&w, me, WaitEvent::Acquired, what, Default::default);
            Got::Waited
        };
        drop(m);
        Ok(got)
    }

    /// `WaitForLockers`: wait until the transactions holding a lock on
    /// relation `relid` that conflicts with `mode` now have released it
    /// (at their end), without queueing for the lock, so that newcomers
    /// don't wait behind us. A wait asks for a retry as in
    /// [`Transaction::lock_relation`].
    /// `peer`: the backend's session lock owner (0: none), whose locks
    /// don't count (GetLockConflicts skips the own backend's).
    // matches src/backend/storage/lmgr/lmgr.c WaitForLockers
    pub fn wait_for_lockers(&self, db: Oid, relid: Oid, mode: i32, peer: u64) -> Result<()> {
        self.wait_for_lockers_multiple(&[(db, relid)], mode, peer)
    }

    /// `WaitForLockersMultiple`: [`Self::wait_for_lockers`] on each of
    /// `rels` (`(db, relid)`), the holders all found before waiting for any.
    // matches src/backend/storage/lmgr/lmgr.c WaitForLockersMultiple
    pub fn wait_for_lockers_multiple(
        &self,
        rels: &[(Oid, Oid)],
        mode: i32,
        peer: u64,
    ) -> Result<()> {
        let got = self.wait_for_lockers_inner(rels, mode, peer)?;
        self.retry_after(got, false).map(drop)
    }

    fn wait_for_lockers_inner(&self, rels: &[(Oid, Oid)], mode: i32, peer: u64) -> Result<Got> {
        if rels.is_empty() {
            return Ok(Got::Now);
        }
        let tags: Vec<RelTag> = rels.iter().map(|&(d, r)| (d, r, 0, 0)).collect();
        let owner = self.lock_owner;
        let lt = &self.cluster().locks;
        let c = CONFLICTS[mode as usize];
        let own = lt.own(owner, peer);
        let holding = |m: &HashMap<RelTag, Entry>, among: Option<&[u64]>| -> Vec<u64> {
            let mut v: Vec<u64> = (rels.iter())
                .filter_map(|&(db, relid)| m.get(&(db, relid, 0, 0)))
                .flat_map(|e| e.granted.iter())
                .filter(|&&(o, mk)| {
                    !own.contains(&o) && mk & c != 0 && among.is_none_or(|a| a.contains(&o))
                })
                .map(|g| g.0)
                .collect();
            v.sort_unstable();
            v.dedup();
            v
        };
        let mut left = {
            // GetLockConflicts reads the fast-path slots too
            let mut m = lt.lock();
            if c & (bit(ACCESS_SHARE) | bit(ROW_SHARE) | bit(ROW_EXCLUSIVE)) != 0 {
                tags.iter().for_each(|&t| lt.transfer_fast(&mut m, t));
            }
            holding(&m, None)
        };
        if left.is_empty() {
            return Ok(Got::Now);
        }
        struct Registered<'a>(&'a LockTable, u64);
        impl Drop for Registered<'_> {
            fn drop(&mut self) {
                self.0.lockers_waits().remove(&self.1);
            }
        }
        lt.lockers_waits().insert(owner, (tags, mode, left.clone()));
        let _registered = Registered(lt, owner);
        // WaitForLockers sleeps in VirtualXactLock
        let _w = self.cluster().io.wait.start(we::LOCK_VIRTUALXID);
        let w = self.lock_wait.borrow().clone();
        w.before_wait();
        let mut check_at = Some(w.check_at());
        let deadline = (w.lock_timeout > 0)
            .then(|| Instant::now() + Duration::from_millis(w.lock_timeout.into()));
        loop {
            let m = lt.lock();
            left = holding(&m, Some(&left));
            if left.is_empty() {
                return Ok(Got::Waited);
            }
            if w.cancel.as_ref().is_some_and(|c| c()) {
                return Err(error!(
                    sqlstate::QUERY_CANCELED,
                    "canceling statement due to user request"
                ));
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(error!(
                    sqlstate::LOCK_NOT_AVAILABLE,
                    "canceling statement due to lock timeout"
                ));
            }
            if check_at.take_if(|t| Instant::now() >= *t).is_some() {
                drop(m);
                self.cluster().check_deadlock(owner)?;
                continue;
            }
            // wake now and then for the cancel flag
            drop(lt.sleep(m, Duration::from_millis(10)));
        }
    }

    /// `WaitForOlderSnapshots`: wait until each other transaction that may
    /// hold a snapshot older than `limit` (its xmin precedes or equals it)
    /// has ended (`VirtualXactLock` on each); honours cancel and
    /// `lock_timeout` like a lock wait.
    // matches src/backend/commands/indexcmds.c WaitForOlderSnapshots
    // ponytail: polls, shown in pg_blocking_pids but not in pg_locks nor
    // the deadlock check.
    pub fn wait_for_older_snapshots(&self, limit: TransactionId) -> Result<()> {
        let c = self.cluster();
        let mut left = c.snapshot_holders(limit, self.lock_owner, self.db.get());
        if left.is_empty() {
            return Ok(());
        }
        struct Registered<'a>(&'a LockTable, u64);
        impl Drop for Registered<'_> {
            fn drop(&mut self) {
                self.0.snapshot_waits().remove(&self.1);
            }
        }
        let register = |left: &[(u64, u64)]| {
            let holders = left.iter().map(|v| v.0).collect();
            c.locks.snapshot_waits().insert(self.lock_owner, holders);
        };
        register(&left);
        let _registered = Registered(&c.locks, self.lock_owner);
        let _w = c.io.wait.start(we::LOCK_VIRTUALXID);
        let w = self.lock_wait.borrow().clone();
        w.before_wait();
        let deadline = (w.lock_timeout > 0)
            .then(|| Instant::now() + Duration::from_millis(w.lock_timeout.into()));
        loop {
            let now = c.snapshot_holders(limit, self.lock_owner, self.db.get());
            left.retain(|v| now.contains(v));
            if left.is_empty() {
                return Ok(());
            }
            register(&left);
            if w.cancel.as_ref().is_some_and(|c| c()) {
                return Err(error!(
                    sqlstate::QUERY_CANCELED,
                    "canceling statement due to user request"
                ));
            }
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(error!(
                    sqlstate::LOCK_NOT_AVAILABLE,
                    "canceling statement due to lock timeout"
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Release the relation locks taken at nest level `depth` or deeper:
    /// `LockReleaseAll` at transaction end with 0, a subtransaction
    /// abort's `ResourceOwnerRelease` with its level.
    pub(crate) fn release_locks(&self, depth: usize) {
        let mut mine = Vec::new();
        self.rel_locks.borrow_mut().retain(|l| {
            if l.2 >= depth {
                mine.push((l.0, l.1));
            }
            l.2 < depth
        });
        if !mine.is_empty() {
            let fast = self.fast_slot.get().map(|s| &**s);
            self.cluster().locks.release(self.lock_owner, fast, &mine);
        }
    }

    /// A committed subtransaction's locks become its parent's (each
    /// `(tag, mode)` is listed once, at the level that took it first).
    pub(crate) fn locks_to_parent(&self, depth: usize) {
        for l in self.rel_locks.borrow_mut().iter_mut() {
            if l.2 == depth {
                l.2 = depth - 1;
            }
        }
    }

    /// `SpeculativeInsertionLockAcquire`: a new token (never 0) of this
    /// transaction's current xid, held in ExclusiveLock until
    /// [`Transaction::spec_lock_release`] (or the (sub)transaction ends).
    pub fn spec_lock_acquire(&self) -> Result<u32> {
        let xid = self.xid()?;
        let next = &self.cluster().locks.spec_token;
        let token = loop {
            let t = next.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            if t != 0 {
                break t;
            }
        };
        self.acquire((xid, token, 0, SPEC_TOKEN), EXCLUSIVE, true, 0)?;
        Ok(token)
    }

    /// `SpeculativeInsertionLockRelease`: wake those waiting for `token`.
    pub fn spec_lock_release(&self, token: u32) -> Result<()> {
        let tag = (self.xid()?, token, 0, SPEC_TOKEN);
        (self.rel_locks.borrow_mut()).retain(|l| (l.0, l.1) != (tag, EXCLUSIVE));
        self.cluster()
            .locks
            .release(self.lock_owner, None, &[(tag, EXCLUSIVE)]);
        Ok(())
    }

    /// `SpeculativeInsertionWait`: wait until transaction `xid` has
    /// finished or abandoned the speculative insertion of `token`.
    pub fn spec_wait(&self, xid: TransactionId, token: u32) -> Result<()> {
        let tag = (xid, token, 0, SPEC_TOKEN);
        self.acquire_as(self.lock_owner, 0, tag, SHARE, true)?;
        self.cluster()
            .locks
            .release(self.lock_owner, None, &[(tag, SHARE)]);
        Ok(())
    }

    /// lmgr.c `LockDatabaseObject` (`db` = this database) and
    /// `LockSharedObject` (`db` 0): lock object `objid` of catalog
    /// `classid` in `mode` until the transaction ends. A wait asks for a
    /// retry as in [`Transaction::lock_relation`] (stock's
    /// `AcceptInvalidationMessages` after the lock) if `retry` is set;
    /// otherwise the caller rereads what it needs.
    pub fn lock_object(
        &self,
        db: Oid,
        classid: Oid,
        objid: Oid,
        mode: i32,
        retry: bool,
    ) -> Result<Got> {
        let got = self.acquire((db, classid, objid, OBJECT), mode, true, 0)?;
        if retry {
            self.retry_after(got, false)
        } else {
            Ok(got)
        }
    }

    /// lmgr.c `LockTuple` / `ConditionalLockTuple` (`wait` off): lock
    /// tuple `tid` of relation `relnode` (its relfilenode) of `db` in
    /// `mode` until [`Transaction::tuple_unlock`] or the (sub)transaction's
    /// end. Already held: [`Got::Now`].
    pub fn tuple_lock(
        &self,
        db: Oid,
        relnode: Oid,
        tid: Tid,
        mode: i32,
        wait: bool,
    ) -> Result<Got> {
        self.acquire(tuple_tag(db, relnode, tid), mode, wait, 0)
    }

    /// Whether this transaction holds the tuple lock in `mode`.
    pub fn holds_tuple_lock(&self, db: Oid, relnode: Oid, tid: Tid, mode: i32) -> bool {
        let tag = tuple_tag(db, relnode, tid);
        (self.rel_locks.borrow().iter()).any(|l| (l.0, l.1) == (tag, mode))
    }

    /// lmgr.c `UnlockTuple`.
    pub fn tuple_unlock(&self, db: Oid, relnode: Oid, tid: Tid, mode: i32) {
        self.unlock_tag(tuple_tag(db, relnode, tid), mode);
    }

    /// lmgr.c `UnlockDatabaseObject` / `UnlockSharedObject`.
    pub fn unlock_object(&self, db: Oid, classid: Oid, objid: Oid, mode: i32) {
        self.unlock_tag((db, classid, objid, OBJECT), mode);
    }

    /// `LockRelease` of a lock this transaction holds.
    fn unlock_tag(&self, tag: RelTag, mode: i32) {
        let mut held = self.rel_locks.borrow_mut();
        if let Some(i) = held.iter().position(|l| (l.0, l.1) == (tag, mode)) {
            held.remove(i);
            drop(held);
            self.cluster()
                .locks
                .release(self.lock_owner, None, &[(tag, mode)]);
        }
    }

    /// Whether this transaction holds an object lock at least as strong as
    /// `mode` (lock.c `LockHeldByMe` with `orstronger`).
    pub fn holds_object_lock(&self, db: Oid, classid: Oid, objid: Oid, mode: i32) -> bool {
        let tag = (db, classid, objid, OBJECT);
        (self.rel_locks.borrow().iter()).any(|l| l.0 == tag && l.1 >= mode)
    }

    /// The object locks this transaction holds, for `pg_locks`.
    pub fn object_locks(&self) -> Vec<(RelTag, i32)> {
        (self.rel_locks.borrow().iter())
            .filter(|l| l.0.3 == OBJECT)
            .map(|l| (l.0, l.1))
            .collect()
    }

    /// The relation locks this transaction holds, `(db, relid, mode)`, for `pg_locks`.
    pub fn relation_locks(&self) -> Vec<(Oid, Oid, i32)> {
        (self.rel_locks.borrow().iter())
            .filter(|l| l.0.2 == 0 && l.0.3 == 0)
            .map(|l| (l.0.0, l.0.1, l.1))
            .collect()
    }

    /// Whether this transaction holds relation `relid` of `db` in `mode`.
    pub fn holds_relation_lock(&self, db: Oid, relid: Oid, mode: i32) -> bool {
        (self.rel_locks.borrow().iter()).any(|l| l.0 == (db, relid, 0, 0) && l.1 == mode)
    }
}

/// A tuple lock's tag.
fn tuple_tag(db: Oid, relnode: Oid, tid: Tid) -> RelTag {
    (db, relnode, tid.0, TUPLE | tid.1)
}

/// A session's advisory locks (`pg_advisory_lock`): held, counted per
/// request, across transactions until unlocked or the session ends.
pub struct SessionLocks {
    cluster: std::sync::Arc<Cluster>,
    owner: u64,
    held: std::cell::RefCell<Vec<(RelTag, i32, u32)>>,
}

impl SessionLocks {
    /// The advisory locks of the session with backend pid `pid`.
    pub fn new(cluster: &std::sync::Arc<Cluster>, pid: i32) -> SessionLocks {
        let owner = cluster.locks.new_owner();
        cluster.locks.set_pid(owner, pid);
        SessionLocks {
            cluster: cluster.clone(),
            owner,
            held: Default::default(),
        }
    }

    /// The lock owner id (the `peer` of [`Transaction::lock_advisory`]).
    pub fn owner(&self) -> u64 {
        self.owner
    }

    /// Take (or count another request for) `tag`; false if `wait` is off
    /// and it's not available. Waits honour `x`'s cancel and `lock_timeout`.
    pub fn lock(&self, x: &Transaction, tag: RelTag, mode: i32, wait: bool) -> Result<bool> {
        let mut held = self.held.borrow_mut();
        if let Some(h) = held.iter_mut().find(|h| h.0 == tag && h.1 == mode) {
            h.2 += 1;
            return Ok(true);
        }
        if x.acquire_as(self.owner, x.lock_owner, tag, mode, wait)? == Got::No {
            return Ok(false);
        }
        held.push((tag, mode, 1));
        Ok(true)
    }

    /// `pg_advisory_unlock`: false if not held.
    pub fn unlock(&self, tag: RelTag, mode: i32) -> bool {
        let mut held = self.held.borrow_mut();
        let Some(i) = held.iter().position(|h| h.0 == tag && h.1 == mode) else {
            return false;
        };
        held[i].2 -= 1;
        if held[i].2 == 0 {
            held.remove(i);
            self.cluster.locks.release(self.owner, None, &[(tag, mode)]);
        }
        true
    }

    /// `pg_advisory_unlock_all` (and the session's end).
    pub fn unlock_all(&self) {
        let all: Vec<_> = self.held.take().into_iter().map(|h| (h.0, h.1)).collect();
        if !all.is_empty() {
            self.cluster.locks.release(self.owner, None, &all);
        }
    }

    pub fn held(&self) -> Vec<(RelTag, i32)> {
        (self.held.borrow().iter()).map(|h| (h.0, h.1)).collect()
    }

    /// One held session lock, described (`DescribeLockTag`).
    pub fn any_held(&self) -> Option<Msg> {
        (self.held.borrow().first()).map(|h| describe(LockTag::Rel(h.0)))
    }
}

impl Drop for SessionLocks {
    fn drop(&mut self) {
        self.unlock_all();
        self.cluster.locks.forget_owner(self.owner);
    }
}
