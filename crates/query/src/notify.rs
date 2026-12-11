//! LISTEN/NOTIFY delivery between sessions (matches src/backend/commands/async.c,
//! with the shared queue replaced by one inbox per listening session).
//! LISTEN/UNLISTEN and NOTIFY wait for commit and follow subtransactions
//! (`pendingActions`, `pendingNotifies`). A commit wakes each listener it
//! queued for (`SignalBackends`); an idle one sends them right away.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

/// A LISTEN or UNLISTEN waiting for commit (`ListenActionKind`).
pub(crate) enum Action {
    Listen(String),
    Unlisten(String),
    UnlistenAll,
}

/// What the running transaction queued, with the subtransaction level it
/// was queued at (`GlobalChannelTable` aside: `pendingActions`,
/// `pendingNotifies`, `AtSubCommit_Notify`, `AtSubAbort_Notify`).
#[derive(Default)]
pub struct NotifyState {
    level: u32,
    pending: Vec<(String, String, u32)>,
    actions: Vec<(Action, u32)>,
    /// The channels LISTEN names (`listenChannels`).
    pub(crate) listen: BTreeSet<String>,
}

impl NotifyState {
    /// LISTEN, UNLISTEN or NOTIFY waits for commit.
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty() || !self.actions.is_empty()
    }

    /// A subtransaction started.
    pub fn sub_start(&mut self) {
        self.level += 1;
    }

    /// A subtransaction ended: a commit merges its entries into the
    /// parent's, an abort discards them.
    pub fn sub_end(&mut self, commit: bool) {
        let l = self.level;
        if commit {
            let up = |n: &mut u32| *n = (*n).min(l.saturating_sub(1));
            self.pending.iter_mut().for_each(|e| up(&mut e.2));
            self.actions.iter_mut().for_each(|e| up(&mut e.1));
        } else {
            self.pending.retain(|e| e.2 < l);
            self.actions.retain(|e| e.1 < l);
        }
        self.level = l.saturating_sub(1);
    }
}

/// Size of a queue entry (`AsyncQueueEntryEmptySize` + the strings, padded).
fn entry_size(chan: &str, payload: &str) -> usize {
    (18 + chan.len() + 1 + payload.len() + 1).next_multiple_of(4)
}

/// `QUEUE_MAX_PAGE`.
const QUEUE_MAX_PAGE: f64 = 2_097_120.0;

pub type Notification = (i32, String, String);

/// Wakes a session blocked reading its client (`SendProcSignal` +
/// `PROCSIG_NOTIFY_INTERRUPT`).
pub type Waker = Box<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Listener {
    db: u32,
    channels: BTreeSet<String>,
    inbox: Vec<Notification>,
}

/// The listeners of all sessions (`asyncQueueControl` plus `listenChannels`).
#[derive(Default)]
pub struct NotifyHub {
    l: Mutex<HashMap<i32, Listener>>,
    /// Bytes used on the queue's head page (`QUEUE_POS_OFFSET`).
    head_off: Mutex<usize>,
    wakers: Mutex<HashMap<i32, Waker>>,
}

impl NotifyHub {
    /// A crash restart starts with an empty queue and no listeners
    /// (stock reinitializes `asyncQueueControl` and clears `pg_notify/`).
    pub fn reset(&self) {
        self.l.lock().unwrap().clear();
        *self.head_off.lock().unwrap() = 0;
        self.wakers.lock().unwrap().clear();
    }

    pub fn listen(&self, pid: i32, db: u32, chan: &str) {
        let mut m = self.l.lock().unwrap();
        let e = m.entry(pid).or_default();
        e.db = db;
        e.channels.insert(chan.to_string());
    }

    pub fn unlisten(&self, pid: i32, chan: Option<&str>) {
        let mut m = self.l.lock().unwrap();
        match chan {
            Some(c) => {
                if let Some(e) = m.get_mut(&pid) {
                    e.channels.remove(c);
                }
            }
            None => {
                m.remove(&pid);
            }
        }
    }

    /// How to wake session `pid` (`None`: it ended).
    pub fn set_waker(&self, pid: i32, w: Option<Waker>) {
        let mut m = self.wakers.lock().unwrap();
        match w {
            Some(w) => m.insert(pid, w),
            None => m.remove(&pid),
        };
    }

    /// Wakes session `pid`'s idle wait (SetLatch), e.g. for a timeout.
    pub fn wake(&self, pid: i32) {
        if let Some(f) = self.wakers.lock().unwrap().get(&pid) {
            f();
        }
    }

    /// `asyncQueueUsage`: the pages between the head of the queue and the
    /// oldest entry a listener hasn't read, over the most the queue holds.
    pub fn usage(&self) -> f64 {
        let m = self.l.lock().unwrap();
        let lag = (m.values())
            .map(|e| {
                e.inbox
                    .iter()
                    .map(|n| entry_size(&n.1, &n.2))
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(0);
        (lag / 8192) as f64 / QUEUE_MAX_PAGE
    }

    /// `ProcessCompletedNotifies`: deliver the committed notifications.
    /// Returns how many queue pages it zeroed (`asyncQueueAddEntries`: an
    /// entry that doesn't fit on the head page starts a new, zeroed one).
    pub fn send(&self, pid: i32, db: u32, items: Vec<(String, String)>) -> i64 {
        let mut zeroed = 0;
        let mut off = self.head_off.lock().unwrap();
        for (chan, payload) in &items {
            let n = entry_size(chan, payload);
            if *off + n > 8192 {
                zeroed += 1;
                *off = 0;
            }
            *off += n;
        }
        drop(off);
        let mut m = self.l.lock().unwrap();
        let mut woken = BTreeSet::new();
        for (chan, payload) in items {
            for (&p, e) in m.iter_mut().filter(|e| e.1.db == db) {
                if e.channels.contains(&chan) {
                    e.inbox.push((pid, chan.clone(), payload.clone()));
                    woken.insert(p);
                }
            }
        }
        drop(m);
        // SignalBackends
        let w = self.wakers.lock().unwrap();
        woken.iter().filter_map(|p| w.get(p)).for_each(|f| f());
        zeroed
    }

    /// `asyncQueueReadAllNotifications`: what is waiting for `pid`.
    pub fn take(&self, pid: i32) -> Vec<Notification> {
        let mut m = self.l.lock().unwrap();
        m.get_mut(&pid)
            .map(|e| std::mem::take(&mut e.inbox))
            .unwrap_or_default()
    }
}

/// `Async_Notify` after the argument checks: queue for commit, once per
/// distinct (channel, payload).
pub(crate) fn queue(s: &crate::Session, chan: &str, payload: &str) {
    let mut st = s.notify.borrow_mut();
    if !st.pending.iter().any(|e| e.0 == chan && e.1 == payload) {
        let l = st.level;
        st.pending.push((chan.to_string(), payload.to_string(), l));
    }
}

/// `Async_Listen`, `Async_Unlisten`, `Async_UnlistenAll`: queue for commit.
pub(crate) fn queue_action(s: &crate::Session, a: Action) {
    let mut st = s.notify.borrow_mut();
    let l = st.level;
    st.actions.push((a, l));
}

impl NotifyState {
    /// The transaction committed: apply its LISTENs and UNLISTENs, then
    /// hand its notifications to the listeners (`PreCommit_Notify`,
    /// `ProcessCompletedNotifies`).
    /// Returns the queue pages zeroed.
    pub fn commit(&mut self, hub: &NotifyHub, pid: i32, db: u32) -> i64 {
        self.level = 0;
        for (a, _) in std::mem::take(&mut self.actions) {
            match a {
                Action::Listen(c) => {
                    hub.listen(pid, db, &c);
                    self.listen.insert(c);
                }
                Action::Unlisten(c) => {
                    hub.unlisten(pid, Some(&c));
                    self.listen.remove(&c);
                }
                Action::UnlistenAll => {
                    hub.unlisten(pid, None);
                    self.listen.clear();
                }
            }
        }
        let items = std::mem::take(&mut self.pending);
        if items.is_empty() {
            return 0;
        }
        hub.send(pid, db, items.into_iter().map(|e| (e.0, e.1)).collect())
    }

    /// The transaction aborted.
    pub fn abort(&mut self) {
        self.level = 0;
        self.pending.clear();
        self.actions.clear();
    }
}

impl crate::Session {
    /// Notifications for this session to send to its client.
    pub fn take_notifies(&self) -> Vec<Notification> {
        self.hub
            .as_ref()
            .map(|h| h.take(self.backend_pid))
            .unwrap_or_default()
    }
}
