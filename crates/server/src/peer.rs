//! Peer authentication's OS calls (auth.c `auth_peer`): the uid of the
//! process at the other end of a Unix socket, and that uid's user name.
// unsafe-ffi-only: getpeereid / getsockopt(SO_PEERCRED) on our own socket fd and getpwuid_r into local buffers; no client data reaches them.

use std::ffi::CStr;
use std::io;

unsafe extern "C" {
    #[cfg(not(target_os = "linux"))]
    fn getpeereid(s: i32, uid: *mut u32, gid: *mut u32) -> i32;
    #[cfg(target_os = "linux")]
    fn getsockopt(s: i32, level: i32, name: i32, val: *mut i32, len: *mut u32) -> i32;
    fn getpwuid_r(uid: u32, pw: *mut u64, buf: *mut u8, len: usize, res: *mut *mut u64) -> i32;
}

/// `getpeereid`: the peer's effective uid.
pub fn peer_uid(fd: i32) -> io::Result<u32> {
    #[cfg(not(target_os = "linux"))]
    {
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: two out-parameters on the stack.
        if unsafe { getpeereid(fd, &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(uid)
    }
    #[cfg(target_os = "linux")]
    {
        // struct ucred { pid_t pid; uid_t uid; gid_t gid; }
        let mut cred = [0i32; 3];
        let mut len = 12u32;
        // SAFETY: SOL_SOCKET (1), SO_PEERCRED (17) into a 12-byte buffer.
        if unsafe { getsockopt(fd, 1, 17, cred.as_mut_ptr(), &mut len) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(cred[1] as u32)
    }
}

/// `getpwuid_r`: the user name of `uid`; `Ok(None)` if there is none.
pub fn user_name(uid: u32) -> io::Result<Option<String>> {
    // struct passwd starts with `char *pw_name` on Linux and the BSDs;
    // 128 bytes covers the whole struct on both.
    let mut pw = [0u64; 16];
    let mut buf = vec![0u8; 1024];
    let mut res: *mut u64 = std::ptr::null_mut();
    // SAFETY: every pointer is to a live local buffer of the given size.
    let rc = unsafe { getpwuid_r(uid, pw.as_mut_ptr(), buf.as_mut_ptr(), buf.len(), &mut res) };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    if res.is_null() {
        return Ok(None);
    }
    // SAFETY: getpwuid_r succeeded, so pw_name points into `buf`, NUL-terminated.
    let name = unsafe { CStr::from_ptr(pw[0] as *const std::ffi::c_char) };
    Ok(Some(name.to_string_lossy().into_owned()))
}
