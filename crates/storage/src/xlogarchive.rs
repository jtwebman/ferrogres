//! Archive status files (xlogarchive.c): `pg_wal/archive_status/<xlog>.ready`
//! marks a completed segment the archiver still has to copy, `.done` one it
//! copied (or that needs no archiving). The archiver loop itself is the
//! server's (pgarch.c); these are the file operations both sides share.

use crate::Smgr;

/// `archive_mode`: off, on, always (`ArchiveMode`).
pub const ARCHIVE_MODE_OFF: u8 = 0;
pub const ARCHIVE_MODE_ON: u8 = 1;
pub const ARCHIVE_MODE_ALWAYS: u8 = 2;

const DIR: &str = "pg_wal/archive_status";

/// `StatusFilePath`.
fn status_path(xlog: &str, suffix: &str) -> String {
    format!("{DIR}/{xlog}{suffix}")
}

/// `XLogArchiveNotify`: create `<xlog>.ready`. A failure is left for
/// [`check_done`] to retry (stock LOGs it).
pub fn notify(smgr: &Smgr, xlog: &str) {
    let path = status_path(xlog, ".ready");
    let _ = smgr.replace_file(&format!("{path}.tmp"), &path, &[]);
}

/// A standby got segment (or history file) `xlog` from the archive or the
/// primary (xlogarchive.c `XLogArchiveForceDone`, or `XLogArchiveNotify`
/// with archive_mode=always): it is archived already, or to be.
pub fn received(smgr: &Smgr, xlog: &str, mode: u8) {
    if mode == ARCHIVE_MODE_ALWAYS {
        notify(smgr, xlog);
        return;
    }
    let done = status_path(xlog, ".done");
    let _ = smgr.remove_file(&status_path(xlog, ".ready"));
    let _ = smgr.replace_file(&format!("{done}.tmp"), &done, &[]);
}

/// `XLogArchiveCheckDone`: may segment `xlog` be removed or recycled?
/// Not while it waits for the archiver; a segment with neither status file
/// gets its `.ready` (again) and is kept.
pub fn check_done(smgr: &Smgr, xlog: &str, mode: u8) -> bool {
    if mode == ARCHIVE_MODE_OFF {
        return true;
    }
    let done = |s: &Smgr| s.file_exists(&status_path(xlog, ".done"));
    if done(smgr) {
        return true;
    }
    if smgr.file_exists(&status_path(xlog, ".ready")) {
        return false;
    }
    // the archiver may just have finished
    if done(smgr) {
        return true;
    }
    notify(smgr, xlog);
    false
}

/// `XLogArchiveIsBusy`: is `xlog` still waiting for the archiver? Not
/// if it is archived or gone.
pub fn is_busy(smgr: &Smgr, xlog: &str) -> bool {
    let done = |s: &Smgr| s.file_exists(&status_path(xlog, ".done"));
    if done(smgr) {
        return false;
    }
    if smgr.file_exists(&status_path(xlog, ".ready")) {
        return true;
    }
    // the archiver may just have finished
    !done(smgr) && segment_exists(smgr, xlog)
}

/// `XLogArchiveCleanup`: the segment is gone, so are its status files.
pub fn cleanup(smgr: &Smgr, xlog: &str) {
    let _ = smgr.remove_file(&status_path(xlog, ".done"));
    let _ = smgr.remove_file(&status_path(xlog, ".ready"));
}

/// pgarch.c `pgarch_readyXlog`: the files waiting to be archived, timeline
/// history files first, then oldest (by name) first.
pub fn ready_files(smgr: &Smgr) -> Vec<String> {
    let mut v: Vec<String> = (smgr.list_dir(DIR).unwrap_or_default().into_iter())
        .filter_map(|(n, _)| n.strip_suffix(".ready").map(str::to_string))
        .filter(|n| n.len() <= 64 && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'.'))
        .collect();
    v.sort_by_key(|n| (!n.ends_with(".history"), n.clone()));
    v
}

/// pgarch.c `pgarch_archiveDone`: rename `.ready` to `.done`.
pub fn mark_done(smgr: &Smgr, xlog: &str) -> std::io::Result<()> {
    smgr.rename_file(&status_path(xlog, ".ready"), &status_path(xlog, ".done"))?;
    let _ = smgr.sync(DIR);
    Ok(())
}

/// Does `pg_wal/<xlog>` still exist (pgarch.c's orphan `.ready` check)?
pub fn segment_exists(smgr: &Smgr, xlog: &str) -> bool {
    smgr.file_exists(&format!("pg_wal/{xlog}"))
}

/// Remove an orphan `.ready` (its segment is gone).
pub fn remove_ready(smgr: &Smgr, xlog: &str) -> std::io::Result<()> {
    smgr.remove_file(&status_path(xlog, ".ready"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_files() {
        let dir = std::env::temp_dir().join(format!("xlogarchive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(DIR)).unwrap();
        let smgr = Smgr::new(&dir);
        let a = "000000010000000000000002";
        let b = "000000010000000000000001";
        assert!(check_done(&smgr, a, ARCHIVE_MODE_OFF));
        // neither file: .ready is (re)created, segment kept
        assert!(!check_done(&smgr, a, ARCHIVE_MODE_ON));
        notify(&smgr, b);
        notify(&smgr, "00000002.history");
        assert_eq!(ready_files(&smgr), ["00000002.history", b, a]);
        mark_done(&smgr, a).unwrap();
        assert!(check_done(&smgr, a, ARCHIVE_MODE_ON));
        assert!(!check_done(&smgr, b, ARCHIVE_MODE_ON));
        cleanup(&smgr, a);
        assert!(!smgr.file_exists(&status_path(a, ".done")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
