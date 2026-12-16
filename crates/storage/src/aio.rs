//! Asynchronous reads (src/backend/storage/aio/: aio.c, method_worker.c,
//! read_stream.c; bufmgr.c `StartReadBuffers` / `WaitReadBuffers`).
//!
//! Stock's default `io_method=worker`: backends push reads onto a queue
//! that I/O worker processes take them from, do the plain system call and
//! the completion work (checksum check, buffer state), while the backend
//! keeps going. Here the workers are threads of the server, one pool per
//! cluster ([`Workers`], in [`crate::bufmgr::Buffers`]); nothing global.
//!
//! - **Request.** A read stream (the seq scan's look-ahead in
//!   [`crate::heap`]) asks [`crate::bufmgr::Buffers::start_reads`] for the
//!   next blocks. Blocks in the pool are pinned at once (hits). For the
//!   others it takes frames as a synchronous read would (`BufferAlloc`:
//!   the strategy's ring, else the clock sweep), maps them to their blocks
//!   with the page out of the frame (`Slot::held`, stock's
//!   `BM_IO_IN_PROGRESS`), pins them for the scan and queues consecutive
//!   ones as one combined read (up to `io_combine_limit`, one segment).
//!   The scan keeps a distance of blocks pinned ahead (`read_stream.c`:
//!   doubled after a miss, shrunk over cached blocks, at most four combined
//!   reads and within the `BAS_BULKREAD` ring) and tops it up two combined
//!   reads at a time, so one worker wakeup covers both; a worker taking a
//!   job wakes the next idle one if more are queued. A parallel scan looks
//!   on into its next chunk, claimed early.
//! - **Completion.** A worker preadv's the run into the pages, checks each
//!   (`PageIsVerified`, strict: no session settings in a worker), puts the
//!   good ones back in their frames and wakes the waiters (`WaitIO`'s
//!   condvar), exactly what the synchronous path does after its read.
//! - **Same block wanted twice.** The block is mapped from the moment its
//!   frame is taken, so another backend (or the scan itself, getting
//!   there) finds that frame, pins it and waits for the read
//!   (`read_frame` / `wait_io` on a held frame): never a second read, never
//!   a frame handed out before its read finished.
//! - **Errors.** A run that can't be read, or a page failing its check, is
//!   dropped from its frame (`put_back_invalid`: unmapped, as after a
//!   failed synchronous read). The scan, finding its frame no longer holds
//!   the block, reads it again synchronously in its own backend, which
//!   reports the error with that session's `zero_damaged_pages` /
//!   `ignore_checksum_failure` (stock reports the worker's result in the
//!   issuing backend: `pgaio_result_report`; we pay a second read, on the
//!   error path only).
//! - **Cancel / interrupt.** A backend never waits for a worker except for
//!   a frame it wants (and that wait ends when the read does, as stock's
//!   `WaitReadBuffers` does). An error or cancel mid-scan just unpins the
//!   look-ahead frames; reads in flight finish in their worker and leave
//!   their pages in the pool unpinned. Workers take no lock but the
//!   frame's and wait for nothing, so no backend can block them.
//! - **Shutdown.** Dropping the pool (with the cluster) stops the threads
//!   once the queue is empty; every queued read still completes, so no
//!   frame stays held. Reads only: WAL, checkpoints and crash recovery are
//!   untouched (recovery's pool reads synchronously).
//! - **GUCs.** `io_method` (postmaster): `sync` reads in the backend as
//!   before (the seq scan's synchronous combined read, P5-17); `worker`
//!   (the default) uses this pool. Threads start on demand, up to
//!   `io_max_workers` (stock grows from `io_min_workers` with the queue
//!   the same way); a reload applies a new maximum.
//!
//! ponytail: workers never time out (`io_worker_idle_timeout`) and the
//! pool only grows; an idle thread costs nothing but its stack.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// One queued I/O: the read and its completion work.
pub(crate) type Job = Box<dyn FnOnce() + Send>;

/// The I/O worker threads and their submission queue.
#[derive(Default)]
pub(crate) struct Workers {
    q: Arc<Queue>,
    /// `io_max_workers` (0: `io_method=sync`).
    max: AtomicUsize,
}

#[derive(Default)]
struct Queue {
    st: Mutex<State>,
    cv: Condvar,
}

#[derive(Default)]
struct State {
    jobs: VecDeque<Job>,
    threads: usize,
    idle: usize,
    max: usize,
    stop: bool,
}

impl Workers {
    pub(crate) fn new(n: usize) -> Workers {
        let w = Workers::default();
        w.set(n);
        w
    }

    /// Up to `n` workers; 0 for `io_method=sync`.
    pub(crate) fn set(&self, n: usize) {
        self.max.store(n, Ordering::Relaxed);
        let mut s = self.q.st.lock().unwrap_or_else(|e| e.into_inner());
        s.max = n;
        drop(s);
        self.q.cv.notify_all();
    }

    pub(crate) fn enabled(&self) -> bool {
        self.max.load(Ordering::Relaxed) > 0
    }

    /// Queue `jobs` for the workers (`pgaio_worker_submit`): wakes one
    /// idle worker (which wakes the next if more are queued, so the
    /// submitter pays one wakeup at most), else starts one if there's
    /// room, else leaves them to the busy ones; runs them here if there
    /// are no workers.
    pub(crate) fn submit(&self, jobs: Vec<Job>) {
        if jobs.is_empty() {
            return;
        }
        let mut s = self.q.st.lock().unwrap_or_else(|e| e.into_inner());
        if s.max == 0 || s.stop {
            drop(s);
            return jobs.into_iter().for_each(|j| j());
        }
        s.jobs.extend(jobs);
        if s.idle > 0 {
            drop(s);
            self.q.cv.notify_one();
            return;
        }
        if s.threads >= s.max {
            return;
        }
        s.threads += 1;
        drop(s);
        let q = self.q.clone();
        let spawned = std::thread::Builder::new()
            .name("io worker".into())
            .spawn(move || q.work());
        if spawned.is_err() {
            // no thread: do them ourselves if no one else will
            let mut s = self.q.st.lock().unwrap_or_else(|e| e.into_inner());
            s.threads -= 1;
            let jobs: Vec<Job> = match s.threads {
                0 => s.jobs.drain(..).collect(),
                _ => Vec::new(),
            };
            drop(s);
            jobs.into_iter().for_each(|j| j());
        }
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        let mut s = self.q.st.lock().unwrap_or_else(|e| e.into_inner());
        s.stop = true;
        drop(s);
        self.q.cv.notify_all();
    }
}

impl Queue {
    /// `IoWorkerMain`: take jobs until stopped (or above the maximum) with
    /// the queue empty.
    fn work(&self) {
        let mut s = self.st.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(job) = s.jobs.pop_front() {
                let more = !s.jobs.is_empty() && s.idle > 0;
                drop(s);
                if more {
                    self.cv.notify_one();
                }
                job();
                s = self.st.lock().unwrap_or_else(|e| e.into_inner());
                continue;
            }
            if s.stop || s.threads > s.max {
                s.threads -= 1;
                return;
            }
            s.idle += 1;
            s = self.cv.wait(s).unwrap_or_else(|e| e.into_inner());
            s.idle -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_run_on_workers_and_inline_when_sync() {
        let w = Workers::default();
        let n = Arc::new(AtomicUsize::new(0));
        let bump = |n: &Arc<AtomicUsize>| {
            let n = n.clone();
            Box::new(move || {
                n.fetch_add(1, Ordering::SeqCst);
            }) as Job
        };
        w.submit(vec![bump(&n)]); // sync: inline
        assert_eq!(n.load(Ordering::SeqCst), 1);
        w.set(3);
        for _ in 0..50 {
            w.submit(vec![bump(&n), bump(&n)]);
        }
        let t = std::time::Instant::now();
        while n.load(Ordering::SeqCst) < 101 {
            assert!(t.elapsed().as_secs() < 10, "jobs not run");
            std::thread::yield_now();
        }
        assert!(w.q.st.lock().unwrap().threads <= 3);
    }
}
