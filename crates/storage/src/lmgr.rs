//! Waiting for another transaction to end (src/backend/storage/lmgr/lmgr.c
//! `XactLockTableWait`). Stock takes a share lock on the xid's lock tag;
//! we block on the cluster's end-of-transaction condition variable until
//! the xid leaves the running set. A subtransaction's xid counts as running
//! until its top transaction ends (or it aborts), which is where stock ends
//! up after `SubTransGetTopmostTransaction`.
//!
//! Not here yet: the heavyweight lock manager (tuple locks that queue
//! waiters fairly, table locks) and deadlock detection.

use crate::{Cluster, Result, Tid, TransactionId};
use errors::{Msg, PgError, error, sqlstate};
use std::sync::atomic::{AtomicBool, Ordering};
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
