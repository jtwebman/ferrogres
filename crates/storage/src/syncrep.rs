//! Synchronous replication (src/backend/replication/syncrep.c): a commit
//! waits, before it becomes visible, until the synchronous standbys
//! named by `synchronous_standby_names` report its WAL written, flushed
//! or applied (`synchronous_commit` = remote_write, on, remote_apply).
//! The walsenders release the waiters as replies come in
//! ([`SyncRep::release`]); waiters sleep on a condition variable.

use crate::slot::{WalSnd, WalSnds};
use crate::xlog::Lsn;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// `SYNC_REP_WAIT_WRITE`, `_FLUSH`, `_APPLY`.
pub const WAIT_WRITE: u8 = 0;
pub const WAIT_FLUSH: u8 = 1;
pub const WAIT_APPLY: u8 = 2;

/// `SyncRepConfigData`.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub num_sync: usize,
    /// ANY (quorum), else FIRST (priority).
    pub quorum: bool,
    pub members: Vec<String>,
}

impl Config {
    /// `SyncRepGetStandbyPriority` of a walsender for `application_name`
    /// `app` (0: asynchronous).
    pub fn priority(&self, app: &str) -> i32 {
        let Some(i) = (self.members.iter()).position(|m| m == "*" || m.eq_ignore_ascii_case(app))
        else {
            return 0;
        };
        if self.quorum { 1 } else { i as i32 + 1 }
    }
}

#[derive(Default)]
struct State {
    /// `SyncRepConfig` as the server last loaded it (`None`: no
    /// synchronous standbys defined).
    config: Option<Config>,
    /// `WalSndCtl->lsn[mode]`: released up to here.
    lsn: [Lsn; 3],
}

/// What the walsenders and committing sessions share (`WalSndCtl`'s sync
/// part, `SyncRepLock`).
#[derive(Default)]
pub struct SyncRep {
    st: Mutex<State>,
    cv: Condvar,
    /// `config.is_some()`, read without the lock (`sync_standbys_status`'s
    /// `SYNC_STANDBY_DEFINED`).
    defined: std::sync::atomic::AtomicBool,
}

impl std::fmt::Debug for SyncRep {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("SyncRep")
    }
}

/// How a wait for synchronous replication ended.
#[derive(Debug, PartialEq)]
pub enum Waited {
    Done,
    /// A cancel request ended it.
    Canceled,
    /// A termination request ended it.
    Terminated,
}

impl SyncRep {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The server (re)loaded `synchronous_standby_names`
    /// (`SyncRepUpdateSyncStandbysDefined`): with none left, every waiter
    /// goes.
    pub fn set_config(&self, config: Option<Config>) {
        let mut st = self.lock();
        (self.defined).store(config.is_some(), std::sync::atomic::Ordering::Release);
        st.config = config;
        drop(st);
        self.cv.notify_all();
    }

    /// Synchronous standbys are defined: a commit waits for them.
    pub fn defined(&self) -> bool {
        self.defined.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn config(&self) -> Option<Config> {
        self.lock().config.clone()
    }

    /// A walsender's `sync_standby_priority`.
    pub fn priority(&self, w: &WalSnd) -> i32 {
        match &self.lock().config {
            Some(c) if !w.cascading => c.priority(&w.application_name),
            _ => 0,
        }
    }

    /// `SyncRepGetCandidateStandbys`: the streaming senders with a
    /// priority and a flush position, `(priority, index, sender)`; under
    /// FIRST only the `num_sync` of highest priority.
    fn candidates(config: &Config, all: &[WalSnd]) -> Vec<(i32, usize, WalSnd)> {
        let mut v: Vec<(i32, usize, WalSnd)> = (all.iter().enumerate())
            .filter(|(_, w)| matches!(w.state, "streaming" | "stopping") && w.flush != 0)
            .map(|(i, w)| {
                let p = if w.cascading {
                    0
                } else {
                    config.priority(&w.application_name)
                };
                (p, i, w.clone())
            })
            .filter(|c| c.0 > 0)
            .collect();
        if !config.quorum && v.len() > config.num_sync {
            // standby_priority_comparator: priority, then slot order
            v.sort_by_key(|c| (c.0, c.1));
            v.truncate(config.num_sync);
        }
        v
    }

    /// `pg_stat_replication`'s `sync_priority` and `sync_state` of each
    /// sender, by pid.
    pub fn states(&self, walsnds: &WalSnds) -> Vec<(i32, i32, &'static str)> {
        let all = walsnds.list();
        let config = self.config();
        let sync: Vec<i32> = config
            .as_ref()
            .map(|c| Self::candidates(c, &all).iter().map(|c| c.2.pid).collect())
            .unwrap_or_default();
        all.iter()
            .map(|w| {
                // a sender with no flush position (pg_basebackup) is async
                let p = match &config {
                    Some(c) if !w.cascading && w.flush != 0 => c.priority(&w.application_name),
                    _ => 0,
                };
                let state = match (p, sync.contains(&w.pid), &config) {
                    (0, ..) => "async",
                    (_, true, Some(c)) if c.quorum => "quorum",
                    (_, true, _) => "sync",
                    _ => "potential",
                };
                (w.pid, p, state)
            })
            .collect()
    }

    /// `SyncRepReleaseWaiters` after walsender `pid`'s reply: if it is a
    /// synchronous standby (`am_sync`), the positions all the synchronous
    /// standbys reached (FIRST: the oldest of them; ANY: the `num_sync`th
    /// latest) release the commits waiting for them. `Some(am_sync)` when
    /// this sender counts at all.
    // matches src/backend/replication/syncrep.c SyncRepReleaseWaiters
    pub fn release(&self, walsnds: &WalSnds, pid: i32) -> Option<bool> {
        let all = walsnds.list();
        let mut st = self.lock();
        let config = st.config.clone()?;
        let me = all.iter().find(|w| w.pid == pid)?;
        if me.cascading
            || config.priority(&me.application_name) == 0
            || !matches!(me.state, "streaming" | "stopping")
            || me.flush == 0
        {
            return None;
        }
        let c = Self::candidates(&config, &all);
        let am_sync = c.iter().any(|c| c.2.pid == pid);
        if !am_sync || c.len() < config.num_sync {
            return Some(am_sync);
        }
        let mut pos = [0; 3];
        for (m, p) in pos.iter_mut().enumerate() {
            let mut v: Vec<Lsn> = c
                .iter()
                .map(|c| [c.2.write, c.2.flush, c.2.apply][m])
                .collect();
            v.sort_unstable_by(|a, b| b.cmp(a));
            *p = if config.quorum {
                v[config.num_sync - 1]
            } else {
                *v.last().unwrap()
            };
        }
        let mut moved = false;
        for (have, p) in st.lsn.iter_mut().zip(pos) {
            if *have < p {
                *have = p;
                moved = true;
            }
        }
        drop(st);
        if moved {
            self.cv.notify_all();
        }
        Some(true)
    }

    /// `SyncRepWaitForLSN`: wait until the synchronous standbys have
    /// `lsn` (by `mode`), or no synchronous standbys are defined any more,
    /// or `interrupted` says a cancel (`Some(false)`) or termination
    /// (`Some(true)`) came. Interrupts aren't tied to the condition
    /// variable: it is looked at every 100 ms.
    pub fn wait(&self, lsn: Lsn, mode: u8, interrupted: &dyn Fn() -> Option<bool>) -> Waited {
        let mut st = self.lock();
        loop {
            if st.config.is_none() || lsn <= st.lsn[mode as usize] {
                return Waited::Done;
            }
            match interrupted() {
                Some(true) => return Waited::Terminated,
                Some(false) => return Waited::Canceled,
                None => {}
            }
            st = (self.cv.wait_timeout(st, Duration::from_millis(100)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}
