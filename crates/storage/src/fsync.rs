//! `pg_fsync` as stock does it by default: plain `fsync(2)`. std's
//! `File::sync_all` is `F_FULLFSYNC` on macOS (stock's opt-in
//! `fsync_writethrough`), some 30 times slower, which a flush per commit
//! can't afford.
// unsafe-ffi-only: one libc call on an open file's descriptor; no input data to fuzz.

use std::os::fd::AsRawFd;

unsafe extern "C" {
    fn fsync(fd: i32) -> i32;
    fn fdatasync(fd: i32) -> i32;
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
