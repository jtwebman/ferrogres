//! Temporary files that sorts and hash joins spill to past `work_mem`
//! (src/backend/storage/file/fd.c temporary files, buffile.c `BufFile`).
//!
//! They are not relations, so they don't go through [`crate::smgr`] (as
//! upstream's buffile.c sits on fd.c, not on smgr/md.c): plain files in
//! `base/pgsql_tmp` or a temp tablespace's `pgsql_tmp`, named
//! `pgsql_tmp<pid>.<n>`, buffered a block at a time. Writes append; reads
//! go anywhere ([`BufFile::seek`]), also while the file still grows (a
//! tuplestore's readers follow its writer). A file is deleted when its [`BufFile`] drops:
//! at the end of its use, or when the executor state holding it goes away
//! after an error (fd.c's resource owner cleanup). Files left by a crash
//! are swept at server start ([`remove_temp_files`]).
//!
//! ponytail: one OS file per BufFile (stock splits at 1GB segments).

use crate::Oid;
use crate::smgr::{
    DEFAULT_TABLESPACE, GLOBAL_TABLESPACE, Smgr, TABLESPACE_VERSION_DIRECTORY, file_error,
};
use errors::{PgError, Result, error, sqlstate};
use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// `PG_TEMP_FILES_DIR`, `PG_TEMP_FILE_PREFIX`.
pub const PG_TEMP_FILES_DIR: &str = "pgsql_tmp";
pub const PG_TEMP_FILE_PREFIX: &str = "pgsql_tmp";

/// Called with a deleted temporary file's path and size, and the
/// `log_temp_files` threshold.
pub type OnClose = Box<dyn Fn(&str, u64, i32)>;

/// How many temporary files a session keeps open for writing at once
/// (fd.c's VFD cache closes and reopens files past `max_files_per_process`;
/// a hash join may have thousands of batch files).
const MAX_OPEN: usize = 64;

/// What a session's files buffer at most between them beyond a block each:
/// up to [`MAX_CHUNK`] each while there are few, as fewer, larger writes
/// and reads cost much less than one per block (about 6x on macOS).
const BUFFERED: usize = 1 << 20;
const MAX_CHUNK: usize = 64 * 1024;

/// A session's temporary files (fd.c's per-backend state).
pub struct TempFiles {
    root: PathBuf,
    pid: i32,
    /// `tempFileCounter`.
    counter: Cell<u64>,
    /// `temporary_files_size`: bytes in the open temporary files.
    used: Cell<u64>,
    /// `temp_file_limit` in kB, -1 for none.
    limit_kb: Cell<i32>,
    /// `log_temp_files` in kB, -1 for off.
    log_kb: Cell<i32>,
    /// [`BufFile`]s not yet dropped.
    alive: Cell<usize>,
    /// Called with a deleted file's path and size
    /// (`ReportTemporaryFileUsage`: statistics and `log_temp_files`).
    on_close: OnClose,
    /// The cluster's [`Smgr::stop`]: after a crash the files stay (a
    /// backend killed or quickdie()d doesn't clean up), for
    /// `remove_temp_files_after_crash` to decide.
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

impl TempFiles {
    pub fn new(smgr: &Smgr, pid: i32, on_close: OnClose) -> Rc<Self> {
        Rc::new(TempFiles {
            root: smgr.root().into(),
            stopped: smgr.stopped.clone(),
            pid,
            counter: Cell::new(0),
            used: Cell::new(0),
            limit_kb: Cell::new(-1),
            log_kb: Cell::new(-1),
            alive: Cell::new(0),
            on_close,
        })
    }

    /// `temp_file_limit` for the writes to come and `log_temp_files`
    /// for the files deleted.
    pub fn set_limits(&self, limit_kb: i32, log_kb: i32) {
        self.limit_kb.set(limit_kb);
        self.log_kb.set(log_kb);
    }

    /// Bytes in this session's open temporary files.
    pub fn used(&self) -> u64 {
        self.used.get()
    }

    /// `OpenTemporaryFile` in tablespace `spc` (0: the default one).
    // matches src/backend/storage/file/fd.c OpenTemporaryFileInTablespace,
    // TempTablespacePath
    pub fn create(self: &Rc<Self>, spc: Oid) -> Result<BufFile> {
        let (path, file) = self.open_new(spc)?;
        self.alive.set(self.alive.get() + 1);
        Ok(BufFile {
            space: self.clone(),
            path,
            file: Some(file),
            size: 0,
            buf: Vec::with_capacity(crate::BLCKSZ),
            pos: 0,
            rbuf: Vec::new(),
            rstart: 0,
        })
    }

    /// A [`SharedFile`] in tablespace `spc`, named like this session's
    /// other temporary files (`BufFileCreateFileSet`).
    pub fn create_shared(&self, spc: Oid, on_close: SharedOnClose) -> Result<SharedFile> {
        let (path, _) = self.open_new(spc)?;
        Ok(SharedFile {
            root: self.root.clone(),
            path,
            st: Default::default(),
            on_close,
        })
    }

    /// A new empty temporary file's path and handle.
    fn open_new(&self, spc: Oid) -> Result<(String, File)> {
        let dir = match spc {
            0 | DEFAULT_TABLESPACE | GLOBAL_TABLESPACE => format!("base/{PG_TEMP_FILES_DIR}"),
            _ => format!("pg_tblspc/{spc}/{TABLESPACE_VERSION_DIRECTORY}/{PG_TEMP_FILES_DIR}"),
        };
        let n = self.counter.get();
        self.counter.set(n + 1);
        let path = format!("{dir}/{PG_TEMP_FILE_PREFIX}{}.{n}", self.pid);
        let open = || {
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(self.root.join(&path))
        };
        let file = open()
            .or_else(|_| {
                let _ = fs::create_dir_all(self.root.join(&dir));
                open()
            })
            .map_err(|e| {
                let (code, m) = file_error(&e);
                error!(
                    code,
                    "could not create temporary file \"%s\": %m",
                    path.as_str(),
                    m
                )
            })?;
        Ok((path, file))
    }
}

/// A temporary file (`BufFileCreateTemp`): appended to, read anywhere.
pub struct BufFile {
    space: Rc<TempFiles>,
    /// Relative to the data folder, as `log_temp_files` prints it.
    path: String,
    /// The handle; closed after each block written or read while the
    /// session has more than [`MAX_OPEN`] files, reopened for the next.
    file: Option<File>,
    /// Bytes on disk (`fileSize`).
    size: u64,
    /// Written, not yet on disk (the bytes from `size` on).
    buf: Vec<u8>,
    /// Where the next read starts (`curFile`/`curOffset`).
    pos: u64,
    /// A block read from disk, from offset `rstart`.
    rbuf: Vec<u8>,
    rstart: u64,
}

impl BufFile {
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Bytes written so far.
    pub fn len(&self) -> u64 {
        self.size + self.buf.len() as u64
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `BufFileWrite`.
    pub fn write(&mut self, data: &[u8]) -> Result<()> {
        self.append_with(|b| b.extend_from_slice(data))
    }

    /// `BufFileWrite` of what `f` appends to the buffer (a record encoded
    /// in place, no copy of its own).
    pub fn append_with(&mut self, f: impl FnOnce(&mut Vec<u8>)) -> Result<()> {
        f(&mut self.buf);
        if self.buf.len() >= self.chunk() {
            self.flush()?;
        }
        Ok(())
    }

    /// How many bytes to write or read at a time: a block as stock's
    /// buffile.c under `temp_file_limit` (checked per write), else
    /// [`BUFFERED`] shared by the session's files, at least a block each.
    fn chunk(&self) -> usize {
        if self.space.limit_kb.get() >= 0 {
            return crate::BLCKSZ;
        }
        (BUFFERED / self.space.alive.get().max(1)).clamp(crate::BLCKSZ, MAX_CHUNK)
    }

    /// `BufFileDumpBuffer` → `FileWrite`, with its `temp_file_limit` check.
    // matches src/backend/storage/file/fd.c FileWriteV
    fn flush(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let limit = self.space.limit_kb.get();
        let total = self.space.used.get() + self.buf.len() as u64;
        if limit >= 0 && total > limit as u64 * 1024 {
            return Err(error!(
                sqlstate::CONFIGURATION_LIMIT_EXCEEDED,
                "temporary file size exceeds \"temp_file_limit\" (%dkB)", limit
            ));
        }
        if self.file.is_none() {
            self.reopen()?;
        }
        (self.file.as_mut().unwrap())
            .write_all(&self.buf)
            .map_err(|e| self.io_error("could not write to file \"%s\": %m", &e))?;
        if self.space.alive.get() > MAX_OPEN {
            self.file = None;
        }
        self.size += self.buf.len() as u64;
        self.space.used.set(total);
        self.buf.clear();
        Ok(())
    }

    fn io_error(&self, msg: &'static str, e: &io::Error) -> PgError {
        let (code, m) = file_error(e);
        PgError::new(
            errors::Severity::Error,
            code,
            msg,
            errors::args![self.path.as_str(), m],
        )
    }

    fn reopen(&mut self) -> Result<()> {
        let f = fs::OpenOptions::new()
            .read(true)
            .append(true)
            .open(self.space.root.join(&self.path))
            .map_err(|e| self.io_error("could not open file \"%s\": %m", &e))?;
        self.file = Some(f);
        Ok(())
    }

    /// Done writing for now: read from the start
    /// (`BufFileSeek(file, 0, 0, SEEK_SET)`, which flushes).
    pub fn rewind(&mut self) -> Result<()> {
        self.flush()?;
        self.seek(0);
        Ok(())
    }

    /// `BufFileSeek` to byte `pos` (at most [`Self::len`]).
    pub fn seek(&mut self, pos: u64) {
        self.pos = pos;
    }

    /// `BufFileTell`.
    pub fn tell(&self) -> u64 {
        self.pos
    }

    /// `BufFileReadMaybeEOF`: fill `out` from the read position; false if
    /// the file ended before its first byte.
    pub fn read(&mut self, out: &mut [u8]) -> Result<bool> {
        let mut got = 0;
        while got < out.len() {
            let n = self.read_some(&mut out[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        if got == 0 && !out.is_empty() {
            return Ok(false);
        }
        if got < out.len() {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "could not read from temporary file: read only %zu of %zu bytes",
                got as u64,
                out.len() as u64
            ));
        }
        Ok(true)
    }

    /// Up to `out.len()` bytes from the read position (0 at the end).
    fn read_some(&mut self, out: &mut [u8]) -> Result<usize> {
        let pos = self.pos;
        let (src, at): (&[u8], u64) = if pos >= self.size {
            (&self.buf, self.size)
        } else {
            if pos < self.rstart || pos >= self.rstart + self.rbuf.len() as u64 {
                self.fill(pos)?;
            }
            (&self.rbuf, self.rstart)
        };
        let off = (pos - at) as usize;
        let n = src.len().saturating_sub(off).min(out.len());
        out[..n].copy_from_slice(&src[off..off + n]);
        self.pos += n as u64;
        Ok(n)
    }

    /// `BufFileLoadBuffer`: the chunk of the file holding byte `pos`.
    fn fill(&mut self, pos: u64) -> Result<()> {
        let bs = self.chunk() as u64;
        self.rstart = pos / bs * bs;
        let n = (self.size - self.rstart).min(bs) as usize;
        self.rbuf.resize(n, 0);
        if self.file.is_none() {
            self.reopen()?;
        }
        let f = self.file.as_ref().unwrap();
        let r = std::os::unix::fs::FileExt::read_exact_at(f, &mut self.rbuf, self.rstart);
        if let Err(e) = r {
            self.rbuf.clear();
            return Err(self.io_error("could not read file \"%s\": %m", &e));
        }
        if self.space.alive.get() > MAX_OPEN {
            self.file = None;
        }
        Ok(())
    }
}

impl Drop for BufFile {
    /// `FileClose` of a temporary file: delete it and report its size.
    fn drop(&mut self) {
        self.file = None;
        self.space.alive.set(self.space.alive.get() - 1);
        if self.space.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let _ = fs::remove_file(self.space.root.join(&self.path));
        let used = &self.space.used;
        used.set(used.get().saturating_sub(self.size));
        // (BufFileClose flushes first)
        (self.space.on_close)(&self.path, self.len(), self.space.log_kb.get());
    }
}

/// Called with a deleted [`SharedFile`]'s path and size.
pub type SharedOnClose = Arc<dyn Fn(&str, u64) + Send + Sync>;

/// A temporary file the participants of a parallel query share
/// (buffile.c's fileset files as sharedtuplestore.c uses them): records
/// appended by any participant, then read once from the start by all of
/// them together, each record by one of them (`sts_parallel_scan_next`'s
/// shared read position). Deleted when the last participant lets go of
/// it (`SharedFileSetOnDetach`).
///
/// ponytail: one file and one lock for all its writers (stock: a file per
/// participant); no `temp_file_limit` check; the OS file is opened per
/// block (a hash join has a file per batch).
pub struct SharedFile {
    root: PathBuf,
    path: String,
    st: Mutex<SharedState>,
    on_close: SharedOnClose,
}

#[derive(Default)]
struct SharedState {
    /// Bytes on disk, and those written after them.
    size: u64,
    wbuf: Vec<u8>,
    /// The shared read position, and a part of the file read from disk
    /// from offset `rstart`.
    rpos: u64,
    rbuf: Vec<u8>,
    rstart: u64,
}

impl SharedFile {
    pub fn path(&self) -> &str {
        &self.path
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SharedState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn io_error(&self, msg: &'static str, e: &io::Error) -> PgError {
        let (code, m) = file_error(e);
        PgError::new(
            errors::Severity::Error,
            code,
            msg,
            errors::args![self.path.as_str(), m],
        )
    }

    /// `sts_puttuple`: append record `rec`.
    pub fn append(&self, rec: &[u8]) -> Result<()> {
        let mut st = self.lock();
        st.wbuf.extend_from_slice(&(rec.len() as u32).to_le_bytes());
        st.wbuf.extend_from_slice(rec);
        if st.wbuf.len() < crate::BLCKSZ {
            return Ok(());
        }
        let r = fs::OpenOptions::new()
            .append(true)
            .open(self.root.join(&self.path))
            .and_then(|mut f| f.write_all(&st.wbuf));
        r.map_err(|e| self.io_error("could not write to file \"%s\": %m", &e))?;
        st.size += st.wbuf.len() as u64;
        st.wbuf.clear();
        Ok(())
    }

    /// `sts_parallel_scan_next`: the next record no participant has read.
    pub fn next_record(&self) -> Result<Option<Vec<u8>>> {
        let mut st = self.lock();
        let mut len = [0; 4];
        if self.read(&mut st, &mut len)? == 0 {
            return Ok(None);
        }
        let mut rec = vec![0; u32::from_le_bytes(len) as usize];
        let got = self.read(&mut st, &mut rec)?;
        if got < rec.len() {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "could not read from temporary file: read only %zu of %zu bytes",
                got as u64,
                rec.len() as u64
            ));
        }
        Ok(Some(rec))
    }

    /// Fill `out` from the read position: the bytes read (fewer at the
    /// end of the file).
    fn read(&self, st: &mut SharedState, out: &mut [u8]) -> Result<usize> {
        const CHUNK: u64 = 8 * crate::BLCKSZ as u64;
        let mut got = 0;
        while got < out.len() {
            let pos = st.rpos;
            let (src, at): (&[u8], u64) = if pos >= st.size {
                (&st.wbuf, st.size)
            } else {
                if pos < st.rstart || pos >= st.rstart + st.rbuf.len() as u64 {
                    st.rstart = pos;
                    let n = (st.size - pos).min(CHUNK) as usize;
                    st.rbuf.resize(n, 0);
                    let buf = &mut st.rbuf;
                    let r = File::open(self.root.join(&self.path)).and_then(|mut f| {
                        f.seek(SeekFrom::Start(pos))?;
                        f.read_exact(buf)
                    });
                    r.map_err(|e| self.io_error("could not read file \"%s\": %m", &e))?;
                }
                (&st.rbuf, st.rstart)
            };
            let off = (pos - at) as usize;
            let n = src.len().saturating_sub(off).min(out.len() - got);
            if n == 0 {
                break;
            }
            out[got..got + n].copy_from_slice(&src[off..off + n]);
            got += n;
            st.rpos += n as u64;
        }
        Ok(got)
    }
}

impl Drop for SharedFile {
    /// The last participant's `FileClose`: delete it and report its size.
    fn drop(&mut self) {
        let _ = fs::remove_file(self.root.join(&self.path));
        let st = self.lock();
        (self.on_close)(&self.path, st.size + st.wbuf.len() as u64);
    }
}

/// `RemovePgTempFiles`: at server start, delete the temporary files left
/// in `base/pgsql_tmp` and every tablespace's `pgsql_tmp`.
// matches src/backend/storage/file/fd.c RemovePgTempFiles,
// RemovePgTempFilesInDir (temporary relation files are not swept here)
pub fn remove_temp_files(root: &Path) {
    let mut dirs = vec![root.join("base").join(PG_TEMP_FILES_DIR)];
    if let Ok(spcs) = fs::read_dir(root.join("pg_tblspc")) {
        for s in spcs.flatten() {
            dirs.push(
                s.path()
                    .join(TABLESPACE_VERSION_DIRECTORY)
                    .join(PG_TEMP_FILES_DIR),
            );
        }
    }
    for d in dirs {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            if !e
                .file_name()
                .to_string_lossy()
                .starts_with(PG_TEMP_FILE_PREFIX)
            {
                continue;
            }
            let p = e.path();
            let _ = if p.is_dir() {
                fs::remove_dir_all(&p)
            } else {
                fs::remove_file(&p)
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn temp_files_round_trip_limit_and_cleanup() {
        let root = std::env::temp_dir().join(format!("buffile-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let closed = Rc::new(RefCell::new(Vec::new()));
        let c = closed.clone();
        let t = TempFiles::new(
            &Smgr::new(&root),
            42,
            Box::new(move |p, n, _| c.borrow_mut().push((p.to_string(), n))),
        );
        let mut f = t.create(0).unwrap();
        assert_eq!(f.path(), "base/pgsql_tmp/pgsql_tmp42.0");
        let data: Vec<u8> = (0..20000u32).map(|i| i as u8).collect();
        f.write(&data).unwrap();
        f.rewind().unwrap();
        let mut back = vec![0; 20000];
        assert!(f.read(&mut back).unwrap());
        assert_eq!(back, data);
        assert!(!f.read(&mut [0; 4]).unwrap());
        assert_eq!(t.used(), 20000);
        // reads anywhere, also across the unwritten tail and while growing
        f.seek(8000);
        let mut mid = vec![0; 500];
        assert!(f.read(&mut mid).unwrap());
        assert_eq!(mid, data[8000..8500]);
        f.seek(16000);
        f.write(&data[..100]).unwrap();
        let mut tail = vec![0; 4100];
        assert!(f.read(&mut tail).unwrap());
        assert_eq!(&tail[..4000], &data[16000..]);
        assert_eq!(&tail[4000..], &data[..100]);
        assert_eq!(f.tell(), 20100);
        f.write(&data[..20000]).unwrap();
        f.seek(20100);
        let mut more = vec![0; 20000];
        assert!(f.read(&mut more).unwrap());
        assert_eq!(more, data);
        drop(f);
        let mut f = t.create(0).unwrap();
        f.write(&data).unwrap();
        drop(f);
        assert_eq!(t.used(), 0);
        assert_eq!(
            *closed.borrow(),
            [
                ("base/pgsql_tmp/pgsql_tmp42.0".into(), 40100),
                ("base/pgsql_tmp/pgsql_tmp42.1".into(), 20000)
            ]
        );
        assert!(!root.join("base/pgsql_tmp/pgsql_tmp42.0").exists());

        // temp_file_limit: checked when a block goes to disk
        t.set_limits(16, -1);
        let mut f = t.create(0).unwrap();
        f.write(&data[..8192]).unwrap();
        f.write(&data[..8192]).unwrap();
        let e = f.write(&data[..8192]).unwrap_err();
        assert_eq!(
            e.to_string(),
            "ERROR:  temporary file size exceeds \"temp_file_limit\" (16kB)"
        );
        drop(f);

        // past MAX_OPEN files, handles are reopened per block
        t.set_limits(-1, -1);
        let mut many: Vec<BufFile> = (0..100).map(|_| t.create(0).unwrap()).collect();
        for (i, f) in many.iter_mut().enumerate() {
            f.write(&data[..9000 + i]).unwrap();
            f.write(&data[..9000]).unwrap();
            assert!(f.file.is_none());
        }
        for (i, f) in many.iter_mut().enumerate() {
            f.rewind().unwrap();
            let mut back = vec![0; 18000 + i];
            assert!(f.read(&mut back).unwrap());
            assert_eq!(&back[9000 + i..], &data[..9000]);
        }
        drop(many);
        assert_eq!(t.used(), 0);

        // leftovers go at startup
        fs::write(root.join("base/pgsql_tmp/pgsql_tmp9.3"), b"x").unwrap();
        remove_temp_files(&root);
        assert_eq!(
            fs::read_dir(root.join("base/pgsql_tmp")).unwrap().count(),
            0
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shared_file_records_from_threads() {
        let root = std::env::temp_dir().join(format!("buffile-shared-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let t = TempFiles::new(&Smgr::new(&root), 7, Box::new(|_, _, _| {}));
        let closed = Arc::new(Mutex::new(0u64));
        let c = closed.clone();
        let f = Arc::new(
            t.create_shared(0, Arc::new(move |_, n| *c.lock().unwrap() = n))
                .unwrap(),
        );
        let path = root.join(f.path());
        // four writers, records of all sizes (some over a block)
        std::thread::scope(|s| {
            for w in 0..4u32 {
                let f = &f;
                s.spawn(move || {
                    for i in 0..500u32 {
                        let n = (i * 37 % 9000) as usize;
                        let mut rec = vec![w as u8; n];
                        rec.push(w as u8);
                        rec.extend_from_slice(&i.to_le_bytes());
                        f.append(&rec).unwrap();
                    }
                });
            }
        });
        // two readers share the read position: each record read once
        let seen = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..2 {
                let (f, seen) = (&f, &seen);
                s.spawn(move || {
                    while let Some(r) = f.next_record().unwrap() {
                        let i = u32::from_le_bytes(r[r.len() - 4..].try_into().unwrap());
                        assert_eq!(r.len() - 5, (i * 37 % 9000) as usize);
                        seen.lock().unwrap().push((r[r.len() - 5], i));
                    }
                });
            }
        });
        let mut seen = seen.into_inner().unwrap();
        seen.sort();
        assert_eq!(seen.len(), 2000);
        seen.dedup();
        assert_eq!(seen.len(), 2000);
        assert!(path.exists());
        drop(f);
        assert!(!path.exists());
        assert!(*closed.lock().unwrap() > 4 * 500 * 4000);
        let _ = fs::remove_dir_all(&root);
    }
}
