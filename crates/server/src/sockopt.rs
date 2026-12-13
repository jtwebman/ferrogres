//! TCP socket options std lacks (pqcomm.c pq_setkeepalives*, pq_getkeepalives*,
//! StreamConnection's SO_KEEPALIVE) and the readability poll that tells a
//! closed client socket (WaitEventSetCanReportClosed, POLLRDHUP).
// unsafe-ffi-only: setsockopt/getsockopt/poll on our own socket fd with an i32, a timeval or a pollfd on the stack; no client data reaches them.

use std::io;

unsafe extern "C" {
    fn setsockopt(s: i32, level: i32, name: i32, val: *const i32, len: u32) -> i32;
    fn getsockopt(s: i32, level: i32, name: i32, val: *mut i32, len: *mut u32) -> i32;
}

#[cfg(target_os = "linux")]
const SOL_SOCKET: i32 = 1;
#[cfg(not(target_os = "linux"))]
const SOL_SOCKET: i32 = 0xffff;
#[cfg(target_os = "linux")]
const SO_KEEPALIVE: i32 = 9;
#[cfg(not(target_os = "linux"))]
const SO_KEEPALIVE: i32 = 8;
const IPPROTO_TCP: i32 = 6;

/// The four settings, in the order of [`NAMES`]: `tcp_keepalives_idle`,
/// `_interval`, `_count`, `tcp_user_timeout`.
pub const NAMES: [&str; 4] = [
    "tcp_keepalives_idle",
    "tcp_keepalives_interval",
    "tcp_keepalives_count",
    "tcp_user_timeout",
];
/// The option names the log messages use (PG_TCP_KEEPALIVE_IDLE_STR, ...).
pub const OPT_NAMES: [&str; 4] = [
    if cfg!(target_os = "linux") {
        "TCP_KEEPIDLE"
    } else {
        "TCP_KEEPALIVE"
    },
    "TCP_KEEPINTVL",
    "TCP_KEEPCNT",
    "TCP_USER_TIMEOUT",
];
/// The `IPPROTO_TCP` option numbers; `None`: this OS has none (TCP_USER_TIMEOUT
/// off Linux), and only 0 can be set.
#[cfg(target_os = "linux")]
const OPTS: [Option<i32>; 4] = [Some(4), Some(5), Some(6), Some(18)];
#[cfg(not(target_os = "linux"))]
const OPTS: [Option<i32>; 4] = [Some(0x10), Some(0x101), Some(0x102), None];

/// SO_KEEPALIVE on (StreamConnection).
pub fn enable_keepalive(fd: i32) -> io::Result<()> {
    let one = 1;
    // SAFETY: a live socket and a 4-byte value.
    match unsafe { setsockopt(fd, SOL_SOCKET, SO_KEEPALIVE, &one, 4) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// SO_SNDTIMEO (0: none): a send to a stalled client returns after `ms`,
/// partly done or with `WouldBlock`, so a walsender can check its
/// shutdown timeout (walsender.c flushes with pq_flush_if_writable).
pub fn set_send_timeout(fd: i32, ms: u32) -> io::Result<()> {
    #[repr(C)]
    struct TimeVal {
        sec: i64,
        #[cfg(target_os = "linux")]
        usec: i64,
        #[cfg(not(target_os = "linux"))]
        usec: i32,
    }
    #[cfg(target_os = "linux")]
    const SO_SNDTIMEO: i32 = 21;
    #[cfg(not(target_os = "linux"))]
    const SO_SNDTIMEO: i32 = 0x1005;
    let tv = TimeVal {
        sec: (ms / 1000) as i64,
        usec: (ms % 1000 * 1000) as _,
    };
    let len = std::mem::size_of::<TimeVal>() as u32;
    // SAFETY: a live socket and a timeval on the stack.
    match unsafe {
        setsockopt(
            fd,
            SOL_SOCKET,
            SO_SNDTIMEO,
            (&tv as *const TimeVal).cast(),
            len,
        )
    } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Whether option `i` exists on this OS.
pub fn supported(i: usize) -> bool {
    OPTS[i].is_some()
}

/// `getsockopt` of option `i`.
pub fn get(fd: i32, i: usize) -> io::Result<i32> {
    let Some(opt) = OPTS[i] else {
        return Err(io::ErrorKind::Unsupported.into());
    };
    let (mut v, mut len) = (0, 4u32);
    // SAFETY: a live socket and a 4-byte out-parameter.
    match unsafe { getsockopt(fd, IPPROTO_TCP, opt, &mut v, &mut len) } {
        0 => Ok(v),
        _ => Err(io::Error::last_os_error()),
    }
}

/// `setsockopt` of option `i`.
pub fn set(fd: i32, i: usize, v: i32) -> io::Result<()> {
    let Some(opt) = OPTS[i] else {
        return Err(io::ErrorKind::Unsupported.into());
    };
    // SAFETY: a live socket and a 4-byte value.
    match unsafe { setsockopt(fd, IPPROTO_TCP, opt, &v, 4) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// pq_check_connection: whether the peer closed its end (POLLRDHUP), without
/// reading (Linux: POLLRDHUP; WaitEventSetCanReportClosed is true there and on
/// the kqueue platforms).
#[cfg(target_os = "linux")]
pub fn peer_closed(fd: i32) -> bool {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, n: u64, timeout: i32) -> i32;
    }
    const POLLRDHUP: i16 = 0x2000;
    const POLLERR: i16 = 0x8;
    const POLLHUP: i16 = 0x10;
    let mut p = PollFd {
        fd,
        events: POLLRDHUP,
        revents: 0,
    };
    // SAFETY: one pollfd on the stack, zero timeout.
    unsafe { poll(&mut p, 1, 0) > 0 && p.revents & (POLLRDHUP | POLLERR | POLLHUP) != 0 }
}

/// The BSDs and macOS: a kqueue read filter's EV_EOF (waiteventset.c's
/// WAIT_USE_KQUEUE does the same).
#[cfg(not(target_os = "linux"))]
pub fn peer_closed(fd: i32) -> bool {
    #[repr(C)]
    struct KEvent {
        ident: usize,
        filter: i16,
        flags: u16,
        fflags: u32,
        data: isize,
        udata: *mut u8,
    }
    #[repr(C)]
    struct TimeSpec {
        sec: i64,
        nsec: i64,
    }
    unsafe extern "C" {
        fn kqueue() -> i32;
        fn kevent(
            kq: i32,
            change: *const KEvent,
            nchange: i32,
            events: *mut KEvent,
            nevents: i32,
            timeout: *const TimeSpec,
        ) -> i32;
        fn close(fd: i32) -> i32;
    }
    const EVFILT_READ: i16 = -1;
    const EV_ADD: u16 = 1;
    const EV_EOF: u16 = 0x8000;
    // SAFETY: a fresh kqueue is registered with our socket and polled once
    // with a zero timeout; every pointer is to a local that outlives the call.
    unsafe {
        let kq = kqueue();
        if kq < 0 {
            return false;
        }
        let add = KEvent {
            ident: fd as usize,
            filter: EVFILT_READ,
            flags: EV_ADD,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let mut out = KEvent { ..add };
        let zero = TimeSpec { sec: 0, nsec: 0 };
        let n = kevent(kq, &add, 1, &mut out, 1, &zero);
        close(kq);
        n > 0 && out.filter == EVFILT_READ && out.flags & EV_EOF != 0
    }
}
