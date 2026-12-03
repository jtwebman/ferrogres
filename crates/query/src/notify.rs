//! LISTEN/NOTIFY delivery between sessions (matches src/backend/commands/async.c,
//! with the shared queue replaced by one inbox per listening session).
//! ponytail: LISTEN takes effect at once (not at commit), subtransaction
//! rollback keeps its notifications, and an idle session gets them at its
//! next command, not when they arrive.

use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

pub type Notification = (i32, String, String);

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
}

impl NotifyHub {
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

    /// `ProcessCompletedNotifies`: deliver the committed notifications.
    pub fn send(&self, pid: i32, db: u32, items: Vec<(String, String)>) {
        let mut m = self.l.lock().unwrap();
        for (chan, payload) in items {
            for e in m.values_mut().filter(|e| e.db == db) {
                if e.channels.contains(&chan) {
                    e.inbox.push((pid, chan.clone(), payload.clone()));
                }
            }
        }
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
    let mut p = s.pending_notify.borrow_mut();
    let n = (chan.to_string(), payload.to_string());
    if !p.contains(&n) {
        p.push(n);
    }
}

impl crate::Session {
    /// The transaction committed: hand its notifications to the listeners.
    pub fn commit_notifies(&self, db: u32) {
        let items = self.pending_notify.take();
        if let Some(h) = &self.hub
            && !items.is_empty()
        {
            h.send(self.backend_pid, db, items);
        }
    }

    /// The transaction aborted.
    pub fn abort_notifies(&self) {
        self.pending_notify.borrow_mut().clear();
    }

    /// Notifications for this session to send to its client.
    pub fn take_notifies(&self) -> Vec<Notification> {
        self.hub
            .as_ref()
            .map(|h| h.take(self.backend_pid))
            .unwrap_or_default()
    }
}
