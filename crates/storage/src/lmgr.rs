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
//! Not here yet: tuple locks that queue waiters fairly, other lock tags,
//! deadlock detection (a deadlock waits until `lock_timeout` or a cancel).

use crate::{Cluster, Oid, Result, Tid, Transaction, TransactionId};
use errors::{Msg, PgError, error, sqlstate};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
}

impl Wait<'_> {
    fn context(&self, oper: Oper, tid: Tid) -> Msg {
        // matches src/backend/storage/lmgr/lmgr.c XactLockTableWaitErrorCb
        let id = match oper {
            Oper::Update => "while updating tuple (%u,%u) in relation \"%s\"",
            Oper::Delete => "while deleting tuple (%u,%u) in relation \"%s\"",
            Oper::Lock => "while locking tuple (%u,%u) in relation \"%s\"",
            Oper::InsertIndex => "while inserting index tuple (%u,%u) in relation \"%s\"",
        };
        Msg {
            id,
            args: errors::args![tid.0, tid.1 as u32, self.rel],
        }
    }
}

impl Cluster {
    /// `XactLockTableWait`: block until `xid` is no longer running. A query
    /// cancel or `lock_timeout` ends the wait with stock's errors.
    pub fn xact_wait(&self, xid: TransactionId, w: &Wait, oper: Oper, tid: Tid) -> Result<()> {
        let deadline = (w.lock_timeout > 0)
            .then(|| Instant::now() + Duration::from_millis(w.lock_timeout.into()));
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
            e.context = Some(Msg {
                id: "%s\n%s",
                args: errors::args![waiting, w.context(oper, tid)],
            });
            Err(e)
        };
        loop {
            if !self.xid_in_progress(xid) {
                return Ok(());
            }
            if w.cancel.load(Ordering::Relaxed) {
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
            // The cancel flag isn't tied to the condition variable: wake
            // now and then to look at it.
            let st = self.transam.lock();
            let _ = self
                .transam
                .ended
                .wait_timeout(st, Duration::from_millis(10));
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

/// A relation lock's tag (`SET_LOCKTAG_RELATION`): database (0 for a
/// shared relation), relation.
pub type RelTag = (Oid, Oid);

/// The shared lock table (`LockMethodLockHash` for relation tags).
#[derive(Default, Debug)]
pub(crate) struct LockTable {
    map: Mutex<HashMap<RelTag, Entry>>,
    changed: Condvar,
    next_owner: AtomicU64,
}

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

    /// Whether `owner` must wait for `mode`: someone else holds a
    /// conflicting mode, or (lock.c's `waitMask` test) one of the first
    /// `ahead` waiters wants one. An owner already holding a lock here
    /// goes ahead of the queue (ProcSleep puts it before the waiters its
    /// locks block).
    fn blocked(&self, owner: u64, mode: i32, ahead: usize) -> bool {
        let c = CONFLICTS[mode as usize];
        self.granted.iter().any(|&(o, m)| o != owner && m & c != 0)
            || (self.held_by(owner) == 0
                && self.waiting[..ahead]
                    .iter()
                    .any(|&(o, m)| o != owner && bit(m) & c != 0))
    }

    fn grant(&mut self, owner: u64, mode: i32) {
        match self.granted.iter_mut().find(|g| g.0 == owner) {
            Some(g) => g.1 |= bit(mode),
            None => self.granted.push((owner, bit(mode))),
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

    pub(crate) fn new_owner(&self) -> u64 {
        self.next_owner.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn release(&self, owner: u64, locks: &[(RelTag, i32)]) {
        let mut m = self.lock();
        for &(tag, mode) in locks {
            let Some(e) = m.get_mut(&tag) else { continue };
            if let Some(g) = e.granted.iter_mut().find(|g| g.0 == owner) {
                g.1 &= !bit(mode);
            }
            e.granted.retain(|g| g.1 != 0);
            if e.unused() {
                m.remove(&tag);
            }
        }
        drop(m);
        self.changed.notify_all();
    }
}

/// What a lock wait honours: the session's cancel request (also set by
/// `statement_timeout`) and `lock_timeout` in ms (0: none).
#[derive(Clone, Default)]
pub struct LockWait {
    pub cancel: Option<std::rc::Rc<dyn Fn() -> bool>>,
    pub lock_timeout: u32,
}

/// What a statement has written so far: command id and whether it's
/// used, nest level, files made or dropped.
pub(crate) type WriteMark = (crate::CommandId, bool, usize, usize);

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

impl Transaction {
    /// Set what lock waits honour from now on.
    pub fn set_lock_wait(&self, w: LockWait) {
        *self.lock_wait.borrow_mut() = w;
    }

    /// `LockRelationOid`: lock relation `relid` of database `db` (0 for a
    /// shared relation) in `mode` until the transaction ends, waiting for
    /// conflicting holders. A wait while [`Transaction::arm_lock_retry`]'s
    /// mark holds ends in an error and a retry request instead: the
    /// caller redoes the statement on the catalogs the holder committed
    /// (stock's `AcceptInvalidationMessages` after the lock).
    pub fn lock_relation(&self, db: Oid, relid: Oid, mode: i32) -> Result<Got> {
        let got = self.acquire((db, relid), mode, true)?;
        if got == Got::Waited && self.retry_mark.get() == Some(self.write_mark()) {
            self.retry_wanted.set(true);
            // never reaches the client: the server runs the statement again
            return Err(error!(sqlstate::INTERNAL_ERROR, "cache lookup failed"));
        }
        Ok(got)
    }

    /// `ConditionalLockRelationOid`: [`Got::No`] instead of waiting.
    pub fn try_lock_relation(&self, db: Oid, relid: Oid, mode: i32) -> Result<Got> {
        self.acquire((db, relid), mode, false)
    }

    /// Until [`Transaction::take_lock_retry`], a lock wait before the
    /// statement writes anything (same command id, same nesting) asks for
    /// the statement to start over.
    pub fn arm_lock_retry(&self) {
        // (with the command id already used, writes wouldn't show)
        let m = self.write_mark();
        self.retry_mark.set((!m.1).then_some(m));
        self.retry_wanted.set(false);
    }

    /// Whether a lock wait asked for the statement to start over (and it
    /// still wrote nothing); disarms.
    pub fn take_lock_retry(&self) -> bool {
        let mark = self.retry_mark.take();
        self.retry_wanted.replace(false) && mark == Some(self.write_mark())
    }

    fn acquire(&self, tag: RelTag, mode: i32, wait: bool) -> Result<Got> {
        assert!((ACCESS_SHARE..=ACCESS_EXCLUSIVE).contains(&mode));
        if (self.rel_locks.borrow().iter()).any(|l| l.0 == tag && l.1 == mode) {
            return Ok(Got::Now);
        }
        let lt = &self.cluster().locks;
        let owner = self.lock_owner;
        let mut m = lt.lock();
        let e = m.entry(tag).or_default();
        let got = if !e.blocked(owner, mode, e.waiting.len()) {
            e.grant(owner, mode);
            Got::Now
        } else if !wait {
            if e.unused() {
                m.remove(&tag);
            }
            return Ok(Got::No);
        } else {
            e.waiting.push((owner, mode));
            let w = self.lock_wait.borrow().clone();
            let deadline = (w.lock_timeout > 0)
                .then(|| Instant::now() + Duration::from_millis(w.lock_timeout.into()));
            loop {
                let e = m.get_mut(&tag).unwrap();
                let pos = e.waiting.iter().position(|q| q.0 == owner).unwrap();
                if !e.blocked(owner, mode, pos) {
                    e.waiting.remove(pos);
                    e.grant(owner, mode);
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
                } else {
                    None
                };
                if let Some(mut err) = err {
                    e.waiting.remove(pos);
                    if e.unused() {
                        m.remove(&tag);
                    }
                    drop(m);
                    // the queue moved
                    lt.changed.notify_all();
                    // lock.c waitonlock_error_callback, lmgr.c DescribeLockTag
                    err.context = Some(Msg {
                        id: "waiting for %s on %s",
                        args: errors::args![
                            mode_name(mode),
                            Msg {
                                id: "relation %u of database %u",
                                args: errors::args![tag.1, tag.0],
                            }
                        ],
                    });
                    return Err(err);
                }
                // The cancel flag isn't tied to the condition variable:
                // wake now and then to look at it.
                m = (lt.changed.wait_timeout(m, Duration::from_millis(10)))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            Got::Waited
        };
        drop(m);
        let depth = self.nest_level();
        self.rel_locks.borrow_mut().push((tag, mode, depth));
        Ok(got)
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
            self.cluster().locks.release(self.lock_owner, &mine);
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

    /// Whether this transaction holds relation `relid` of `db` in `mode`.
    pub fn holds_relation_lock(&self, db: Oid, relid: Oid, mode: i32) -> bool {
        (self.rel_locks.borrow().iter()).any(|l| l.0 == (db, relid) && l.1 == mode)
    }
}
