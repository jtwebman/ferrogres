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
    /// `pgBufferUsage.temp_blks_read` / `_written`: BLCKSZ blocks this
    /// session's [`BufFile`]s read from and wrote to disk.
    temp_blks: Cell<(u64, u64)>,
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
            temp_blks: Cell::new((0, 0)),
            on_close,
        })
    }

    /// Temp blocks (read, written) so far.
    pub fn temp_blocks(&self) -> (u64, u64) {
        self.temp_blks.get()
    }

    /// Add temp blocks that stock's logical tapes would have read and
    /// written (the [`BufFile`]s under them are [`Self::create_untracked`]).
    pub fn add_temp_blocks(&self, read: u64, written: u64) {
        let (r, w) = self.temp_blks.get();
        self.temp_blks.set((r + read, w + written));
    }

    fn count_temp(&self, bytes: usize, write: bool) {
        let (r, w) = self.temp_blks.get();
        let n = bytes.div_ceil(crate::BLCKSZ) as u64;
        self.temp_blks
            .set(if write { (r, w + n) } else { (r + n, w) });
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
        let mut f = self.create_untracked(spc)?;
        f.counted = true;
        Ok(f)
    }

    /// [`Self::create`] without counting temp blocks (the caller counts).
    pub fn create_untracked(self: &Rc<Self>, spc: Oid) -> Result<BufFile> {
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
            kept: false,
            counted: false,
        })
    }

    /// A [`SharedStore`] whose files go to this session's temporary file
    /// folders (`sts_initialize`).
    pub fn create_store(&self, on_close: SharedOnClose) -> SharedStore {
        SharedStore {
            root: self.root.clone(),
            st: Default::default(),
            on_close,
        }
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
    /// Handed to a [`SharedStore`]: not deleted when dropped.
    kept: bool,
    /// Counts temp blocks read and written ([`TempFiles::temp_blocks`]).
    counted: bool,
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
        // matches src/backend/storage/file/buffile.c BufFileDumpBuffer
        if self.counted {
            self.space.count_temp(self.buf.len(), true);
        }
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
        // matches src/backend/storage/file/buffile.c BufFileLoadBuffer
        if self.counted {
            self.space.count_temp(n, false);
        }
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
        let used = &self.space.used;
        used.set(used.get().saturating_sub(self.size));
        if self.kept {
            return;
        }
        let _ = fs::remove_file(self.space.root.join(&self.path));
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
/// ponytail: one file and one lock for all its writers (a [`SharedStore`]
/// has a file per writer); no `temp_file_limit` check; the OS file is
/// opened per block.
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

/// How much of a [`SharedStore`] file a reader takes at a time
/// (`STS_CHUNK_PAGES` blocks; a chunk ends at the first record end past it).
const STS_CHUNK: u64 = 4 * crate::BLCKSZ as u64;

/// A shared tuplestore (sharedtuplestore.c): records the participants of a
/// parallel query write, each to its own file ([`StoreWriter`], no
/// locking), then read back by all of them together, each record by one
/// of them, a chunk of a file at a time ([`StoreReader`],
/// `sts_parallel_scan_next`). Its files are deleted when the last
/// participant lets go of it (`SharedFileSetOnDetach`).
pub struct SharedStore {
    root: PathBuf,
    st: Mutex<StoreState>,
    on_close: SharedOnClose,
}

#[derive(Default)]
struct StoreState {
    /// The writers' files, as they finished: path, and where each chunk ends.
    files: Vec<(String, Vec<u64>)>,
    /// The next chunk to hand out: file, chunk.
    next: (usize, usize),
}

impl SharedStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, StoreState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The next chunk no reader has taken: file, its path, the byte range.
    fn take_chunk(&self) -> Option<(usize, PathBuf, u64, u64)> {
        let mut st = self.lock();
        loop {
            let (f, c) = st.next;
            let (path, ends) = st.files.get(f)?;
            if c < ends.len() {
                let start = if c == 0 { 0 } else { ends[c - 1] };
                let r = (f, self.root.join(path), start, ends[c]);
                st.next.1 += 1;
                return Some(r);
            }
            st.next = (f + 1, 0);
        }
    }
}

impl Drop for SharedStore {
    /// The last participant's `FileClose`s: delete the files and report
    /// their sizes.
    fn drop(&mut self) {
        let st = self.st.get_mut().unwrap_or_else(|e| e.into_inner());
        for (path, ends) in &st.files {
            let _ = fs::remove_file(self.root.join(path));
            (self.on_close)(path, ends.last().copied().unwrap_or(0));
        }
    }
}

/// One participant's file of a [`SharedStore`] (`sts_puttuple`); its
/// records are visible to readers once it's [`finish`](Self::finish)ed
/// (`sts_end_write`). Dropped unfinished, its file is deleted.
pub struct StoreWriter {
    store: Arc<SharedStore>,
    file: BufFile,
    /// Where each full chunk ends, and where the current one starts.
    ends: Vec<u64>,
    start: u64,
}

impl StoreWriter {
    /// A writer for `store` writing to `file`, a new temporary file.
    pub fn new(store: Arc<SharedStore>, file: BufFile) -> StoreWriter {
        StoreWriter {
            store,
            file,
            ends: Vec::new(),
            start: 0,
        }
    }

    /// Append the record `f` appends to the buffer: a little-endian `u32`
    /// length, then that many bytes.
    // matches src/backend/utils/sort/sharedtuplestore.c sts_puttuple
    pub fn append_with(&mut self, f: impl FnOnce(&mut Vec<u8>)) -> Result<()> {
        self.file.append_with(f)?;
        let len = self.file.len();
        if len - self.start >= STS_CHUNK {
            self.ends.push(len);
            self.start = len;
        }
        Ok(())
    }

    /// `sts_end_write`: flush, and hand the file to the store.
    pub fn finish(mut self) -> Result<()> {
        self.file.flush()?;
        let len = self.file.len();
        if len > self.start {
            self.ends.push(len);
        }
        self.file.kept = true;
        let path = self.file.path.clone();
        self.store
            .lock()
            .files
            .push((path, std::mem::take(&mut self.ends)));
        Ok(())
    }
}

/// One participant's read side of a [`SharedStore`]
/// (`sts_begin_parallel_scan`): the records of the chunks it takes.
pub struct StoreReader {
    store: Arc<SharedStore>,
    /// Handles of the store's files, opened as their chunks come up.
    files: Vec<Option<File>>,
    buf: Vec<u8>,
    pos: usize,
}

impl StoreReader {
    pub fn new(store: Arc<SharedStore>) -> StoreReader {
        StoreReader {
            store,
            files: Vec::new(),
            buf: Vec::new(),
            pos: 0,
        }
    }

    /// `sts_parallel_scan_next`: the next record (without its length) no
    /// participant has read; `None` when all are taken.
    // matches src/backend/utils/sort/sharedtuplestore.c sts_parallel_scan_next
    pub fn next_record(&mut self) -> Result<Option<&[u8]>> {
        if self.pos >= self.buf.len() {
            let Some((f, path, start, end)) = self.store.take_chunk() else {
                return Ok(None);
            };
            let io = |e: &io::Error, msg| {
                let (code, m) = file_error(e);
                let p = path.strip_prefix(&self.store.root).unwrap_or(&path);
                PgError::new(
                    errors::Severity::Error,
                    code,
                    msg,
                    errors::args![p.to_string_lossy().as_ref(), m],
                )
            };
            if self.files.len() <= f {
                self.files.resize_with(f + 1, || None);
            }
            if self.files[f].is_none() {
                let h = File::open(&path).map_err(|e| io(&e, "could not open file \"%s\": %m"))?;
                self.files[f] = Some(h);
            }
            self.buf.resize((end - start) as usize, 0);
            let h = self.files[f].as_ref().unwrap();
            std::os::unix::fs::FileExt::read_exact_at(h, &mut self.buf, start)
                .map_err(|e| io(&e, "could not read file \"%s\": %m"))?;
            self.pos = 0;
        }
        let at = self.pos;
        let len = u32::from_le_bytes(self.buf[at..at + 4].try_into().unwrap()) as usize;
        self.pos = at + 4 + len;
        Ok(Some(&self.buf[at + 4..at + 4 + len]))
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

    #[test]
    fn shared_store_writers_and_readers() {
        let root = std::env::temp_dir().join(format!("buffile-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let smgr = Smgr::new(&root);
        let closed = Arc::new(Mutex::new(Vec::new()));
        let c = closed.clone();
        let t = TempFiles::new(&smgr, 7, Box::new(|_, _, _| {}));
        let store = Arc::new(t.create_store(Arc::new(move |p, n| {
            c.lock().unwrap().push((p.to_string(), n))
        })));
        // four participants, each its own file; records of all sizes
        // (some over a chunk); one writer gives up (its file goes)
        std::thread::scope(|s| {
            for w in 0..5u32 {
                let (store, smgr) = (&store, &smgr);
                s.spawn(move || {
                    let t = TempFiles::new(smgr, 100 + w as i32, Box::new(|_, _, _| {}));
                    let mut wr = StoreWriter::new(store.clone(), t.create(0).unwrap());
                    for i in 0..500u32 {
                        let n = (i * 37 % 40000) as usize;
                        wr.append_with(|b| {
                            b.extend_from_slice(&(n as u32 + 5).to_le_bytes());
                            b.resize(b.len() + n, w as u8);
                            b.push(w as u8);
                            b.extend_from_slice(&i.to_le_bytes());
                        })
                        .unwrap();
                    }
                    match w {
                        4 => drop(wr),
                        _ => wr.finish().unwrap(),
                    }
                    assert_eq!(t.used(), 0);
                });
            }
        });
        // three readers: each record read once
        let seen = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..3 {
                let (store, seen) = (&store, &seen);
                s.spawn(move || {
                    let mut r = StoreReader::new(store.clone());
                    while let Some(r) = r.next_record().unwrap() {
                        let i = u32::from_le_bytes(r[r.len() - 4..].try_into().unwrap());
                        assert_eq!(r.len() - 5, (i * 37 % 40000) as usize);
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
        assert_eq!(
            fs::read_dir(root.join("base/pgsql_tmp")).unwrap().count(),
            4
        );
        drop(store);
        assert_eq!(
            fs::read_dir(root.join("base/pgsql_tmp")).unwrap().count(),
            0
        );
        let closed = closed.lock().unwrap();
        assert_eq!(closed.len(), 4);
        assert!(closed.iter().all(|(_, n)| *n > 500 * 9000));
        let _ = fs::remove_dir_all(&root);
    }
}
