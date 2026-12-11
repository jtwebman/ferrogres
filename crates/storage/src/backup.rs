//! Online backups (xlog.c `do_pg_backup_start`, `do_pg_backup_stop`;
//! xlogbackup.c `build_backup_content`) and starting from one
//! (xlogrecovery.c `read_backup_label`, `read_tablespace_map`,
//! `CheckRecoveryConsistency`'s end of backup, xlog.c `ReachedEndOfBackup`).
//!
//! A backup starts at a forced checkpoint's redo point; `pg_backup_stop`
//! writes `XLOG_BACKUP_END` naming it, and replay of a copy started from
//! its `backup_label` is consistent once it passes that record.
//!
//! A backup taken on a standby (`BACKUP FROM: standby`) writes no
//! `XLOG_BACKUP_END`: it ends at the `minRecoveryPoint` of the
//! `pg_control` it copied last (`backupEndPoint`).
//!
//! ponytail: full_page_writes is always on here, so no `runningBackups`
//! counter.

use crate::control::ControlFile;
use crate::xlog::{self, Lsn, RM_XLOG_ID};
use crate::xlogreader::{Reader, Rec};
use crate::{Cluster, Smgr, u32_at, u64_at};
use errors::{PgError, Result, error, report, sqlstate};

pub const BACKUP_LABEL: &str = "backup_label";
pub const BACKUP_LABEL_OLD: &str = "backup_label.old";
pub const TABLESPACE_MAP: &str = "tablespace_map";
pub const TABLESPACE_MAP_OLD: &str = "tablespace_map.old";
pub const XLOG_BACKUP_END: u8 = 0x50;
pub const TABLESPACE_VERSION_DIRECTORY: &str = crate::smgr::TABLESPACE_VERSION_DIRECTORY;
const MAXPGPATH: usize = 1024;
const DB_SHUTDOWNED_IN_RECOVERY: u32 = 2;
const DB_IN_ARCHIVE_RECOVERY: u32 = 5;
/// `pg_control` offsets: minRecoveryPoint(TLI), backupStartPoint,
/// backupEndPoint, backupEndRequired.
const MIN_RECOVERY: usize = 144;
const BACKUP_START: usize = 160;
const BACKUP_END: usize = 168;
const BACKUP_END_REQUIRED: usize = 176;

fn hi(l: Lsn) -> u32 {
    (l >> 32) as u32
}
fn lo(l: Lsn) -> u32 {
    l as u32
}

/// `BackupState`.
#[derive(Clone, Debug, Default)]
pub struct BackupState {
    pub name: String,
    pub checkpoint: Lsn,
    pub start: Lsn,
    pub start_tli: u32,
    /// Unix seconds.
    pub start_time: i64,
    pub stop: Lsn,
    pub stop_tli: u32,
    pub stop_time: i64,
    pub in_recovery: bool,
}

/// A tablespace as `do_pg_backup_start` lists it (`tablespaceinfo`):
/// `path` is the link target (or `pg_tblspc/<oid>` for an in-place one),
/// `rpath` the path relative to the data folder if it lies inside it.
#[derive(Clone, Debug)]
pub struct Tablespace {
    pub oid: crate::Oid,
    pub path: String,
    pub rpath: Option<String>,
}

/// `build_backup_content`: the `backup_label` (or, `history`, the
/// backup history file); `time` formats Unix seconds in `log_timezone`.
pub fn label_content(
    s: &BackupState,
    history: bool,
    seg_size: u64,
    time: &dyn Fn(i64) -> String,
) -> String {
    let file = |tli, lsn: Lsn| xlog::seg_file_name(tli, lsn / seg_size, seg_size);
    let mut o = format!(
        "START WAL LOCATION: {:X}/{:08X} (file {})\n",
        hi(s.start),
        lo(s.start),
        file(s.start_tli, s.start)
    );
    if history {
        o += &format!(
            "STOP WAL LOCATION: {:X}/{:08X} (file {})\n",
            hi(s.stop),
            lo(s.stop),
            file(s.stop_tli, s.stop)
        );
    }
    o += &format!(
        "CHECKPOINT LOCATION: {:X}/{:08X}\nBACKUP METHOD: streamed\nBACKUP FROM: {}\nSTART TIME: {}\nLABEL: {}\nSTART TIMELINE: {}\n",
        hi(s.checkpoint),
        lo(s.checkpoint),
        if s.in_recovery { "standby" } else { "primary" },
        time(s.start_time),
        s.name,
        s.start_tli
    );
    if history {
        o += &format!(
            "STOP TIME: {}\nSTOP TIMELINE: {}\n",
            time(s.stop_time),
            s.stop_tli
        );
    }
    o
}

fn wal_level_error() -> PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "WAL level not sufficient for making an online backup"
    )
    .hint(
        "\"wal_level\" must be set to \"replica\" or \"logical\" at server start.",
        vec![],
    )
}

fn promoted_error() -> PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "the standby was promoted during online backup"
    )
    .hint(
        "This means that the backup being taken is corrupt and should not be used. Try taking another online backup.",
        vec![],
    )
}

fn io_err(what: &'static str, path: &str, e: &std::io::Error) -> PgError {
    let (code, m) = crate::smgr::file_error(e);
    PgError::new(
        errors::Severity::Error,
        code,
        what,
        errors::args![path.to_string(), m],
    )
}

impl Cluster {
    /// `wal_segment_size` (from `pg_control`, without opening the WAL).
    pub fn seg_size(&self) -> u64 {
        u32_at(&self.control.raw, 240) as u64
    }

    /// `XLogIsNeeded()`: wal_level replica or logical.
    fn wal_level_ok(&self) -> Result<bool> {
        Ok(self.buffers.with_wal(false, |w, _| Ok(w.wal_level()))? >= 1)
    }

    /// xlog.c `XLogRestorePoint`: an `XLOG_RESTORE_POINT` record
    /// `{rp_time, rp_name[MAXFNAMELEN]}` (`name` under 64 bytes); returns
    /// its end.
    pub fn restore_point(&self, name: &str) -> Result<Lsn> {
        use xlog::Put;
        let mut r = xlog::Record::new(RM_XLOG_ID, 0x70, 0);
        r.main.u64(xlog::timestamp_now() as u64);
        let mut n = [0u8; 64];
        n[..name.len()].copy_from_slice(name.as_bytes());
        r.main.extend_from_slice(&n);
        self.buffers
            .with_wal(true, |w, smgr| w.insert_simple(smgr, &r))
    }

    /// The pg_backup_start / BASE_BACKUP check that we are still what we
    /// were when the backup started.
    pub fn check_backup_promotion(&self, s: &BackupState) -> Result<()> {
        if self.in_recovery() != s.in_recovery {
            return Err(promoted_error());
        }
        Ok(())
    }

    /// `do_pg_backup_start`: a forced checkpoint (restartpoint on a
    /// standby), its redo point the backup's start, and the tablespaces
    /// with the `tablespace_map` text.
    pub fn backup_start(&self, name: &str) -> Result<(BackupState, Vec<Tablespace>, String)> {
        let in_recovery = self.in_recovery();
        if !in_recovery && !self.wal_level_ok()? {
            return Err(wal_level_error());
        }
        if name.len() > MAXPGPATH {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "backup label too long (max %d bytes)", MAXPGPATH as i32
            ));
        }
        if !in_recovery {
            // the checkpoint's segment holds no pages of an older timeline
            self.switch_wal()?;
        }
        // RequestCheckpoint(CHECKPOINT_FORCE | CHECKPOINT_WAIT): ours are
        // always immediate
        self.checkpoint()?;
        let control = ControlFile::read(&self.smgr)?;
        let cp = xlog::CONTROL_CHECKPOINT_COPY;
        let state = BackupState {
            name: name.to_string(),
            checkpoint: control.checkpoint,
            start: control.redo,
            start_tli: u32_at(&control.raw, cp + 8),
            start_time: xlog::unix_now(),
            in_recovery,
            ..Default::default()
        };
        let (spcs, map) = self.tablespaces()?;
        Ok((state, spcs, map))
    }

    /// The `pg_tblspc` loop of `do_pg_backup_start`.
    fn tablespaces(&self) -> Result<(Vec<Tablespace>, String)> {
        let root = self.smgr.root();
        let dir = root.join("pg_tblspc");
        let rd = std::fs::read_dir(&dir)
            .map_err(|e| io_err("could not open directory \"%s\": %m", "pg_tblspc", &e))?;
        let datadir = root.to_string_lossy().into_owned();
        let (mut out, mut map) = (Vec::new(), String::new());
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            let Ok(oid) = name.parse::<crate::Oid>() else {
                continue;
            };
            if name.starts_with('0') {
                continue;
            }
            let full = format!("pg_tblspc/{name}");
            let Ok(md) = std::fs::symlink_metadata(dir.join(&name)) else {
                continue;
            };
            let (path, rpath) = if md.file_type().is_symlink() {
                let Ok(target) = std::fs::read_link(dir.join(&name)) else {
                    continue;
                };
                let target = target.to_string_lossy().into_owned();
                let rpath = target
                    .strip_prefix(&datadir)
                    .and_then(|r| r.strip_prefix('/'))
                    .map(str::to_string);
                let mut esc = String::new();
                for ch in target.chars() {
                    if matches!(ch, '\n' | '\r' | '\\') {
                        esc.push('\\');
                    }
                    esc.push(ch);
                }
                map += &format!("{name} {esc}\n");
                (target, rpath)
            } else if md.is_dir() {
                (full.clone(), Some(full))
            } else {
                continue;
            };
            out.push(Tablespace { oid, path, rpath });
        }
        Ok((out, map))
    }

    /// `do_pg_backup_stop` up to the archive wait: on a primary
    /// `XLOG_BACKUP_END`, a segment switch and the backup history file;
    /// on a standby the end is `minRecoveryPoint`.
    pub fn backup_stop(&self, s: &mut BackupState, time: &dyn Fn(i64) -> String) -> Result<()> {
        let in_recovery = self.in_recovery();
        if !in_recovery && !self.wal_level_ok()? {
            return Err(wal_level_error());
        }
        if s.in_recovery && !in_recovery {
            return Err(promoted_error());
        }
        if in_recovery {
            self.update_min_recovery_point()?;
            let c = ControlFile::read(&self.smgr)?;
            s.stop = u64_at(&c.raw, MIN_RECOVERY);
            s.stop_tli = u32_at(&c.raw, MIN_RECOVERY + 8);
            return Ok(());
        }
        let mut r = xlog::Record::new(RM_XLOG_ID, XLOG_BACKUP_END, 0);
        r.main.extend_from_slice(&s.start.to_le_bytes());
        let (stop, tli, seg) = self.buffers.with_wal(true, |w, smgr| {
            let end = w.insert_simple(smgr, &r)?;
            Ok((end, w.timeline(), w.seg_size()))
        })?;
        s.stop = stop;
        s.stop_tli = tli;
        self.switch_wal()?;
        s.stop_time = xlog::unix_now();
        let name = history_file_name(s, seg);
        let path = format!("pg_wal/{name}");
        let content = label_content(s, true, seg, time);
        std::fs::write(self.smgr.root().join(&path), content)
            .map_err(|e| io_err("could not write file \"%s\": %m", &path, &e))?;
        self.cleanup_backup_history();
        Ok(())
    }

    /// `CleanupBackupHistory`: history files already archived go; the
    /// others get their `.ready` ([`crate::xlogarchive::check_done`]).
    fn cleanup_backup_history(&self) {
        let mode = self.buffers.wal_settings.archive_mode;
        let Ok(names) = self.smgr.list_dir("pg_wal") else {
            return;
        };
        for (n, _) in names {
            if !is_backup_history_file(&n) {
                continue;
            }
            if crate::xlogarchive::check_done(&self.smgr, &n, mode) {
                let _ = self.smgr.remove_file(&format!("pg_wal/{n}"));
                crate::xlogarchive::cleanup(&self.smgr, &n);
            }
        }
    }

    /// The end of `do_pg_backup_stop`: wait for the archiver to have the
    /// last segment and the history file (`notice` gets stock's NOTICEs
    /// and WARNINGs; `interrupted` is CHECK_FOR_INTERRUPTS).
    pub fn backup_wait_archived(
        &self,
        s: &BackupState,
        notice: &mut dyn FnMut(PgError),
        interrupted: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        let mode = self.buffers.wal_settings.archive_mode;
        let active = if s.in_recovery || self.in_recovery() {
            mode == crate::xlogarchive::ARCHIVE_MODE_ALWAYS
        } else {
            mode != crate::xlogarchive::ARCHIVE_MODE_OFF
        };
        if !active {
            notice(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "WAL archiving is not enabled; you must ensure that all required WAL segments are copied through other means to complete the backup"
            ));
            return Ok(());
        }
        let seg = self.seg_size();
        let last = xlog::seg_file_name(s.stop_tli, (s.stop - 1) / seg, seg);
        let hist = history_file_name(s, seg);
        let (mut waits, mut warn_after, mut reported) = (0, 60, false);
        while crate::xlogarchive::is_busy(&self.smgr, &last)
            || crate::xlogarchive::is_busy(&self.smgr, &hist)
        {
            interrupted()?;
            if !reported && waits > 5 {
                notice(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "base backup done, waiting for required WAL segments to be archived"
                ));
                reported = true;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
            waits += 1;
            if waits >= warn_after {
                warn_after *= 2;
                notice(
                    report!(
                        Warning,
                        sqlstate::WARNING,
                        "still waiting for all required WAL segments to be archived (%d seconds elapsed)",
                        waits
                    )
                    .hint(
                        "Check that your \"archive_command\" is executing properly.  You can safely cancel this backup, but the database backup will not be usable without all the WAL segments.",
                        vec![],
                    ),
                );
            }
        }
        notice(report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "all required WAL segments have been archived"
        ));
        Ok(())
    }

    /// `UpdateMinRecoveryPoint` on a standby: `minRecoveryPoint` covers
    /// everything replayed so far, so the pages a backup copied (and the
    /// `pg_control` it copies last) are consistent once replay passes it.
    pub fn update_min_recovery_point(&self) -> Result<()> {
        if !self.in_recovery() {
            return Ok(());
        }
        let _one = self.checkpointing.lock().unwrap_or_else(|e| e.into_inner());
        let _control = (self.buffers.min_recovery.lock.lock()).unwrap_or_else(|e| e.into_inner());
        let end = self
            .recovery
            .replay_end
            .load(std::sync::atomic::Ordering::SeqCst);
        let tli = self
            .recovery
            .replay_tli
            .load(std::sync::atomic::Ordering::SeqCst);
        let control = ControlFile::read(&self.smgr)?;
        if u64_at(&control.raw, MIN_RECOVERY) >= end {
            return Ok(());
        }
        let mut w = xlog::Wal::new(&self.smgr, &control.raw)?;
        w.control[MIN_RECOVERY..MIN_RECOVERY + 8].copy_from_slice(&end.to_le_bytes());
        w.control[MIN_RECOVERY + 8..MIN_RECOVERY + 12].copy_from_slice(&tli.to_le_bytes());
        w.set_state(&self.smgr, u32_at(&control.raw, 16))
    }

    /// `ReachedEndOfBackup`: replay passed the backup's end (`end`, on
    /// `tli`): `pg_control` forgets the backup.
    pub(crate) fn reached_end_of_backup(&self, end: Lsn, tli: u32) -> Result<()> {
        let _one = self.checkpointing.lock().unwrap_or_else(|e| e.into_inner());
        let _control = (self.buffers.min_recovery.lock.lock()).unwrap_or_else(|e| e.into_inner());
        let control = ControlFile::read(&self.smgr)?;
        let mut w = xlog::Wal::new(&self.smgr, &control.raw)?;
        let c = &mut w.control;
        if u64_at(c, MIN_RECOVERY) < end {
            c[MIN_RECOVERY..MIN_RECOVERY + 8].copy_from_slice(&end.to_le_bytes());
            c[MIN_RECOVERY + 8..MIN_RECOVERY + 12].copy_from_slice(&tli.to_le_bytes());
        }
        c[BACKUP_START..BACKUP_END_REQUIRED + 4].fill(0);
        w.set_state(&self.smgr, u32_at(&control.raw, 16))
    }
}

/// What `lstat` says of a file BASE_BACKUP sends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    File,
    Dir,
    Link,
    Other,
}

#[derive(Clone, Copy, Debug)]
pub struct FileStat {
    pub kind: FileKind,
    pub size: u64,
    pub mode: u32,
    pub mtime: i64,
    pub uid: u32,
    pub gid: u32,
}

/// `lstat` of `path` (relative to the data folder, or absolute).
pub fn lstat(smgr: &Smgr, path: &str) -> std::io::Result<FileStat> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(smgr.root().join(path))?;
    let t = m.file_type();
    Ok(FileStat {
        kind: if t.is_symlink() {
            FileKind::Link
        } else if t.is_dir() {
            FileKind::Dir
        } else if t.is_file() {
            FileKind::File
        } else {
            FileKind::Other
        },
        size: m.len(),
        mode: m.mode(),
        mtime: m.mtime(),
        uid: m.uid(),
        gid: m.gid(),
    })
}

/// The names in directory `path` (`ReadDir`).
pub fn read_dir(smgr: &Smgr, path: &str) -> Result<Vec<String>> {
    let rd = std::fs::read_dir(smgr.root().join(path))
        .map_err(|e| io_err("could not open directory \"%s\": %m", path, &e))?;
    Ok(rd
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect())
}

/// `readlink`.
pub fn read_link(smgr: &Smgr, path: &str) -> Result<String> {
    std::fs::read_link(smgr.root().join(path))
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| io_err("could not read symbolic link \"%s\": %m", path, &e))
}

/// `BackupHistoryFileName`.
fn history_file_name(s: &BackupState, seg: u64) -> String {
    format!(
        "{}.{:08X}.backup",
        xlog::seg_file_name(s.stop_tli, s.start / seg, seg),
        s.start % seg
    )
}

/// `IsBackupHistoryFileName`.
fn is_backup_history_file(n: &str) -> bool {
    n.len() > 24
        && n.as_bytes()[..24]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'A'..=b'F'))
        && n.ends_with(".backup")
}

/// Replay's view of the base backup it starts from (xlogrecovery.c
/// `backupStartPoint`, `backupEndPoint`, `backupEndRequired`).
#[derive(Debug, Default)]
pub(crate) struct BackupEnd {
    start: Lsn,
    end: Lsn,
    required: bool,
}

impl BackupEnd {
    pub fn from_control(raw: &[u8]) -> BackupEnd {
        BackupEnd {
            start: u64_at(raw, BACKUP_START),
            end: u64_at(raw, BACKUP_END),
            required: raw[BACKUP_END_REQUIRED] != 0,
        }
    }

    /// Not consistent yet: the end of the backup is still ahead.
    pub fn pending(&self) -> bool {
        self.start != 0 || self.required
    }

    /// After replaying `r`: has the backup ended (CheckRecoveryConsistency)?
    /// Its end is the backup's `XLOG_BACKUP_END` (xlogrecovery_redo) or,
    /// taken on a standby, the end point from `pg_control`. Then LOG and
    /// forget it.
    pub fn replayed(&mut self, r: &Rec, end: Lsn, log: &mut dyn FnMut(PgError)) -> bool {
        if self.start != 0
            && r.rmid == RM_XLOG_ID
            && r.op() == XLOG_BACKUP_END
            && r.main.len() >= 8
            && u64_at(&r.main, 0) == self.start
        {
            self.end = end;
        }
        if self.end == 0 || self.end > end {
            return false;
        }
        log(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "completed backup recovery with redo LSN %X/%08X and end LSN %X/%08X",
            hi(self.start),
            lo(self.start),
            hi(self.end),
            lo(self.end)
        ));
        *self = BackupEnd::default();
        true
    }

    /// xlog.c's check at the end of recovery.
    pub fn check_end(&self) -> Result<()> {
        if self.pending() {
            return Err(report!(
                Fatal,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "WAL ends before end of online backup"
            )
            .hint(
                "All WAL generated while online backup was taken must be available at recovery.",
                vec![],
            ));
        }
        Ok(())
    }
}

fn invalid(file: &str) -> PgError {
    report!(
        Fatal,
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "invalid data in file \"%s\"",
        file.to_string()
    )
}

/// `%X/%08X`.
fn parse_lsn(s: &str) -> Option<Lsn> {
    let (h, l) = s.split_once('/')?;
    Some(u64::from_str_radix(h, 16).ok()? << 32 | u64::from_str_radix(l, 16).ok()?)
}

/// The `backup_label` fields recovery needs.
struct Label {
    redo: Lsn,
    tli: u32,
    checkpoint: Lsn,
    /// `BACKUP FROM: standby`.
    from_standby: bool,
}

/// `read_backup_label`.
fn parse_label(text: &str) -> Result<Label> {
    let bad = || invalid(BACKUP_LABEL);
    let mut lines = text.lines();
    // START WAL LOCATION: %X/%08X (file %08X%16s)
    let l = lines.next().ok_or_else(bad)?;
    let rest = l.strip_prefix("START WAL LOCATION: ").ok_or_else(bad)?;
    let (lsn, file) = rest.split_once(" (file ").ok_or_else(bad)?;
    let redo = parse_lsn(lsn).ok_or_else(bad)?;
    let file = file.strip_suffix(')').ok_or_else(bad)?;
    let tli = (file.get(..8))
        .and_then(|t| u32::from_str_radix(t, 16).ok())
        .ok_or_else(bad)?;
    let l = lines.next().ok_or_else(bad)?;
    let checkpoint = (l.strip_prefix("CHECKPOINT LOCATION: "))
        .and_then(parse_lsn)
        .ok_or_else(bad)?;
    let mut from_standby = false;
    for l in lines {
        if l == "BACKUP FROM: standby" {
            from_standby = true;
        }
        if let Some(t) = l.strip_prefix("START TIMELINE: ") {
            let t: u32 = t.trim().parse().map_err(|_| bad())?;
            if t != tli {
                return Err(bad().detail(
                    "Timeline ID parsed is %u, but expected %u.",
                    errors::args![t, tli],
                ));
            }
        }
        if l.starts_with("INCREMENTAL FROM LSN: ") {
            return Err(report!(
                Fatal,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "this is an incremental backup, not a data directory"
            )
            .hint(
                "Use pg_combinebackup to reconstruct a valid data directory.",
                vec![],
            ));
        }
    }
    Ok(Label {
        redo,
        tli,
        checkpoint,
        from_standby,
    })
}

/// `read_tablespace_map`: `(oid, path)` lines, backslash-escaped.
fn parse_tablespace_map(text: &[u8]) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    let (mut cur, mut esc) = (Vec::new(), false);
    for &ch in text {
        if !esc && (ch == b'\n' || ch == b'\r') {
            if cur.is_empty() {
                continue;
            }
            let s = String::from_utf8_lossy(&cur).into_owned();
            let Some((oid, path)) = s.split_once(' ') else {
                return Err(invalid(TABLESPACE_MAP));
            };
            if oid.is_empty() || path.is_empty() || oid.parse::<crate::Oid>().is_err() {
                return Err(invalid(TABLESPACE_MAP));
            }
            out.push((oid.to_string(), path.to_string()));
            cur.clear();
        } else if !esc && ch == b'\\' {
            esc = true;
        } else {
            cur.push(ch);
            esc = false;
        }
    }
    if !cur.is_empty() || esc {
        return Err(invalid(TABLESPACE_MAP));
    }
    Ok(out)
}

/// Startup with a `backup_label` (xlogrecovery.c `InitWalRecovery`,
/// xlog.c `StartupXLOG`): replay is to start at the label's checkpoint,
/// so `pg_control` gets it, with `backupStartPoint` and
/// `backupEndRequired` (consistency waits for `XLOG_BACKUP_END`); the
/// `tablespace_map` links are made; both files are renamed `.old`.
/// Returns whether there was a label. Call before opening the cluster.
pub fn read_backup_label(smgr: &Smgr, log: &mut dyn FnMut(PgError)) -> Result<bool> {
    let root = smgr.root().to_path_buf();
    let datadir = root.to_string_lossy().into_owned();
    let text = match std::fs::read(root.join(BACKUP_LABEL)) {
        Ok(t) => String::from_utf8_lossy(&t).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if root.join(TABLESPACE_MAP).exists() {
                let _ = std::fs::remove_file(root.join(TABLESPACE_MAP_OLD));
                let _ = std::fs::rename(root.join(TABLESPACE_MAP), root.join(TABLESPACE_MAP_OLD));
                log(report!(
                    Log,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "ignoring file \"%s\" because no file \"%s\" exists",
                    TABLESPACE_MAP,
                    BACKUP_LABEL
                )
                .detail(
                    "File \"%s\" was renamed to \"%s\".",
                    errors::args![TABLESPACE_MAP, TABLESPACE_MAP_OLD],
                ));
            }
            let control = ControlFile::read(smgr)?;
            let start = u64_at(&control.raw, BACKUP_START);
            if start != 0 {
                log(report!(
                    Log,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "restarting backup recovery with redo LSN %X/%08X",
                    hi(start),
                    lo(start)
                ));
            }
            return Ok(false);
        }
        Err(e) => {
            let mut e = io_err("could not read file \"%s\": %m", BACKUP_LABEL, &e);
            e.severity = errors::Severity::Fatal;
            return Err(e);
        }
    };
    let label = parse_label(&text)?;
    log(report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "starting backup recovery with redo LSN %X/%08X, checkpoint LSN %X/%08X, on timeline ID %u",
        hi(label.redo),
        lo(label.redo),
        hi(label.checkpoint),
        lo(label.checkpoint),
        label.tli
    ));
    let mut control = ControlFile::read(smgr)?;
    control.timeline = label.tli;
    let hint = "If you are restoring from a backup, touch \"%s/recovery.signal\" or \"%s/standby.signal\" and add required recovery options.\nIf you are not restoring from a backup, try removing the file \"%s/backup_label\".\nBe careful: removing \"%s/backup_label\" will result in a corrupt cluster if restoring from a backup.";
    let hint_args = || {
        errors::args![
            datadir.clone(),
            datadir.clone(),
            datadir.clone(),
            datadir.clone()
        ]
    };
    // archive recovery fetches the WAL (restore_command, streaming) when
    // replay starts and checks the record then; pg_control gets the
    // label's redo point until it does (standby::run)
    let archive = [
        crate::standby::STANDBY_SIGNAL,
        crate::standby::RECOVERY_SIGNAL,
    ]
    .iter()
    .any(|f| smgr.file_exists(f));
    let ckpt = match Reader::new(smgr, &control).read(label.checkpoint, None)? {
        Ok(r)
            if r.rmid == RM_XLOG_ID
                && matches!(
                    r.op(),
                    xlog::XLOG_CHECKPOINT_SHUTDOWN | xlog::XLOG_CHECKPOINT_ONLINE
                )
                && r.main.len() >= 96 =>
        {
            Some(r)
        }
        Err(_) if archive => None,
        _ => {
            return Err(report!(
                Fatal,
                sqlstate::INTERNAL_ERROR,
                "could not locate required checkpoint record at %X/%08X",
                hi(label.checkpoint),
                lo(label.checkpoint)
            )
            .hint(hint, hint_args()));
        }
    };
    let redo = ckpt.as_ref().map_or(label.redo, |r| u64_at(&r.main, 0));
    if ckpt.is_some()
        && redo < label.checkpoint
        && Reader::new(smgr, &control).read(redo, None)?.is_err()
    {
        return Err(report!(
            Fatal,
            sqlstate::INTERNAL_ERROR,
            "could not find redo location %X/%08X referenced by checkpoint record at %X/%08X",
            hi(redo),
            lo(redo),
            hi(label.checkpoint),
            lo(label.checkpoint)
        )
        .hint(hint, hint_args()));
    }
    // read_tablespace_map and the links
    let have_map = match std::fs::read(root.join(TABLESPACE_MAP)) {
        Ok(t) => {
            for (oid, path) in parse_tablespace_map(&t)? {
                let link = format!("pg_tblspc/{oid}");
                let at = root.join(&link);
                // remove_tablespace_symlink
                if let Ok(md) = std::fs::symlink_metadata(&at) {
                    let _ = if md.is_dir() {
                        std::fs::remove_dir(&at)
                    } else {
                        std::fs::remove_file(&at)
                    };
                }
                #[cfg(unix)]
                std::os::unix::fs::symlink(&path, &at)
                    .map_err(|e| io_err("could not create symbolic link \"%s\": %m", &link, &e))?;
            }
            true
        }
        Err(_) => false,
    };
    // a backup taken on a standby ends at the minRecoveryPoint of its
    // pg_control (backupEndPoint)
    let mut end = 0;
    if label.from_standby {
        let state = u32_at(&control.raw, 16);
        if state != DB_IN_ARCHIVE_RECOVERY && state != DB_SHUTDOWNED_IN_RECOVERY {
            return Err(report!(
                Fatal,
                sqlstate::INTERNAL_ERROR,
                "backup_label contains data inconsistent with control file"
            )
            .hint(
                "This means that the backup is corrupted and you will have to use another backup for recovery.",
                vec![],
            ));
        }
        end = u64_at(&control.raw, MIN_RECOVERY);
    }
    // StartupXLOG: pg_control starts from the label's checkpoint
    let mut w = xlog::Wal::new(smgr, &control.raw)?;
    let c = &mut w.control;
    let cp = xlog::CONTROL_CHECKPOINT_COPY;
    match &ckpt {
        Some(r) => c[cp..cp + 96].copy_from_slice(&r.main[..96]),
        // (pg_control of a standby backup points at that checkpoint)
        None if u64_at(c, 32) != label.checkpoint => {
            c[cp..cp + 8].copy_from_slice(&redo.to_le_bytes());
            c[cp + 8..cp + 12].copy_from_slice(&label.tli.to_le_bytes());
        }
        None => {}
    }
    c[32..40].copy_from_slice(&label.checkpoint.to_le_bytes());
    if u64_at(c, MIN_RECOVERY) < redo {
        c[MIN_RECOVERY..MIN_RECOVERY + 8].copy_from_slice(&redo.to_le_bytes());
        c[MIN_RECOVERY + 8..MIN_RECOVERY + 12].copy_from_slice(&label.tli.to_le_bytes());
    }
    c[BACKUP_START..BACKUP_START + 8].copy_from_slice(&redo.to_le_bytes());
    c[BACKUP_END..BACKUP_END + 8].copy_from_slice(&end.to_le_bytes());
    c[BACKUP_END_REQUIRED] = 1;
    w.set_state(smgr, DB_IN_ARCHIVE_RECOVERY)?;
    let rename = |from: &str, to: &str| -> Result<()> {
        let _ = std::fs::remove_file(root.join(to));
        std::fs::rename(root.join(from), root.join(to)).map_err(|e| {
            let (code, m) = crate::smgr::file_error(&e);
            report!(
                Fatal,
                code,
                "could not rename file \"%s\" to \"%s\": %m",
                from,
                to,
                m
            )
        })
    };
    rename(BACKUP_LABEL, BACKUP_LABEL_OLD)?;
    if have_map {
        rename(TABLESPACE_MAP, TABLESPACE_MAP_OLD)?;
    }
    smgr.sync_dir(".")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_round_trip() {
        let s = BackupState {
            name: "x".into(),
            checkpoint: 0x1_0000_0060,
            start: 0x1_0000_0028,
            start_tli: 1,
            ..Default::default()
        };
        let t = label_content(&s, false, 16 << 20, &|_| "2026-01-01 00:00:00 UTC".into());
        assert!(t.starts_with("START WAL LOCATION: 1/00000028 (file 000000010000000100000000)\n"));
        let l = parse_label(&t).unwrap();
        assert_eq!((l.redo, l.tli, l.checkpoint), (s.start, 1, s.checkpoint));
        assert!(parse_label("START WAL LOCATION: x\n").is_err());
        let m = parse_tablespace_map(b"16384 /a\\\\b c\n16385 /d\n").unwrap();
        assert_eq!(m[0], ("16384".into(), "/a\\b c".into()));
        assert_eq!(m.len(), 2);
        assert!(parse_tablespace_map(b"16384\n").is_err());
        let name = history_file_name(&BackupState { stop_tli: 1, ..s }, 16 << 20);
        assert_eq!(name, "000000010000000100000000.00000028.backup");
        assert!(is_backup_history_file(&name));
    }
}
