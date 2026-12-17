//! `pg_fsync` as stock does it by default: plain `fsync(2)`. std's
//! `File::sync_all` is `F_FULLFSYNC` on macOS (stock's opt-in
//! `fsync_writethrough`), some 30 times slower, which a flush per commit
//! can't afford.
//! Also `preadv(2)` for combined block reads ([`preadv_file`]).
// unsafe-ffi-only: plain libc calls on an open file's descriptor; no input data to fuzz.

use std::os::fd::AsRawFd;

unsafe extern "C" {
    fn fsync(fd: i32) -> i32;
    fn fdatasync(fd: i32) -> i32;
    fn preadv(fd: i32, iov: *const IoVec, iovcnt: i32, offset: i64) -> isize;
}

#[cfg(target_os = "linux")]
unsafe extern "C" {
    fn posix_fallocate(fd: i32, offset: i64, len: i64) -> i32;
}

/// `FileFallocate`: reserve `len` bytes at `offset` without writing them.
/// False where the OS or file system can't (the caller writes zeros).
pub fn fallocate_file(f: &std::fs::File, offset: u64, len: u64) -> std::io::Result<bool> {
    #[cfg(target_os = "linux")]
    {
        match unsafe { posix_fallocate(f.as_raw_fd(), offset as i64, len as i64) } {
            0 => Ok(true),
            22 | 95 => Ok(false), // EINVAL, EOPNOTSUPP
            e => Err(std::io::Error::from_raw_os_error(e)),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (f, offset, len);
        Ok(false)
    }
}

/// `struct iovec`.
#[repr(C)]
struct IoVec {
    base: *mut u8,
    len: usize,
}

pub fn fsync_file(f: &std::fs::File) -> std::io::Result<()> {
    if unsafe { fsync(f.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// `fdatasync(2)` (`pg_fdatasync`): the data, and only the metadata needed
/// to read it back.
pub fn fdatasync_file(f: &std::fs::File) -> std::io::Result<()> {
    if unsafe { fdatasync(f.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// One `preadv(2)` into `bufs` at `offset`: the bytes read (short at end
/// of file, or if the OS stops early).
pub fn preadv_file(
    f: &std::fs::File,
    bufs: &mut [&mut [u8]],
    offset: u64,
) -> std::io::Result<usize> {
    let iov: Vec<IoVec> = (bufs.iter_mut())
        .map(|b| IoVec {
            base: b.as_mut_ptr(),
            len: b.len(),
        })
        .collect();
    let n = unsafe { preadv(f.as_raw_fd(), iov.as_ptr(), iov.len() as i32, offset as i64) };
    if n < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(n as usize)
    }
}
