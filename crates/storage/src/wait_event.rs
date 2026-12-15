//! Wait events (src/include/utils/wait_event.h, wait_event.c): what a
//! process is blocked on, for `pg_stat_activity.wait_event_type` /
//! `wait_event`. Stock keeps a `uint32` per backend in shared memory
//! (`my_wait_event_info`) that `pgstat_report_wait_start` / `_end` store
//! to; ours is a [`WaitSlot`] the backend's status entry shares, set with
//! a relaxed store and reset when the [`WaitGuard`] drops.

mod names;

pub use names::WAIT_EVENTS;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// One wait event: its index in [`WAIT_EVENTS`] plus one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitEvent(u32);

const fn eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

impl WaitEvent {
    /// The event `name` of type `ty` (a compile error if there is none).
    pub const fn of(ty: &str, name: &str) -> WaitEvent {
        let mut i = 0;
        while i < WAIT_EVENTS.len() {
            if eq(WAIT_EVENTS[i].0, ty) && eq(WAIT_EVENTS[i].1, name) {
                return WaitEvent(i as u32 + 1);
            }
            i += 1;
        }
        panic!("unknown wait event")
    }

    /// The event `name` of type `ty`, if there is one.
    pub fn lookup(ty: &str, name: &str) -> Option<WaitEvent> {
        (WAIT_EVENTS.iter().position(|e| e.0 == ty && e.1 == name)).map(|i| WaitEvent(i as u32 + 1))
    }

    /// (`wait_event_type`, `wait_event`).
    pub fn names(self) -> (&'static str, &'static str) {
        let e = &WAIT_EVENTS[self.0 as usize - 1];
        (e.0, e.1)
    }
}

/// A process's current wait event, shared with its status entry
/// (`PgBackendStatus`/`PGPROC.wait_event_info`). Clones share it.
#[derive(Clone, Default, Debug)]
pub struct WaitSlot(Arc<AtomicU32>);

impl WaitSlot {
    /// `pgstat_report_wait_start`; the guard's drop is `_end`.
    #[inline]
    pub fn start(&self, e: WaitEvent) -> WaitGuard<'_> {
        self.0.store(e.0, Ordering::Relaxed);
        WaitGuard(self)
    }

    /// The event being waited on, if any.
    pub fn get(&self) -> Option<WaitEvent> {
        match self.0.load(Ordering::Relaxed) {
            0 => None,
            n => Some(WaitEvent(n)),
        }
    }
}

/// Ends the wait [`WaitSlot::start`] began (`pgstat_report_wait_end`).
pub struct WaitGuard<'a>(&'a WaitSlot);

impl Drop for WaitGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.0.0.store(0, Ordering::Relaxed);
    }
}

macro_rules! events {
    ($($id:ident = $ty:literal $name:literal;)*) => {
        $(pub const $id: WaitEvent = WaitEvent::of($ty, $name);)*
    };
}

// wait_event_names.txt
events! {
    ARCHIVER_MAIN = "Activity" "ArchiverMain";
    AUTOVACUUM_MAIN = "Activity" "AutovacuumMain";
    BGWRITER_HIBERNATE = "Activity" "BgwriterHibernate";
    BGWRITER_MAIN = "Activity" "BgwriterMain";
    CHECKPOINTER_MAIN = "Activity" "CheckpointerMain";
    LOGICAL_APPLY_MAIN = "Activity" "LogicalApplyMain";
    LOGICAL_LAUNCHER_MAIN = "Activity" "LogicalLauncherMain";
    LOGICAL_PARALLEL_APPLY_MAIN = "Activity" "LogicalParallelApplyMain";
    RECOVERY_WAL_STREAM = "Activity" "RecoveryWalStream";
    SYSLOGGER_MAIN = "Activity" "SysloggerMain";
    WAL_RECEIVER_MAIN = "Activity" "WalReceiverMain";
    WAL_SENDER_MAIN = "Activity" "WalSenderMain";
    WAL_WRITER_MAIN = "Activity" "WalWriterMain";
    CLIENT_READ = "Client" "ClientRead";
    CLIENT_WRITE = "Client" "ClientWrite";
    WAL_SENDER_WAIT_FOR_WAL = "Client" "WalSenderWaitForWal";
    WAL_SENDER_WRITE_DATA = "Client" "WalSenderWriteData";
    LOGICAL_APPLY_SEND_DATA = "IPC" "LogicalApplySendData";
    LOGICAL_PARALLEL_APPLY_STATE_CHANGE = "IPC" "LogicalParallelApplyStateChange";
    LOGICAL_SYNC_STATE_CHANGE = "IPC" "LogicalSyncStateChange";
    SYNC_REP = "IPC" "SyncRep";
    WAIT_FOR_WAL_REPLAY = "IPC" "WaitForWalReplay";
    WAIT_FOR_WAL_FLUSH = "IPC" "WaitForWalFlush";
    WAIT_FOR_WAL_WRITE = "IPC" "WaitForWalWrite";
    WAL_RECEIVER_WAIT_START = "IPC" "WalReceiverWaitStart";
    SAFE_SNAPSHOT = "IPC" "SafeSnapshot";
    CHECKPOINT_WRITE_DELAY = "Timeout" "CheckpointWriteDelay";
    PG_SLEEP = "Timeout" "PgSleep";
    COMMIT_DELAY = "Timeout" "CommitDelay";
    VACUUM_DELAY = "Timeout" "VacuumDelay";
    RECOVERY_APPLY_DELAY = "Timeout" "RecoveryApplyDelay";
    DATA_FILE_READ = "IO" "DataFileRead";
    DATA_FILE_WRITE = "IO" "DataFileWrite";
    DATA_FILE_EXTEND = "IO" "DataFileExtend";
    DATA_FILE_SYNC = "IO" "DataFileSync";
    WAL_WRITE = "IO" "WalWrite";
    WAL_SYNC = "IO" "WalSync";
    LOCK_RELATION = "Lock" "relation";
    LOCK_TUPLE = "Lock" "tuple";
    LOCK_TRANSACTIONID = "Lock" "transactionid";
    LOCK_SPECTOKEN = "Lock" "spectoken";
    LOCK_OBJECT = "Lock" "object";
    LOCK_ADVISORY = "Lock" "advisory";
    LOCK_VIRTUALXID = "Lock" "virtualxid";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot() {
        let s = WaitSlot::default();
        let t = s.clone();
        {
            let _w = s.start(PG_SLEEP);
            assert_eq!(t.get().map(WaitEvent::names), Some(("Timeout", "PgSleep")));
        }
        assert_eq!(t.get(), None);
        assert_eq!(LOCK_RELATION.names(), ("Lock", "relation"));
    }
}
