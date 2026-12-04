//! Shutdown signals without a handler: block SIGINT/SIGTERM in every thread,
//! then one thread waits for them with `sigwait`. No async-signal-safety
//! rules apply, because no code runs inside a signal handler. Also
//! [`process_alive`] for the lock file.
// unsafe-ffi-only: libc calls on a local sigset and kill(pid, 0); no input data to fuzz.

use std::io;

pub const SIGINT: i32 = 2;
pub const SIGTERM: i32 = 15;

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
