//! Replication progress tracking (replication/logical/origin.c): each
//! replication origin's last remote commit LSN and the local commit that
//! applied it, in shared memory, saved to `pg_logical/replorigin_checkpoint`
//! at checkpoints and replayed from WAL (`XLOG_REPLORIGIN_SET` / `_DROP`
//! and commit records carrying an origin) after a crash. The origins'
//! names are the `pg_replication_origin` catalog's (the query crate's).
// ponytail: max_active_replication_origins isn't enforced; states live in
// a Vec scanned linearly.

use crate::xlog::{Lsn, Record};
use crate::{Result, Smgr};
use errors::{error, sqlstate};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// `RM_REPLORIGIN_ID`.
pub const RM_REPLORIGIN_ID: u8 = 19;
/// `XLOG_REPLORIGIN_SET` / `XLOG_REPLORIGIN_DROP`.
const SET: u8 = 0x00;
const DROP: u8 = 0x10;
/// `REPLICATION_STATE_MAGIC`.
const MAGIC: u32 = 0x1257_DADE;
const FILE: &str = "pg_logical/replorigin_checkpoint";

/// `ReplicationState`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub id: u16,
    pub remote_lsn: Lsn,
    pub local_lsn: Lsn,
    /// The backend that set it up as its session's origin (0: none).
    pub acquired_by: i32,
}

/// The cluster's replication states.
#[derive(Debug, Default)]
pub struct Origins {
    st: Mutex<Vec<State>>,
}

fn lk(m: &Mutex<Vec<State>>) -> std::sync::MutexGuard<'_, Vec<State>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Origins {
    /// `StartupReplicationOrigin`: the states of the last checkpoint.
    pub fn load(smgr: &Smgr) -> Result<Origins> {
        let o = Origins::default();
        let Ok(b) = smgr.read_file_all(FILE) else {
            return Ok(o);
        };
        let bad = || {
            error!(
                sqlstate::DATA_CORRUPTED,
                "replication checkpoint has wrong magic %u instead of %u",
                b.get(..4)
                    .map_or(0, |m| u32::from_le_bytes(m.try_into().unwrap())),
                MAGIC
            )
        };
        if b.len() < 8 || u32::from_le_bytes(b[..4].try_into().unwrap()) != MAGIC {
            return Err(bad());
        }
        let body = &b[..b.len() - 4];
        let crc = u32::from_le_bytes(b[b.len() - 4..].try_into().unwrap());
        if crate::crc32c_parts(&[body]) != crc {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "replication slot checkpoint has wrong checksum %u, expected %u",
                crate::crc32c_parts(&[body]),
                crc
            ));
        }
        let mut v = lk(&o.st);
        for e in body[4..].as_chunks::<16>().0 {
            v.push(State {
                id: u16::from_le_bytes(e[..2].try_into().unwrap()),
                remote_lsn: u64::from_le_bytes(e[8..16].try_into().unwrap()),
                ..Default::default()
            });
        }
        drop(v);
        Ok(o)
    }

    /// `CheckPointReplicationOrigin`.
    pub fn checkpoint(&self, smgr: &Smgr) -> Result<()> {
        let mut b = MAGIC.to_le_bytes().to_vec();
        for s in lk(&self.st).iter() {
            // ReplicationStateOnDisk: roident, padding, remote_lsn
            b.extend_from_slice(&s.id.to_le_bytes());
            b.extend_from_slice(&[0; 6]);
            b.extend_from_slice(&s.remote_lsn.to_le_bytes());
        }
        let crc = crate::crc32c_parts(&[&b]);
        b.extend_from_slice(&crc.to_le_bytes());
        if !smgr.dir_exists("pg_logical") {
            smgr.create_dir("pg_logical")?;
        }
        smgr.replace_file(&format!("{FILE}.tmp"), FILE, &b)
    }

    /// `replorigin_advance`: `remote` and `local` (0: unchanged) for
    /// origin `id`; backwards only with `go_backward`.
    pub fn advance(&self, id: u16, remote: Lsn, local: Lsn, go_backward: bool) {
        let mut v = lk(&self.st);
        let i = match v.iter().position(|s| s.id == id) {
            Some(i) => i,
            None => {
                v.push(State {
                    id,
                    ..Default::default()
                });
                v.len() - 1
            }
        };
        let s = &mut v[i];
        if go_backward || remote > s.remote_lsn {
            s.remote_lsn = remote;
        }
        if local != 0 && (go_backward || local > s.local_lsn) {
            s.local_lsn = local;
        }
    }

    /// The state of origin `id`, if it has one.
    pub fn get(&self, id: u16) -> Option<State> {
        lk(&self.st).iter().find(|s| s.id == id).copied()
    }

    /// Every state (`pg_show_replication_origin_status`).
    pub fn list(&self) -> Vec<State> {
        lk(&self.st).clone()
    }

    /// `replorigin_session_setup`: backend `pid` replays from origin
    /// `id`; `acquired_by` (non-zero): only if that backend has it already.
    pub fn acquire(&self, id: u16, pid: i32, acquired_by: i32) -> Result<()> {
        let mut v = lk(&self.st);
        let i = v.iter().position(|s| s.id == id);
        if let Some(i) = i
            && v[i].acquired_by != 0
            && v[i].acquired_by != acquired_by
        {
            return Err(error!(
                sqlstate::OBJECT_IN_USE,
                "replication origin with ID %d is already active for PID %d",
                id as i32,
                v[i].acquired_by
            ));
        }
        if acquired_by != 0 && i.is_none_or(|i| v[i].acquired_by != acquired_by) {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot use PID %d for inactive replication origin with ID %d",
                acquired_by,
                id as i32
            ));
        }
        match i {
            Some(i) if acquired_by == 0 => v[i].acquired_by = pid,
            Some(_) => {}
            None => v.push(State {
                id,
                acquired_by: pid,
                ..Default::default()
            }),
        }
        Ok(())
    }

    /// The origin backend `pid` set up for its session (0: none).
    pub fn session_origin(&self, pid: i32) -> u16 {
        (lk(&self.st).iter())
            .find(|s| s.acquired_by == pid)
            .map_or(0, |s| s.id)
    }

    /// `ReplicationOriginExitCleanup`: what backend `pid` set up goes.
    pub fn release_all(&self, pid: i32) {
        for s in lk(&self.st).iter_mut() {
            if s.acquired_by == pid {
                s.acquired_by = 0;
            }
        }
    }

    /// `replorigin_session_reset`.
    pub fn release(&self, id: u16, pid: i32) {
        for s in lk(&self.st).iter_mut() {
            if s.id == id && s.acquired_by == pid {
                s.acquired_by = 0;
            }
        }
    }

    /// `replorigin_state_clear`: fails if a backend has it set up.
    pub fn clear(&self, id: u16) -> Result<()> {
        let mut v = lk(&self.st);
        if let Some(s) = v.iter().find(|s| s.id == id && s.acquired_by != 0) {
            return Err(error!(
                sqlstate::OBJECT_IN_USE,
                "could not drop replication origin with ID %d, in use by PID %d",
                id as i32,
                s.acquired_by
            ));
        }
        v.retain(|s| s.id != id);
        Ok(())
    }

    /// `replorigin_redo`; `false`: not one of its records.
    pub(crate) fn redo(&self, r: &crate::xlogreader::Rec) -> bool {
        let m = &r.main;
        match r.op() {
            SET if m.len() >= 11 => {
                let remote = u64::from_le_bytes(m[..8].try_into().unwrap());
                let id = u16::from_le_bytes(m[8..10].try_into().unwrap());
                self.advance(id, remote, r.end, m[10] != 0);
                true
            }
            DROP if m.len() >= 2 => {
                let id = u16::from_le_bytes(m[..2].try_into().unwrap());
                lk(&self.st).retain(|s| s.id != id);
                true
            }
            _ => false,
        }
    }
}

impl crate::Cluster {
    /// `replorigin_advance(..., wal_log = true)` of an origin no session
    /// has set up: its remote LSN to `remote`.
    pub fn origin_advance_logged(&self, id: u16, remote: Lsn, go_backward: bool) -> Result<()> {
        if let Some(s) = self.origins.get(id).filter(|s| s.acquired_by != 0) {
            return Err(error!(
                sqlstate::OBJECT_IN_USE,
                "replication origin with ID %d is already active for PID %d",
                id as i32,
                s.acquired_by
            ));
        }
        self.log(&set_record(id, remote, go_backward), false)?;
        self.origins.advance(id, remote, 0, go_backward);
        Ok(())
    }

    /// `replorigin_state_clear` + `XLOG_REPLORIGIN_DROP`.
    pub fn origin_drop_logged(&self, id: u16) -> Result<()> {
        self.origins.clear(id)?;
        self.log(&drop_record(id), false).map(drop)
    }
}

/// `XLOG_REPLORIGIN_SET`'s record (`xl_replorigin_set`).
pub fn set_record(id: u16, remote: Lsn, force: bool) -> Record {
    let mut r = Record::new(RM_REPLORIGIN_ID, SET, 0);
    r.main.extend_from_slice(&remote.to_le_bytes());
    r.main.extend_from_slice(&id.to_le_bytes());
    r.main.push(force as u8);
    r.main.extend_from_slice(&[0; 5]);
    r
}

/// `XLOG_REPLORIGIN_DROP`'s record (`xl_replorigin_drop`).
pub fn drop_record(id: u16) -> Record {
    let mut r = Record::new(RM_REPLORIGIN_ID, DROP, 0);
    r.main.extend_from_slice(&id.to_le_bytes());
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advance_and_acquire() {
        let o = Origins::default();
        o.advance(1, 100, 10, false);
        o.advance(1, 50, 5, false);
        assert_eq!(
            o.get(1).map(|s| (s.remote_lsn, s.local_lsn)),
            Some((100, 10))
        );
        o.advance(1, 50, 0, true);
        assert_eq!(o.get(1).unwrap().remote_lsn, 50);
        assert!(o.acquire(1, -1, 7).is_err());
        o.acquire(1, 7, 0).unwrap();
        assert!(o.acquire(1, 8, 0).is_err());
        assert!(o.clear(1).is_err());
        o.release(1, 7);
        o.clear(1).unwrap();
        assert!(o.get(1).is_none());
    }
}

/// A logical replication worker (launcher.c `LogicalRepWorker`): the
/// subscription's apply worker (`relid` 0), a table's sync, the sequence
/// sync or a parallel apply worker (`leader_pid` set), and what
/// pg_stat_subscription shows of it.
#[derive(Clone, Debug, Default)]
pub struct RepWorker {
    pub subid: u32,
    pub relid: u32,
    pub pid: i32,
    /// A parallel apply worker's leader apply worker.
    pub leader_pid: i32,
    pub db: u32,
    pub received_lsn: Lsn,
    pub last_send_time: i64,
    pub last_receipt_time: i64,
    pub latest_end_lsn: Lsn,
    pub latest_end_time: i64,
    /// `logicalrep_worker_stop` asked it to end.
    pub stop: bool,
    /// The sequence synchronization worker (`WORKERTYPE_SEQUENCESYNC`).
    pub seqsync: bool,
    /// A table synchronization worker's state (`relstate`, `relstate_lsn`):
    /// SYNCWAIT (`w`) and CATCHUP (`c`) live only here.
    pub relstate: u8,
    pub relstate_lsn: Lsn,
    /// An apply worker of a subscription retaining dead tuples: the
    /// oldest xid whose deleted rows conflict detection may still need
    /// (`oldest_nonremovable_xid`; 0: none, retention stopped).
    pub oldest_nonremovable_xid: u32,
}

/// The running logical replication workers (`LogicalRepCtx`).
#[derive(Debug, Default)]
pub struct RepWorkers {
    w: Mutex<Vec<RepWorker>>,
    gone: Condvar,
    /// The launcher's latch (`ApplyLauncherWakeup`).
    wake: Mutex<bool>,
    wake_cv: Condvar,
}

impl RepWorkers {
    fn lk(&self) -> std::sync::MutexGuard<'_, Vec<RepWorker>> {
        self.w.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Register `w` unless the subscription already has that worker (any
    /// number of parallel apply workers).
    pub fn start(&self, w: RepWorker) -> bool {
        let mut l = self.lk();
        if w.leader_pid == 0
            && (l.iter()).any(|o| {
                o.subid == w.subid
                    && o.relid == w.relid
                    && o.leader_pid == 0
                    && o.seqsync == w.seqsync
            })
        {
            return false;
        }
        l.push(w);
        true
    }

    pub fn finish(&self, pid: i32) {
        self.lk().retain(|w| w.pid != pid);
        self.gone.notify_all();
    }

    /// `ApplyLauncherWakeup`.
    pub fn wake_launcher(&self) {
        *self.wake.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.wake_cv.notify_all();
    }

    /// The launcher's sleep: until woken or `timeout`; whether it was woken.
    pub fn launcher_wait(&self, timeout: Duration) -> bool {
        let g = self.wake.lock().unwrap_or_else(|p| p.into_inner());
        let (mut g, _) = (self.wake_cv)
            .wait_timeout_while(g, timeout, |w| !*w)
            .unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut *g)
    }

    pub fn update(&self, pid: i32, f: impl FnOnce(&mut RepWorker)) {
        if let Some(w) = self.lk().iter_mut().find(|w| w.pid == pid) {
            f(w)
        }
    }

    pub fn should_stop(&self, pid: i32) -> bool {
        self.lk()
            .iter()
            .find(|w| w.pid == pid)
            .is_none_or(|w| w.stop)
    }

    pub fn list(&self) -> Vec<RepWorker> {
        self.lk().clone()
    }

    /// `logicalrep_worker_stop` for all of subscription `subid`'s
    /// workers: ask, then wait (at most `wait`) until they are gone.
    pub fn stop(&self, subid: u32, wait: Duration) {
        self.stop_where(subid, |_| true, wait)
    }

    /// `f` on subscription `subid`'s table synchronization worker for
    /// `relid` (`logicalrep_worker_find(WORKERTYPE_TABLESYNC, ...)`), if
    /// one runs.
    pub fn with_tablesync<T>(
        &self,
        subid: u32,
        relid: u32,
        f: impl FnOnce(&mut RepWorker) -> T,
    ) -> Option<T> {
        let mut l = self.lk();
        (l.iter_mut())
            .find(|w| w.subid == subid && w.relid == relid && w.relid != 0 && w.leader_pid == 0)
            .map(f)
    }

    /// `logicalrep_worker_stop(WORKERTYPE_TABLESYNC, subid, relid)`.
    pub fn stop_tablesync(&self, subid: u32, relid: u32, wait: Duration) {
        self.stop_where(subid, |w| w.relid == relid && w.leader_pid == 0, wait)
    }

    /// `logicalrep_worker_stop(WORKERTYPE_SEQUENCESYNC, ...)`.
    pub fn stop_seqsync(&self, subid: u32, wait: Duration) {
        self.stop_where(subid, |w| w.seqsync, wait)
    }

    fn stop_where(&self, subid: u32, f: impl Fn(&RepWorker) -> bool, wait: Duration) {
        let mut l = self.lk();
        let until = std::time::Instant::now() + wait;
        loop {
            // one started meanwhile (the launcher's) is asked too
            for w in l.iter_mut().filter(|w| w.subid == subid && f(w)) {
                w.stop = true;
            }
            if !l.iter().any(|w| w.subid == subid && f(w)) {
                break;
            }
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            l = self
                .gone
                .wait_timeout(l, left.min(Duration::from_millis(100)))
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }
}
