//! Resource usage for `log_statement_stats` (postgres.c ResetUsage /
//! ShowUsage). Sessions are threads, so CPU times are the thread's
//! (RUSAGE_THREAD on Linux, thread_info on macOS); the other counters are the
//! whole process's.
// unsafe-ffi-only: getrusage into a local struct and (macOS) thread_info on the calling thread's own port; no input data.

use errors::{PgError, args, report, sqlstate};
use std::time::Instant;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Timeval {
    sec: i64,
    #[cfg(target_os = "macos")]
    usec: i32,
    #[cfg(not(target_os = "macos"))]
    usec: i64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rusage {
    utime: Timeval,
    stime: Timeval,
    // maxrss, ixrss, idrss, isrss, minflt, majflt, nswap, inblock, oublock,
    // msgsnd, msgrcv, nsignals, nvcsw, nivcsw
    l: [std::ffi::c_long; 14],
}

unsafe extern "C" {
    fn getrusage(who: i32, r: *mut Rusage) -> i32;
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn pthread_self() -> usize;
    fn pthread_mach_thread_np(t: usize) -> u32;
    fn thread_info(thread: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
}

/// The calling thread's user and system CPU time in microseconds.
#[cfg(target_os = "macos")]
fn thread_cpu() -> (i64, i64) {
    // THREAD_BASIC_INFO: user_time, system_time (time_value_t: i32 s, i32 us), then 6 ints
    let mut info = [0i32; 10];
    let mut count = 10u32;
    // SAFETY: our own thread's port (no reference taken), a 10-int buffer and its length.
    let kr = unsafe {
        thread_info(
            pthread_mach_thread_np(pthread_self()),
            3,
            info.as_mut_ptr(),
            &mut count,
        )
    };
    if kr != 0 {
        return (0, 0);
    }
    let us = |s: i32, u: i32| i64::from(s) * 1_000_000 + i64::from(u);
    (us(info[0], info[1]), us(info[2], info[3]))
}

fn rusage(who: i32) -> Rusage {
    let mut r = Rusage::default();
    // SAFETY: a valid `who` and a struct rusage-sized buffer.
    unsafe { getrusage(who, &mut r) };
    r
}

/// A ResetUsage snapshot: thread CPU (user, system) µs, counters, wall clock.
pub struct Usage {
    cpu: (i64, i64),
    l: [i64; 14],
    t: Instant,
}

impl Usage {
    /// `ResetUsage`.
    pub fn now() -> Usage {
        #[cfg(target_os = "macos")]
        let (r, cpu) = (rusage(0), thread_cpu());
        #[cfg(not(target_os = "macos"))]
        let (r, cpu) = {
            // RUSAGE_THREAD
            let r = rusage(1);
            let us = |t: Timeval| t.sec * 1_000_000 + t.usec as i64;
            (r, (us(r.utime), us(r.stime)))
        };
        Usage {
            cpu,
            #[allow(clippy::unnecessary_cast)] // c_long is i32 on some targets
            l: r.l.map(|v| v as i64),
            t: Instant::now(),
        }
    }

    /// `ShowUsage(title)`: the LOG line with the usage since `self`.
    pub fn show(&self, title: &str) -> PgError {
        let now = Usage::now();
        let el = self.t.elapsed();
        let tv = |us: i64| format!("{}.{:06}", us / 1_000_000, us % 1_000_000);
        let (l, s) = (&now.l, &self.l);
        let d = |i: usize| l[i] - s[i];
        // ru_maxrss is in bytes on macOS
        let maxrss = if cfg!(target_os = "macos") {
            l[0] / 1024
        } else {
            l[0]
        };
        let detail = format!(
            "! system usage stats:\n\
             !\t{} s user, {} s system, {}.{:06} s elapsed\n\
             !\t[{} s user, {} s system total]\n\
             !\t{maxrss} kB max resident size\n\
             !\t{}/{} [{}/{}] filesystem blocks in/out\n\
             !\t{}/{} [{}/{}] page faults/reclaims, {} [{}] swaps\n\
             !\t{} [{}] signals rcvd, {}/{} [{}/{}] messages rcvd/sent\n\
             !\t{}/{} [{}/{}] voluntary/involuntary context switches",
            tv(now.cpu.0 - self.cpu.0),
            tv(now.cpu.1 - self.cpu.1),
            el.as_secs(),
            el.subsec_micros(),
            tv(now.cpu.0),
            tv(now.cpu.1),
            d(7),
            d(8),
            l[7],
            l[8],
            d(5),
            d(4),
            l[5],
            l[4],
            d(6),
            l[6],
            d(11),
            l[11],
            d(10),
            d(9),
            l[10],
            l[9],
            d(12),
            d(13),
            l[12],
            l[13],
        );
        report!(Log, sqlstate::SUCCESSFUL_COMPLETION, "%s", title).detail("%s", args![detail])
    }
}
