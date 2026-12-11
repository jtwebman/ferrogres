//! Postmaster signals without a handler: block SIGHUP/SIGINT/SIGQUIT/SIGTERM in every thread,
//! then one thread waits for them with `sigwait`. No async-signal-safety
//! rules apply, because no code runs inside a signal handler. Also
//! [`process_alive`] for the lock file, and [`wait_readable`] for a
//! session's idle wait.
// unsafe-ffi-only: libc calls on a local sigset, kill(pid, 0), kill(self), umask and poll on two fds; no input data to fuzz.

use std::io;

/// Reload the config files (pg_ctl reload, pg_reload_conf).
pub const SIGHUP: i32 = 1;
/// Fast shutdown.
pub const SIGINT: i32 = 2;
/// Immediate shutdown.
pub const SIGQUIT: i32 = 3;
/// Smart shutdown.
pub const SIGTERM: i32 = 15;
/// `pg_ctl logrotate` (with the `logrotate` file) and `pg_ctl promote`
/// (with the `promote` file).
#[cfg(target_os = "linux")]
pub const SIGUSR1: i32 = 10;
#[cfg(not(target_os = "linux"))]
pub const SIGUSR1: i32 = 30; // macOS and the BSDs
/// The checkpointer tells the main thread a PANIC stopped the WAL.
#[cfg(target_os = "linux")]
pub const SIGUSR2: i32 = 12;
#[cfg(not(target_os = "linux"))]
pub const SIGUSR2: i32 = 31; // macOS and the BSDs

#[cfg(target_os = "linux")]
const SIG_BLOCK: i32 = 0;
#[cfg(not(target_os = "linux"))]
const SIG_BLOCK: i32 = 1; // macOS and the BSDs

/// Opaque `sigset_t`, only touched through libc. Big enough for Linux's
/// 128 bytes and macOS's 4.
#[repr(C)]
pub struct Signals([u64; 16]);

unsafe extern "C" {
    fn sigemptyset(set: *mut Signals) -> i32;
    fn sigaddset(set: *mut Signals, sig: i32) -> i32;
    fn pthread_sigmask(how: i32, set: *const Signals, old: *mut Signals) -> i32;
    fn sigwait(set: *const Signals, sig: *mut i32) -> i32;
    fn signal(sig: i32, handler: usize) -> usize;
    fn kill(pid: i32, sig: i32) -> i32;
    fn umask(mask: ModeT) -> ModeT;
    fn poll(fds: *mut PollFd, n: NFds, timeout: i32) -> i32;
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

#[cfg(target_os = "linux")]
type NFds = u64;
#[cfg(not(target_os = "linux"))]
type NFds = u32;

/// Waits until `a` or `b` is readable (or closed), at most `ms`
/// milliseconds (-1: no limit); returns which are.
pub fn wait_readable(a: i32, b: i32, ms: i32) -> io::Result<(bool, bool)> {
    const POLLIN: i16 = 1;
    let mut fds = [a, b].map(|fd| PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    });
    loop {
        // SAFETY: `fds` is a live array of two pollfds for the whole call.
        if unsafe { poll(fds.as_mut_ptr(), 2, ms) } >= 0 {
            return Ok((fds[0].revents != 0, fds[1].revents != 0));
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

#[cfg(target_os = "linux")]
type ModeT = u32;
#[cfg(not(target_os = "linux"))]
type ModeT = u16; // macOS and the BSDs

/// `umask`: the permission bits new files and folders lose.
pub fn set_umask(mask: u32) {
    // SAFETY: takes and returns a number only.
    unsafe { umask(mask as ModeT) };
}

/// Whether process `pid` exists (`kill(pid, 0)`). No permission to signal
/// it counts as gone: a server runs as our user (miscinit.c CreateLockFile).
pub fn process_alive(pid: i32) -> bool {
    const EPERM: i32 = 1;
    const ESRCH: i32 = 3;
    // SAFETY: signal 0 only checks the pid; no memory is passed.
    let rc = unsafe { kill(pid, 0) };
    rc == 0
        || !matches!(
            io::Error::last_os_error().raw_os_error(),
            Some(EPERM | ESRCH)
        )
}

/// Send `sig` to this process (one of the blocked ones: [`Signals::wait`]
/// takes it).
pub fn raise(sig: i32) {
    // SAFETY: no memory is passed.
    unsafe { kill(std::process::id() as i32, sig) };
}

const SIG_DFL: usize = 0;
const SIG_ERR: usize = usize::MAX;

impl Signals {
    /// Blocks `sigs` in this thread and in every thread spawned after this
    /// call (threads inherit the mask). Call it before spawning any thread.
    pub fn block(sigs: &[i32]) -> io::Result<Signals> {
        let mut set = Signals([0; 16]);
        // SAFETY: `set` is a live, writable buffer at least as large as sigset_t.
        let rc = unsafe {
            sigemptyset(&mut set);
            for &s in sigs {
                // A shell starts background jobs with SIGINT ignored, and an
                // ignored signal never reaches sigwait. Blocked + default is
                // safe: the signal stays pending until we take it.
                if signal(s, SIG_DFL) == SIG_ERR || sigaddset(&mut set, s) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            pthread_sigmask(SIG_BLOCK, &set, std::ptr::null_mut())
        };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(set)
    }

    /// Waits until one of the blocked signals arrives; returns its number.
    pub fn wait(&self) -> io::Result<i32> {
        let mut sig = 0;
        // SAFETY: both pointers are valid for the duration of the call.
        let rc = unsafe { sigwait(self, &mut sig) };
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(sig)
    }
}
