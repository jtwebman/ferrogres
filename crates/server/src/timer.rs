//! One timer thread for every session's `statement_timeout` and
//! `transaction_timeout` (timeout.c gives each backend its own SIGALRM
//! queue; with sessions as threads, one queue serves them all). The idle
//! timeouts need none: the idle wait's poll times out instead.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// An armed timeout: what [`Timer::cancel`] takes.
pub type Key = (Instant, u64);

type Fire = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub struct Timer {
    /// Pending timeouts by deadline, and the next key's tiebreak.
    q: Mutex<(BTreeMap<Key, Fire>, u64)>,
    cv: Condvar,
}

impl Timer {
    /// The timer and its thread, which lives as long as the process.
    pub fn start() -> Arc<Timer> {
        let t = Arc::new(Timer::default());
        let t2 = t.clone();
        errors::stack::spawn_server_thread("timer", || {}, move || t2.run())
            .expect("spawn the timer thread");
        t
    }

    /// `enable_timeout_after`: run `f` on the timer thread after `ms`.
    pub fn arm(&self, ms: i32, f: impl FnOnce() + Send + 'static) -> Key {
        let at = Instant::now() + Duration::from_millis(ms.max(0) as u64);
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        q.1 += 1;
        let key = (at, q.1);
        q.0.insert(key, Box::new(f));
        if q.0.first_key_value().is_some_and(|(k, _)| *k == key) {
            self.cv.notify_one();
        }
        key
    }

    /// `disable_timeout`: a no-op if it fired already.
    pub fn cancel(&self, key: Key) {
        (self.q.lock().unwrap_or_else(|e| e.into_inner()).0).remove(&key);
    }

    fn run(&self) {
        let mut q = self.q.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            q = match q.0.first_key_value().map(|(k, _)| k.0) {
                None => self.cv.wait(q).unwrap_or_else(|e| e.into_inner()),
                Some(at) if at > now => {
                    (self.cv.wait_timeout(q, at - now))
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                Some(_) => {
                    let (_, f) = q.0.pop_first().unwrap();
                    drop(q);
                    f();
                    self.q.lock().unwrap_or_else(|e| e.into_inner())
                }
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn fires_in_order_and_cancels() {
        let t = Timer::start();
        let (tx, rx) = mpsc::channel();
        let send = |n| {
            let tx = tx.clone();
            move || tx.send(n).unwrap()
        };
        t.arm(60, send(3));
        let k = t.arm(30, send(2));
        t.arm(10, send(1));
        t.cancel(k);
        assert_eq!(rx.recv().unwrap(), 1);
        assert_eq!(rx.recv().unwrap(), 3);
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }
}
