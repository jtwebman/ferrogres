//! Storage manager: the only code that touches files under the data folder
//! (relation forks and segments, plus small control files like `pg_control`,
//! `pg_filenode.map` and `pg_xact` segments). WASM will swap this module.
//!
//! Paths match src/common/relpath.c `GetRelationPath`; segments match
//! src/backend/storage/smgr/md.c (`<path>.<segno>`, `RELSEG_SIZE` blocks each).

use crate::{BLCKSZ, Oid, RELSEG_SIZE};
use errors::{PgError, Result, error, report, sqlstate};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// `GLOBALTABLESPACE_OID` (pg_global) and `DEFAULTTABLESPACE_OID` (pg_default).
pub const GLOBAL_TABLESPACE: Oid = 1664;
pub const DEFAULT_TABLESPACE: Oid = 1663;

/// Major version and catalog version, for `TABLESPACE_VERSION_DIRECTORY`
/// (src/include/common/relpath.h, catversion.h).
pub(crate) const TABLESPACE_VERSION_DIRECTORY: &str = "PG_19_202610061";

/// Relation forks (src/include/common/relpath.h `ForkNumber`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fork {
    Main,
    Fsm,
    Vm,
    Init,
}

impl Fork {
    /// Upstream `forkNames[]`.
    pub fn name(self) -> &'static str {
        match self {
            Fork::Main => "main",
            Fork::Fsm => "fsm",
            Fork::Vm => "vm",
            Fork::Init => "init",
        }
    }
}

/// Where a relation's files live (upstream `RelFileLocator`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RelFileLocator {
    /// Tablespace OID: `GLOBAL_TABLESPACE`, `DEFAULT_TABLESPACE`, or another.
    pub spc: Oid,
    /// Database OID; 0 for shared relations.
    pub db: Oid,
    /// `relfilenode` (upstream `RelFileNumber`).
    pub rel: Oid,
    /// The owning session's proc number for a temporary relation
    /// (`RelFileLocatorBackend.backend`), `None` otherwise.
    pub backend: Option<u32>,
}

impl RelFileLocator {
    /// Relative path of the fork's first segment (`GetRelationPath`;
    /// temporary relations are `t<proc>_<relfilenode>`).
    pub fn path(&self, fork: Fork) -> String {
        let base = match self.backend {
            Some(b) => format!("{}/t{b}_{}", db_path(self.spc, self.db), self.rel),
            None => format!("{}/{}", db_path(self.spc, self.db), self.rel),
        };
        match fork {
            Fork::Main => base,
            f => format!("{base}_{}", f.name()),
        }
    }
}

/// A database's directory (`GetDatabasePath`).
pub fn db_path(spc: Oid, db: Oid) -> String {
    match spc {
        GLOBAL_TABLESPACE => "global".into(),
        DEFAULT_TABLESPACE => format!("base/{db}"),
        _ => format!("pg_tblspc/{spc}/{TABLESPACE_VERSION_DIRECTORY}/{db}"),
    }
}

/// A tablespace's version directory (`calculate_tablespace_size`'s path).
pub fn tablespace_path(spc: Oid) -> String {
    match spc {
        GLOBAL_TABLESPACE => "global".into(),
        DEFAULT_TABLESPACE => "base".into(),
        _ => format!("pg_tblspc/{spc}/{TABLESPACE_VERSION_DIRECTORY}"),
    }
}

/// Up to `buf.len()` bytes of `f` at `offset` (short at end of file).
fn read_full(f: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read_at(&mut buf[n..], offset + n as u64) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Upstream `errcode_for_file_access()` plus the `%m` text.
pub fn file_error(e: &io::Error) -> (errors::SqlState, String) {
    let code = match e.kind() {
        io::ErrorKind::NotFound => sqlstate::UNDEFINED_FILE,
        io::ErrorKind::StorageFull => sqlstate::DISK_FULL,
        io::ErrorKind::PermissionDenied => sqlstate::INSUFFICIENT_PRIVILEGE,
        _ => sqlstate::IO_ERROR,
    };
    // Rust appends " (os error N)" to strerror(); %m is strerror() alone.
    let text = e.to_string();
    let text = match text.find(" (os error ") {
        Some(i) => text[..i].to_string(),
        None => text,
    };
    (code, text)
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn open_error(path: &str, e: &io::Error) -> PgError {
    let (code, m) = file_error(e);
    error!(code, "could not open file \"%s\": %m", path, m)
}

/// md.c `mdextend`/`mdzeroextend`'s failure.
fn extend_error(path: &str, e: &io::Error) -> PgError {
    let (code, m) = file_error(e);
    error!(code, "could not extend file \"%s\": %m", path, m).hint("Check free disk space.", vec![])
}

fn write_error(path: &str, e: &io::Error) -> PgError {
    let (code, m) = file_error(e);
    error!(code, "could not write to file \"%s\": %m", path, m)
}

/// A failed fsync is a PANIC, as stock's `data_sync_elevel` with
/// `data_sync_retry` off: the kernel may have dropped the dirty data, so
/// a later fsync that succeeds proves nothing (src/backend/storage/file/fd.c).
fn fsync_error(path: &str, e: &io::Error) -> PgError {
    let (code, m) = file_error(e);
    report!(Panic, code, "could not fsync file \"%s\": %m", path, m)
}

/// `max_files_per_process`'s default: how many files [`Smgr`] keeps
/// open ([`Smgr::set_max_files`]).
const MAX_FILES: usize = 1000;

/// Files kept open for reuse, by path (fd.c's VFD cache, which md.c's
/// `MdfdVec` segments sit on): `(file, last use, open flags)`, the flags
/// [`Smgr::sync_bit`]'s (WAL written `O_DSYNC`) or 0. Everything that
/// removes or replaces a file drops its entry under the same lock that
/// opens and inserts, so no entry outlives its file.
#[derive(Debug, Default)]
struct Fds {
    /// File, last use (by `clock`), open flags.
    files: crate::FastMap<String, (Arc<File>, AtomicU64, i32)>,
    /// The paths of relation segments blocks were read from
    /// ([`Smgr::block_file`]): formatted once per segment, not per block
    /// read, and looked up with the file under one lock. A path never goes
    /// stale, so nothing here is forgotten with its file.
    paths: crate::FastMap<(RelFileLocator, Fork, u32), String>,
    clock: AtomicU64,
    /// At most this many kept open.
    max: usize,
}

impl Fds {
    fn forget(&mut self, path: &str) {
        self.files.remove(path);
    }

    /// Entries for every file under directory `dir`.
    fn forget_dir(&mut self, dir: &str) {
        let pre = format!("{}/", dir.trim_end_matches('/'));
        self.files.retain(|p, _| !p.starts_with(&pre));
    }

    /// `ReleaseLruFile`: close the least recently used file.
    fn release_lru(&mut self) -> bool {
        let Some(k) = (self.files.iter())
            .min_by_key(|(_, (_, used, _))| used.load(Relaxed))
            .map(|(k, _)| k.clone())
        else {
            return false;
        };
        self.files.remove(&k);
        true
    }
}

/// A shared table's generation, on a cache line of its own: bumped (under
/// the table's write lock) whenever an entry may go, so a [`LocalCache`]
/// of the table's entries is good while it holds still.
#[repr(align(128))]
#[derive(Debug, Default)]
pub(crate) struct Gen(AtomicU64);

impl Gen {
    pub(crate) fn bump(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

/// A session's copy of the few entries of a shared table it uses (each
/// backend's own VFD cache and relation sizes in stock): found without the
/// table's lock or bumping any count other sessions share, so hot entries
/// don't bounce between CPUs. Emptied when the table's [`Gen`] has moved;
/// holds `N` entries at most. A cache in use by another thread of the
/// session (a parallel scan's) is skipped, not waited for.
#[derive(Debug)]
pub(crate) struct LocalCache<K, V, const N: usize>(Mutex<Option<Local<K, V>>>);

impl<K, V, const N: usize> Default for LocalCache<K, V, N> {
    fn default() -> Self {
        LocalCache(Mutex::new(None))
    }
}

#[derive(Debug)]
struct Local<K, V> {
    /// The table's generation the entries are good for, and its value then.
    table: Arc<Gen>,
    epoch: u64,
    entries: Vec<(K, Arc<V>)>,
}

impl<K: PartialEq, V, const N: usize> LocalCache<K, V, N> {
    /// `f` on `key`'s value: the cached one while `table` holds, else
    /// `load`'s (from the shared table, kept if `table` didn't move
    /// meanwhile). `None`: the cache is busy, use the table.
    pub(crate) fn with<R, E>(
        &self,
        table: &Arc<Gen>,
        key: K,
        load: impl FnOnce() -> std::result::Result<Arc<V>, E>,
        f: impl FnOnce(&V) -> R,
    ) -> Option<std::result::Result<R, E>> {
        let mut c = self.0.try_lock().ok()?;
        let epoch = table.0.load(Ordering::SeqCst);
        // (the Arc held, not an address: a dropped table's can't come back)
        let c = match &mut *c {
            Some(l) if Arc::ptr_eq(&l.table, table) && l.epoch == epoch => l,
            c => c.insert(Local {
                table: table.clone(),
                epoch,
                entries: Vec::new(),
            }),
        };
        if let Some((_, v)) = c.entries.iter().find(|(k, _)| *k == key) {
            return Some(Ok(f(v)));
        }
        let v = match load() {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if table.0.load(Ordering::SeqCst) == epoch {
            if c.entries.len() >= N {
                c.entries.remove(0);
            }
            c.entries.push((key, v.clone()));
        }
        Some(Ok(f(&v)))
    }
}

/// A session's segment files ([`Smgr::read_block_in`]): (relation, fork,
/// segment number) -> file.
pub(crate) type FileCache = LocalCache<(RelFileLocator, Fork, u32), File, 8>;

/// File access rooted at a data folder. Clones share the open files.
#[derive(Clone, Debug)]
pub struct Smgr {
    root: PathBuf,
    /// Read-locked for a hit (most reads), write-locked to change.
    fds: Arc<std::sync::RwLock<Fds>>,
    /// `fds`' generation ([`FileCache`]).
    fds_gen: Arc<Gen>,
    /// Tests' fault injection ([`Smgr::fail_once`]).
    fault: Arc<Mutex<Option<(String, bool)>>>,
    /// Tests' disk full ([`Smgr::disk_full_while`]).
    full_switch: Arc<std::sync::OnceLock<PathBuf>>,
    /// [`Smgr::stop`] was called.
    pub(crate) stopped: Arc<std::sync::atomic::AtomicBool>,
    /// Parsed `pg_filenode.map` files by directory ([`crate::relmap`]);
    /// cleared whenever one is replaced or a directory is copied/removed.
    pub(crate) relmaps:
        Arc<std::sync::RwLock<std::collections::HashMap<String, Arc<crate::relmap::RelMap>>>>,
    /// Dropped relations' main forks kept empty until after the next
    /// checkpoint ([`Smgr::unlink_later`]).
    tombstones: Arc<Mutex<Tombstones>>,
}

/// The checkpointer's `pendingUnlinks` (sync.c): tombstone files by
/// `(db, relfilenode)` (one per pair: [`Smgr::file_number_taken`] keeps a
/// pending one from being reused in any tablespace), with their tablespace
/// and the checkpoint cycle they were registered in.
#[derive(Debug, Default)]
struct Tombstones {
    /// `checkpoint_cycle_ctr`.
    cycle: u64,
    files: HashMap<(Oid, Oid), (Oid, u64)>,
}

impl Smgr {
    pub fn new(root: impl Into<PathBuf>) -> Smgr {
        Smgr {
            root: root.into(),
            fds: Arc::new(std::sync::RwLock::new(Fds {
                max: MAX_FILES,
                ..Default::default()
            })),
            fds_gen: Arc::default(),
            fault: Arc::default(),
            full_switch: Arc::default(),
            stopped: Arc::default(),
            relmaps: Arc::default(),
            tombstones: Arc::default(),
        }
    }

    /// `max_files_per_process`: keep at most `n` files open.
    pub fn set_max_files(&self, n: usize) {
        let mut fds = self.fds();
        fds.max = n.max(1);
        while fds.files.len() > fds.max && fds.release_lru() {}
    }

    /// Tests: while file `switch` exists, writes that need new disk space
    /// (growing a file, a new file) fail with ENOSPC, as on a full disk;
    /// overwriting allocated bytes still works.
    pub fn disk_full_while(&self, switch: PathBuf) {
        let _ = self.full_switch.set(switch);
    }

    /// ENOSPC if the disk-full switch is on and writing up to `end` would
    /// grow `f` (no file: a new one).
    fn space_for(&self, f: Option<&File>, end: u64) -> io::Result<()> {
        if !self.full_switch.get().is_some_and(|p| p.exists()) {
            return Ok(());
        }
        if f.is_none_or(|f| f.metadata().is_ok_and(|m| m.len() < end)) {
            return Err(io::Error::from_raw_os_error(28)); // ENOSPC
        }
        Ok(())
    }

    /// No more writes, fsyncs or new files through this `Smgr` or its
    /// clones (they fail with EIO): a crashed cluster's, while a new one
    /// recovers the folder, so a straggling thread can't write an old page
    /// over a replayed one.
    pub fn stop(&self) {
        (self.stopped).store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Tests: the next write (`sync` false) or fsync (`sync` true) of
    /// `path` fails with EIO, once.
    pub fn fail_once(&self, path: &str, sync: bool) {
        *self.fault.lock().unwrap_or_else(|e| e.into_inner()) = Some((path.to_string(), sync));
    }

    /// The error [`Smgr::fail_once`] set up for this write or fsync.
    fn injected(&self, path: &str, sync: bool) -> io::Result<()> {
        if self.stopped.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(io::Error::from_raw_os_error(5)); // EIO
        }
        let mut f = self.fault.lock().unwrap_or_else(|e| e.into_inner());
        if f.as_ref().is_some_and(|(p, s)| p == path && *s == sync) {
            *f = None;
            return Err(io::Error::from_raw_os_error(5)); // EIO
        }
        Ok(())
    }

    fn fds(&self) -> std::sync::RwLockWriteGuard<'_, Fds> {
        let g = self.fds.write().unwrap_or_else(|e| e.into_inner());
        // (under the lock, before any entry goes: a session that still
        // sees the old value may use a file as it is let go, as one that
        // took its `Arc` just before could)
        self.fds_gen.bump();
        g
    }

    /// `path` opened read-write (created if `create`), from the cache if
    /// it's there (`FileAccess`/`LruInsert`); on EMFILE/ENFILE close
    /// cached files and retry, as fd.c `BasicOpenFilePerm` does.
    fn file(&self, path: &str, create: bool) -> io::Result<Arc<File>> {
        self.file_with(path, create, 0)
    }

    /// [`Smgr::file`] opened with `flags` too ([`Smgr::sync_bit`]); 0 takes
    /// whatever is cached. A cached file opened with other flags is
    /// reopened (xlog.c `assign_wal_sync_method` closes `openLogFile`).
    fn file_with(&self, path: &str, create: bool, flags: i32) -> io::Result<Arc<File>> {
        use std::os::unix::fs::OpenOptionsExt;
        let hit = |fds: &Fds| {
            let now = fds.clock.fetch_add(1, Relaxed) + 1;
            let (f, used, fl) = fds.files.get(path)?;
            (flags == 0 || *fl == flags).then(|| {
                used.store(now, Relaxed);
                f.clone()
            })
        };
        if let Some(f) = hit(&self.fds.read().unwrap_or_else(|e| e.into_inner())) {
            return Ok(f);
        }
        let mut fds = self.fds();
        if let Some(f) = hit(&fds) {
            return Ok(f);
        }
        let now = fds.clock.load(Relaxed);
        let full = self.root.join(path);
        let open = || {
            OpenOptions::new()
                .read(true)
                .write(true)
                .create(create)
                .truncate(false)
                .custom_flags(flags)
                .open(&full)
        };
        let f = loop {
            match open() {
                // ENFILE, EMFILE
                Err(e) if matches!(e.raw_os_error(), Some(23 | 24)) && fds.release_lru() => {}
                // A read-only file is still readable.
                Err(e) if !create && e.kind() == io::ErrorKind::PermissionDenied => {
                    return File::open(&full).map(Arc::new);
                }
                r => break Arc::new(r?),
            }
        };
        while fds.files.len() >= fds.max && fds.release_lru() {}
        (fds.files).insert(path.to_string(), (f.clone(), AtomicU64::new(now), flags));
        Ok(f)
    }

    /// [`Smgr::file`] of the segment holding block `blkno`, for reading.
    fn block_file(&self, rel: &RelFileLocator, fork: Fork, blkno: u32) -> io::Result<Arc<File>> {
        let key = (*rel, fork, blkno / RELSEG_SIZE);
        {
            let fds = self.fds.read().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = fds.paths.get(&key)
                && let Some((f, used, _)) = fds.files.get(p)
            {
                used.store(fds.clock.fetch_add(1, Relaxed) + 1, Relaxed);
                return Ok(f.clone());
            }
        }
        let path = Self::seg_path(rel, fork, key.2);
        let f = self.file(&path, false)?;
        let mut fds = self.fds();
        // ponytail: dropped relations' paths pile up until this size
        if fds.paths.len() >= 4096 {
            fds.paths.clear();
        }
        fds.paths.insert(key, path);
        Ok(f)
    }

    /// `f` on the segment file holding block `blkno`, through the session's
    /// `cache` if given ([`FileCache`]) else from [`Self::block_file`].
    fn with_block_file<R>(
        &self,
        cache: Option<&FileCache>,
        rel: &RelFileLocator,
        fork: Fork,
        blkno: u32,
        f: impl FnOnce(&File) -> io::Result<R>,
    ) -> io::Result<R> {
        let key = (*rel, fork, blkno / RELSEG_SIZE);
        let load = || self.block_file(rel, fork, blkno);
        let mut f = Some(f);
        let mut call = |file: &File| f.take().expect("called once")(file);
        match cache.and_then(|c| c.with(&self.fds_gen, key, load, &mut call)) {
            Some(r) => r?,
            None => call(&*self.block_file(rel, fork, blkno)?),
        }
    }

    /// The data folder.
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// Up to `buf.len()` bytes of `path` (relative to the data folder) at
    /// `offset`; returns how many were read (short at end of file). Errors
    /// keep the OS error so callers can word their own message.
    pub fn read_at(&self, path: &str, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        read_full(&*self.file(path, false)?, offset, buf)
    }

    /// The whole of a small file.
    pub fn read_file_all(&self, path: &str) -> io::Result<Vec<u8>> {
        std::fs::read(self.root.join(path))
    }

    /// Exactly `len` bytes from the start of a small file (pg_control,
    /// pg_filenode.map), with upstream's `read_relmap_file`/`ReadControlFile`
    /// messages.
    pub fn read_file(&self, path: &str, len: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0; len];
        let n = self
            .read_at(path, 0, &mut buf)
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => open_error(path, &e),
                _ => {
                    let (code, m) = file_error(&e);
                    error!(code, "could not read file \"%s\": %m", path, m)
                }
            })?;
        if n != len {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "could not read file \"%s\": read %d of %zu", path, n, len
            ));
        }
        Ok(buf)
    }

    /// Write `buf` to `path` at `offset`, creating the file (not its
    /// directory) if missing. Not synced; see [`Smgr::sync`].
    pub fn write_at(&self, path: &str, offset: u64, buf: &[u8]) -> Result<()> {
        self.file(path, true).map_err(|e| open_error(path, &e))?;
        (self.try_write_at(path, offset, buf)).map_err(|e| write_error(path, &e))
    }

    /// [`Smgr::write_at`] leaving the wording of an error to the caller.
    pub fn try_write_at(&self, path: &str, offset: u64, buf: &[u8]) -> io::Result<()> {
        self.try_write_at_with(path, offset, buf, 0)
    }

    /// [`Smgr::try_write_at`] through the file opened with `flags`
    /// ([`Smgr::sync_bit`]: with `O_DSYNC` the write is durable on return).
    pub fn try_write_at_with(
        &self,
        path: &str,
        offset: u64,
        buf: &[u8],
        flags: i32,
    ) -> io::Result<()> {
        let f = self.file_with(path, true, flags)?;
        self.injected(path, false)?;
        self.space_for(Some(&f), offset + buf.len() as u64)?;
        f.write_all_at(buf, offset)
    }

    /// Make the file at `path` at least `len` bytes by writing zeros, so
    /// the space is really allocated (xlog.c `XLogFileInitInternal` with
    /// `wal_init_zero`): a full disk fails here, not in a later write. On
    /// failure a file this call created is removed, to give the space back.
    // ponytail: always zero-filled; wal_init_zero = off isn't honoured.
    pub fn extend_file(&self, path: &str, len: u64) -> Result<()> {
        self.injected("", false)
            .map_err(|e| write_error(path, &e))?;
        let f = self.file(path, true).map_err(|e| open_error(path, &e))?;
        let cur = f.metadata().map_err(|e| open_error(path, &e))?.len();
        let zeros = vec![0u8; 64 * 1024];
        let mut at = cur;
        let r = (|| {
            while at < len {
                let n = (len - at).min(zeros.len() as u64);
                self.space_for(Some(&f), at + n)?;
                f.write_all_at(&zeros[..n as usize], at)?;
                at += n;
            }
            Ok(())
        })();
        r.map_err(|e: io::Error| {
            if cur == 0 {
                self.fds().forget(path);
                let _ = std::fs::remove_file(self.root.join(path));
            }
            write_error(path, &e)
        })
    }

    /// Replace the small file `path` by `buf`, crash-safely: write and
    /// fsync `tmp`, then `durable_rename` it over `path` (fd.c).
    pub fn replace_file(&self, tmp: &str, path: &str, buf: &[u8]) -> Result<()> {
        let r = self.replace_file_inner(tmp, path, buf);
        if path.ends_with("pg_filenode.map") {
            self.relmaps
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        r
    }

    fn replace_file_inner(&self, tmp: &str, path: &str, buf: &[u8]) -> Result<()> {
        self.injected("", false).map_err(|e| write_error(tmp, &e))?;
        let f = File::create(self.root.join(tmp)).map_err(|e| open_error(tmp, &e))?;
        (self.space_for(None, 0))
            .and_then(|()| (&f).write_all(buf))
            .map_err(|e| write_error(tmp, &e))?;
        crate::fsync::fsync_file(&f).map_err(|e| fsync_error(tmp, &e))?;
        let mut fds = self.fds();
        fds.forget(tmp);
        fds.forget(path);
        let renamed = std::fs::rename(self.root.join(tmp), self.root.join(path));
        drop(fds);
        renamed.map_err(|e| {
            let (code, m) = file_error(&e);
            error!(
                code,
                "could not rename file \"%s\" to \"%s\": %m", tmp, path, m
            )
        })?;
        let dir = std::path::Path::new(path)
            .parent()
            .map_or("", |d| d.to_str().unwrap_or(""));
        self.sync(dir)
    }

    /// The names in directory `dir`, each with whether it is a regular
    /// file (not a link or directory).
    pub fn list_dir(&self, dir: &str) -> io::Result<Vec<(String, bool)>> {
        let mut out = Vec::new();
        for ent in std::fs::read_dir(self.root.join(dir))? {
            let ent = ent?;
            let regular = ent.file_type().is_ok_and(|t| t.is_file());
            out.push((ent.file_name().to_string_lossy().into_owned(), regular));
        }
        Ok(out)
    }

    /// `st_size` of a file or directory (`None` if it is gone).
    pub fn stat_len(&self, path: &str) -> Option<u64> {
        std::fs::metadata(self.root.join(path))
            .ok()
            .map(|m| m.len())
    }

    /// Rename a file (not synced: see [`Smgr::sync`] on its directory),
    /// closing what is open of either name.
    pub fn rename_file(&self, from: &str, to: &str) -> io::Result<()> {
        let mut fds = self.fds();
        fds.forget(from);
        fds.forget(to);
        std::fs::rename(self.root.join(from), self.root.join(to))
    }

    /// Remove a file, closing it if open.
    pub fn remove_file(&self, path: &str) -> io::Result<()> {
        let mut fds = self.fds();
        fds.forget(path);
        std::fs::remove_file(self.root.join(path))
    }

    /// The open flag that makes each write durable for `wal_sync_method`
    /// `method` (xlog.c `get_sync_bit`): `O_DSYNC` for open_datasync,
    /// `O_SYNC` for open_sync, else 0, also where the platform has neither
    /// (the caller then syncs after writing, [`Smgr::sync_by`]).
    pub fn sync_bit(method: u8) -> i32 {
        use crate::xlog::{SYNC_METHOD_OPEN, SYNC_METHOD_OPEN_DSYNC};
        #[cfg(target_os = "macos")]
        const BITS: (i32, i32) = (0x0080, 0x40_0000);
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        const BITS: (i32, i32) = (0o4010000, 0o10000);
        #[cfg(not(any(
            target_os = "macos",
            all(
                target_os = "linux",
                any(target_arch = "x86_64", target_arch = "aarch64")
            )
        )))]
        const BITS: (i32, i32) = (0, 0);
        match method {
            SYNC_METHOD_OPEN => BITS.0,
            SYNC_METHOD_OPEN_DSYNC => BITS.1,
            _ => 0,
        }
    }

    /// `fsync` a file (`pg_fsync`). Missing files are fine (already unlinked).
    pub fn sync(&self, path: &str) -> Result<()> {
        self.sync_by(path, crate::xlog::SYNC_METHOD_FSYNC)
    }

    /// Make a file durable the `wal_sync_method` way (`issue_xlog_fsync`):
    /// fsync, fdatasync, or `F_FULLFSYNC` for fsync_writethrough (std's
    /// `sync_all` on macOS). open_sync and open_datasync write through
    /// [`Smgr::sync_bit`]'s flag and need no sync; where that is 0 (or
    /// for what was written before the method changed) they fsync or
    /// fdatasync after the writes.
    // matches src/backend/access/transam/xlog.c issue_xlog_fsync
    pub fn sync_by(&self, path: &str, method: u8) -> Result<()> {
        use crate::xlog::{
            SYNC_METHOD_FDATASYNC, SYNC_METHOD_OPEN_DSYNC, SYNC_METHOD_WRITETHROUGH,
        };
        let sync = |f: &File| match method {
            SYNC_METHOD_FDATASYNC | SYNC_METHOD_OPEN_DSYNC => crate::fsync::fdatasync_file(f),
            SYNC_METHOD_WRITETHROUGH => f.sync_all(),
            _ => crate::fsync::fsync_file(f),
        };
        // The file's cached descriptor (the one written through: xlog.c
        // keeps openLogFile open across XLogWrite/issue_xlog_fsync), else
        // a fresh open (directories, files written by others).
        let cached = self.fds().files.get(path).map(|(f, ..)| f.clone());
        let f = match cached {
            Some(f) => f,
            None => match File::open(self.root.join(path)) {
                Ok(f) => Arc::new(f),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(open_error(path, &e)),
            },
        };
        (self.injected(path, true))
            .and_then(|()| sync(&f))
            .map_err(|e| fsync_error(path, &e))
    }

    /// Create an empty fork (`smgrcreate` / `mdcreate`). An existing file is
    /// an error, as upstream (a relfilenode is never reused while its file
    /// exists).
    pub fn create(&self, rel: &RelFileLocator, fork: Fork) -> Result<()> {
        let path = rel.path(fork);
        // matches tablespace.c TablespaceCreateDbspace: a tablespace's
        // per-database directory is made with its first relation.
        if rel.spc != DEFAULT_TABLESPACE && rel.spc != GLOBAL_TABLESPACE {
            let dir = db_path(rel.spc, rel.db);
            std::fs::create_dir_all(self.root.join(&dir)).map_err(|e| {
                let (code, m) = file_error(&e);
                error!(code, "could not create directory \"%s\": %m", &dir, m)
            })?;
        }
        let mut fds = self.fds();
        fds.forget(&path);
        // Read-write, and kept in the fd cache: the first write follows
        // right away and would otherwise open the file again.
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(self.root.join(&path))
            .map_err(|e| {
                let (code, m) = file_error(&e);
                error!(code, "could not create file \"%s\": %m", &path, m)
            })?;
        while fds.files.len() >= fds.max && fds.release_lru() {}
        let now = fds.clock.load(Relaxed);
        fds.files
            .insert(path, (Arc::new(f), AtomicU64::new(now), 0));
        Ok(())
    }

    /// Remove every fork and segment of a relation at once (`mdunlink` in
    /// redo, binary upgrade or for a temporary relation).
    pub fn unlink(&self, rel: &RelFileLocator) -> Result<()> {
        self.unlink_forks(rel, true)
    }

    /// Remove a dropped relation's files (`mdunlink`, not in redo): the
    /// main fork's first segment is truncated and kept until after the
    /// next checkpoint, the rest goes now. The empty file keeps its
    /// relfilenode from being reused before then: a crash would replay
    /// the drop over the new relation's file, which at wal_level minimal
    /// isn't in WAL. [`Smgr::post_checkpoint`] removes it.
    // matches src/backend/storage/smgr/md.c mdunlinkfork, register_unlink_segment
    pub fn unlink_later(&self, rel: &RelFileLocator) -> Result<()> {
        if rel.backend.is_some() {
            return self.unlink(rel);
        }
        let path = rel.path(Fork::Main);
        let cached = self.fds().files.remove(&path).map(|(f, ..)| f);
        // do_truncate: release the space now (other sessions may still hold it open)
        let r = match cached {
            Some(f) => f.set_len(0),
            None => OpenOptions::new()
                .write(true)
                .open(self.root.join(&path))
                .and_then(|f| f.set_len(0)),
        };
        match r {
            Ok(()) => {
                let mut t = lock(&self.tombstones);
                let cycle = t.cycle;
                t.files.insert((rel.db, rel.rel), (rel.spc, cycle));
            }
            // never created (or already gone): nothing to keep
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                let (code, m) = file_error(&e);
                return Err(error!(code, "could not truncate file \"%s\": %m", &path, m));
            }
        }
        self.unlink_forks(rel, false)
    }

    /// Every segment of every fork, the main fork's first one only if `main`.
    fn unlink_forks(&self, rel: &RelFileLocator, main: bool) -> Result<()> {
        let mut fds = self.fds();
        for fork in [Fork::Main, Fork::Fsm, Fork::Vm, Fork::Init] {
            let first = u32::from(fork == Fork::Main && !main);
            for segno in first.. {
                let path = Self::seg_path(rel, fork, segno);
                fds.forget(&path);
                if rel.backend.is_none() && !Self::release_space(&self.root.join(&path)) {
                    break;
                }
                match std::fs::remove_file(self.root.join(&path)) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                    Err(e) => {
                        let (code, m) = file_error(&e);
                        return Err(error!(code, "could not remove file \"%s\": %m", &path, m));
                    }
                }
            }
        }
        Ok(())
    }

    /// md.c `do_truncate` before a segment is removed: empty it, so the
    /// space comes back now even while sessions still hold it open (their
    /// [`FileCache`]s until their next block read). `false`: it's gone.
    fn release_space(full: &std::path::Path) -> bool {
        match OpenOptions::new().write(true).open(full) {
            Ok(f) => {
                let _ = f.set_len(0);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return false,
            Err(_) => {}
        }
        true
    }

    /// `SyncPreCheckpoint`: tombstones made from now on wait for the next
    /// checkpoint. Call before the checkpoint's redo point is chosen: what
    /// was registered before has its drop's commit record before it.
    pub fn pre_checkpoint(&self) {
        lock(&self.tombstones).cycle += 1;
    }

    /// `SyncPostCheckpoint`: remove the tombstones registered before the
    /// checkpoint began (their drops are behind its redo point now, so no
    /// crash replays them). Failures are WARNINGs, as stock's.
    pub fn post_checkpoint(&self) {
        let mut t = lock(&self.tombstones);
        let cycle = t.cycle;
        t.files.retain(|&(db, node), &mut (spc, c)| {
            if c == cycle {
                return true;
            }
            let rel = RelFileLocator {
                spc,
                db,
                rel: node,
                backend: None,
            };
            let path = rel.path(Fork::Main);
            self.fds().forget(&path);
            match std::fs::remove_file(self.root.join(&path)) {
                // DROP DATABASE may have removed it first
                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                    let (code, m) = file_error(&e);
                    let w = report!(Warning, code, "could not remove file \"%s\": %m", &path, m);
                    eprintln!("{w}");
                }
                _ => {}
            }
            false
        });
    }

    /// `ForgetDatabaseSyncRequests` for the directory of database `db` in
    /// tablespace `spc`, about to be removed: a database made later with
    /// its OID must not lose files to these.
    pub fn forget_tombstones(&self, db: Oid, spc: Oid) {
        lock(&self.tombstones)
            .files
            .retain(|&(d, _), &mut (s, _)| d != db || s != spc);
    }

    /// `GetNewRelFileNumber`'s check: `rel`'s main fork exists, or a
    /// tombstone with its number waits in any tablespace.
    pub fn file_number_taken(&self, rel: &RelFileLocator) -> bool {
        self.exists(rel, Fork::Main)
            || lock(&self.tombstones)
                .files
                .contains_key(&(rel.db, rel.rel))
    }

    /// Whether `rel`'s main fork is a tombstone (the relation was dropped).
    pub fn is_tombstone(&self, rel: &RelFileLocator) -> bool {
        rel.backend.is_none()
            && (lock(&self.tombstones).files.get(&(rel.db, rel.rel)))
                .is_some_and(|t| t.0 == rel.spc)
    }

    /// Cut a fork down to `nblocks` blocks (`mdtruncate`): later segments
    /// go, the last kept one is shortened. A missing fork is fine.
    pub fn truncate(&self, rel: &RelFileLocator, fork: Fork, nblocks: u32) -> Result<()> {
        let mut fds = self.fds();
        for segno in 0.. {
            let path = Self::seg_path(rel, fork, segno);
            let full = self.root.join(&path);
            if !full.exists() {
                return Ok(());
            }
            let first = segno * RELSEG_SIZE;
            let keep = nblocks.saturating_sub(first).min(RELSEG_SIZE) as u64 * BLCKSZ as u64;
            let r = if keep == 0 && segno > 0 {
                fds.forget(&path);
                Self::release_space(&full);
                std::fs::remove_file(&full)
            } else {
                OpenOptions::new()
                    .write(true)
                    .open(&full)
                    .and_then(|f| f.set_len(keep))
            };
            r.map_err(|e| {
                let (code, m) = file_error(&e);
                error!(
                    code,
                    "could not truncate file \"%s\" to %u blocks: %m", &path, nblocks, m
                )
            })?;
        }
        Ok(())
    }

    /// `create_tablespace_directories`: `pg_tblspc/<oid>` (a real directory
    /// for an in-place tablespace, else a symlink to `location`) and the
    /// version directory inside it.
    pub fn create_tablespace_dirs(&self, oid: Oid, location: &str) -> Result<()> {
        self.make_tablespace_dirs(oid, location, false)
    }

    /// [`Self::create_tablespace_dirs`] in redo (`InRecovery`): a version
    /// directory already there is fine, an old symlink is replaced.
    pub(crate) fn create_tablespace_dirs_redo(&self, oid: Oid, location: &str) -> Result<()> {
        self.make_tablespace_dirs(oid, location, true)
    }

    fn make_tablespace_dirs(&self, oid: Oid, location: &str, redo: bool) -> Result<()> {
        use std::fs;
        let fail = |what: &str, p: &str, e: &io::Error| {
            let (code, m) = file_error(e);
            error!(code, "could not %s \"%s\": %m", what, p, m)
        };
        let linkloc = format!("pg_tblspc/{oid}");
        let in_place = location.is_empty();
        if in_place {
            match fs::create_dir(self.root.join(&linkloc)) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => {
                    return Err(fail("create directory", &linkloc, &e));
                }
                _ => {}
            }
        }
        let (versioned, vpath) = if in_place {
            let v = format!("{linkloc}/{TABLESPACE_VERSION_DIRECTORY}");
            let p = self.root.join(&v);
            (v, p)
        } else {
            let v = format!("{location}/{TABLESPACE_VERSION_DIRECTORY}");
            let p = PathBuf::from(&v);
            (v, p)
        };
        if !in_place && !std::path::Path::new(location).is_dir() {
            return Err(match fs::metadata(location) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => error!(
                    sqlstate::UNDEFINED_FILE,
                    "directory \"%s\" does not exist", location
                ),
                Err(e) => fail("set permissions on directory", location, &e),
                Ok(_) => error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" exists but is not a directory", location
                ),
            });
        }
        match fs::metadata(&vpath) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&vpath).map_err(|e| fail("create directory", &versioned, &e))?;
            }
            Err(e) => return Err(fail("stat directory", &versioned, &e)),
            Ok(m) if !m.is_dir() => {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" exists but is not a directory", &versioned
                ));
            }
            Ok(_) if !redo => {
                return Err(error!(
                    sqlstate::OBJECT_IN_USE,
                    "directory \"%s\" already in use as a tablespace", &versioned
                ));
            }
            Ok(_) => {}
        }
        if !in_place && redo {
            // remove_tablespace_symlink
            let _ = fs::remove_file(self.root.join(&linkloc));
        }
        #[cfg(unix)]
        if !in_place {
            std::os::unix::fs::symlink(location, self.root.join(&linkloc))
                .map_err(|e| fail("create symbolic link", &linkloc, &e))?;
        }
        Ok(())
    }

    /// `destroy_tablespace_directories` (not redo): `Ok(false)` if some
    /// database directory in it still has files (nothing removed then).
    pub fn destroy_tablespace_dirs(&self, oid: Oid) -> Result<bool> {
        use std::fs;
        let linkloc = format!("pg_tblspc/{oid}");
        let versioned = format!("{linkloc}/{TABLESPACE_VERSION_DIRECTORY}");
        self.fds().forget_dir(&linkloc);
        let rm_err = |what: &str, p: &str, e: &io::Error| {
            let (code, m) = file_error(e);
            error!(code, "could not %s \"%s\": %m", what, p, m)
        };
        match fs::read_dir(self.root.join(&versioned)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // ponytail: stock sends this WARNING to the client.
                eprintln!("WARNING:  could not open directory \"{versioned}\"");
            }
            Err(e) => return Err(rm_err("open directory", &versioned, &e)),
            Ok(dir) => {
                let subs: Vec<_> = dir.filter_map(|d| d.ok()).collect();
                for d in &subs {
                    if fs::read_dir(d.path()).is_ok_and(|mut r| r.next().is_some()) {
                        return Ok(false);
                    }
                }
                for d in subs {
                    let shown = format!("{versioned}/{}", d.file_name().to_string_lossy());
                    fs::remove_dir(d.path()).map_err(|e| rm_err("remove directory", &shown, &e))?;
                }
                fs::remove_dir(self.root.join(&versioned))
                    .map_err(|e| rm_err("remove directory", &versioned, &e))?;
            }
        }
        let full = self.root.join(&linkloc);
        match fs::symlink_metadata(&full) {
            Ok(m) if m.is_dir() => fs::remove_dir(&full),
            Ok(_) => fs::remove_file(&full),
            Err(e) => Err(e),
        }
        .or_else(|e| match e.kind() {
            io::ErrorKind::NotFound => Ok(()),
            _ => Err(rm_err("remove directory", &linkloc, &e)),
        })?;
        Ok(true)
    }

    /// Whether a database directory in tablespace `oid` has files (a
    /// standby session's temporary files: `destroy_tablespace_directories`
    /// would fail).
    pub(crate) fn tablespace_has_files(&self, oid: Oid) -> bool {
        let versioned = format!("pg_tblspc/{oid}/{TABLESPACE_VERSION_DIRECTORY}");
        std::fs::read_dir(self.root.join(versioned)).is_ok_and(|dir| {
            dir.filter_map(|d| d.ok())
                .any(|d| std::fs::read_dir(d.path()).is_ok_and(|mut r| r.next().is_some()))
        })
    }

    /// `destroy_tablespace_directories` in redo: what can't be removed is
    /// a LOG message (`log`); false if a database directory in it (or a
    /// standby session's `pgsql_tmp`) kept the version directory.
    pub(crate) fn destroy_tablespace_dirs_redo(
        &self,
        oid: Oid,
        log: &mut dyn FnMut(PgError),
    ) -> bool {
        use std::fs;
        let linkloc = format!("pg_tblspc/{oid}");
        let versioned = format!("{linkloc}/{TABLESPACE_VERSION_DIRECTORY}");
        self.fds().forget_dir(&linkloc);
        let mut fail = |what: &str, p: &str, e: &io::Error| {
            let (code, m) = file_error(e);
            let mut e = error!(code, "could not %s \"%s\": %m", what, p, m);
            e.severity = errors::Severity::Log;
            log(e);
        };
        match fs::read_dir(self.root.join(&versioned)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                fail("open directory", &versioned, &e);
                return false;
            }
            Ok(dir) => {
                for d in dir.filter_map(|d| d.ok()) {
                    if let Err(e) = fs::remove_dir(d.path()) {
                        let shown = format!("{versioned}/{}", d.file_name().to_string_lossy());
                        fail("remove directory", &shown, &e);
                    }
                }
                if let Err(e) = fs::remove_dir(self.root.join(&versioned)) {
                    fail("remove directory", &versioned, &e);
                    return false;
                }
            }
        }
        let full = self.root.join(&linkloc);
        match fs::symlink_metadata(&full) {
            Ok(m) if m.is_dir() => {
                (fs::remove_dir(&full)).unwrap_or_else(|e| fail("remove directory", &linkloc, &e))
            }
            Ok(_) => (fs::remove_file(&full))
                .unwrap_or_else(|e| fail("remove symbolic link", &linkloc, &e)),
            Err(e) => fail("stat file", &linkloc, &e),
        }
        true
    }

    /// Make the directory of `rel`'s database (`TablespaceCreateDbspace`
    /// with `isRedo`: replay may write to a database dropped later on).
    pub fn create_dir_for(&self, rel: &RelFileLocator) -> Result<()> {
        let dir = db_path(rel.spc, rel.db);
        std::fs::create_dir_all(self.root.join(&dir)).map_err(|e| {
            let (code, m) = file_error(&e);
            error!(code, "could not create directory \"%s\": %m", &dir, m)
        })
    }

    /// After crash recovery: every unlogged relation is reset to its init
    /// fork (reinit.c `ResetUnloggedRelations`, cleanup then init), and the
    /// temporary relations of dead sessions go (fd.c `RemovePgTempFiles`).
    pub fn reset_unlogged(&self) -> Result<()> {
        use std::fs;
        self.fds().files.clear();
        let fail = |what: &str, p: &std::path::Path, e: &io::Error| {
            let (code, m) = file_error(e);
            error!(
                code,
                "could not %s \"%s\": %m",
                what,
                p.display().to_string(),
                m
            )
        };
        let subdirs = |p: PathBuf| -> Vec<PathBuf> {
            fs::read_dir(p)
                .map(|d| {
                    (d.filter_map(|e| e.ok()).map(|e| e.path()))
                        .filter(|p| p.is_dir())
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut dbs = subdirs(self.root.join("base"));
        for spc in subdirs(self.root.join("pg_tblspc")) {
            dbs.extend(subdirs(spc.join(TABLESPACE_VERSION_DIRECTORY)));
        }
        for db in dbs {
            let names: Vec<String> = fs::read_dir(&db)
                .map_err(|e| fail("open directory", &db, &e))?
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect();
            // "<relfilenode>[_<fork>][.<segno>]" or "t<proc>_<relfilenode>..."
            let base = |n: &str| n.split(['_', '.']).next().unwrap_or("").to_string();
            let inits: Vec<String> = (names.iter())
                .filter(|n| n.ends_with("_init") && base(n).bytes().all(|b| b.is_ascii_digit()))
                .map(|n| base(n))
                .collect();
            for n in &names {
                let temp = n.starts_with('t')
                    && n[1..]
                        .split('_')
                        .next()
                        .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
                let unlogged = inits.contains(&base(n)) && !n.contains("_init");
                if temp || unlogged {
                    let p = db.join(n);
                    fs::remove_file(&p).map_err(|e| fail("remove file", &p, &e))?;
                }
            }
            for rel in inits {
                for n in names
                    .iter()
                    .filter(|n| base(n) == rel && n.contains("_init"))
                {
                    let (from, to) = (db.join(n), db.join(n.replacen("_init", "", 1)));
                    fs::copy(&from, &to).map_err(|e| fail("copy file", &from, &e))?;
                    File::open(&to)
                        .and_then(|f| crate::fsync::fsync_file(&f))
                        .map_err(|e| fail("fsync file", &to, &e))?;
                }
            }
        }
        Ok(())
    }

    /// `MakePGDirectory`, then fsync it.
    pub fn create_dir(&self, path: &str) -> Result<()> {
        std::fs::create_dir(self.root.join(path)).map_err(|e| {
            let (code, m) = file_error(&e);
            error!(code, "could not create directory \"%s\": %m", path, m)
        })?;
        self.sync(path)
    }

    /// Whether a directory exists (`check_db_file_conflict`).
    pub fn dir_exists(&self, path: &str) -> bool {
        self.root.join(path).is_dir()
    }

    /// Whether the file `path` (relative to the data folder) exists.
    pub fn file_exists(&self, path: &str) -> bool {
        self.root.join(path).is_file()
    }

    /// Copy a database directory's files into a new directory (copydir.c
    /// `copydir` without recursion, as `CreateDatabaseUsingFileCopy` uses
    /// it); [`Smgr::sync_dir`] fsyncs them, which copydir does after the
    /// copy loop too. `pg_internal.init` (the relcache init file) is left
    /// out, as the default WAL_LOG strategy leaves it out: it is rebuilt on
    /// connect. So are dropped relations' tombstones (stock checkpoints
    /// before the copy to remove them); none goes while we copy.
    pub fn copy_dir(&self, src: &str, dst: &str) -> Result<()> {
        let tombstones = lock(&self.tombstones);
        let dead: std::collections::HashSet<String> = (tombstones.files.iter())
            .filter(|&(&(db, _), &(spc, _))| db_path(spc, db) == src)
            .map(|(&(_, node), _)| node.to_string())
            .collect();
        self.relmaps
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let io = |what: &'static str, path: &str, e: &io::Error| {
            let (code, m) = file_error(e);
            PgError::new(errors::Severity::Error, code, what, errors::args![path, m])
        };
        let to = self.root.join(dst);
        std::fs::create_dir(&to)
            .map_err(|e| io("could not create directory \"%s\": %m", dst, &e))?;
        let entries = std::fs::read_dir(self.root.join(src))
            .map_err(|e| io("could not open directory \"%s\": %m", src, &e))?;
        for ent in entries {
            let ent = ent.map_err(|e| io("could not read directory \"%s\": %m", src, &e))?;
            let name = ent.file_name();
            let is_file = ent.file_type().is_ok_and(|t| t.is_file());
            if !is_file || name == "pg_internal.init" || dead.contains(&*name.to_string_lossy()) {
                continue;
            }
            let (from, dest) = (ent.path(), to.join(&name));
            let shown = format!("{src}/{}", name.to_string_lossy());
            std::fs::copy(&from, &dest)
                .map_err(|e| io("could not copy file \"%s\": %m", &shown, &e))?;
        }
        Ok(())
    }

    /// fsync every file of a directory [`Smgr::copy_dir`] made, then the
    /// directory itself (copydir.c's second loop). Plain `fsync(2)` like
    /// `pg_fsync`, not `sync_all` (`F_FULLFSYNC` on macOS, ~30x slower).
    pub fn sync_dir(&self, dir: &str) -> Result<()> {
        let to = self.root.join(dir);
        let entries = std::fs::read_dir(&to).map_err(|e| open_error(dir, &e))?;
        for ent in entries {
            let ent = ent.map_err(|e| open_error(dir, &e))?;
            if ent.file_type().is_ok_and(|t| t.is_file()) {
                let shown = format!("{dir}/{}", ent.file_name().to_string_lossy());
                File::open(ent.path())
                    .and_then(|f| crate::fsync::fsync_file(&f))
                    .map_err(|e| fsync_error(&shown, &e))?;
            }
        }
        File::open(&to)
            .and_then(|f| crate::fsync::fsync_file(&f))
            .map_err(|e| fsync_error(dir, &e))
    }

    /// Remove a database directory and everything in it (`rmtree`). Like
    /// `remove_dbtablespaces`, failure is only a WARNING upstream; the
    /// caller decides.
    pub fn remove_dir(&self, path: &str) -> io::Result<()> {
        self.relmaps
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let mut fds = self.fds();
        fds.forget_dir(path);
        match std::fs::remove_dir_all(self.root.join(path)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            r => r,
        }
    }

    /// Write one block (`mdwritev`/`mdextend`); the caller has set the
    /// checksum. Blocks past the end extend the file.
    pub fn write_block(
        &self,
        rel: &RelFileLocator,
        fork: Fork,
        blkno: u32,
        buf: &[u8; BLCKSZ],
    ) -> Result<()> {
        let path = Self::seg_path(rel, fork, blkno / RELSEG_SIZE);
        let offset = (blkno % RELSEG_SIZE) as u64 * BLCKSZ as u64;
        self.write_at(&path, offset, buf).map_err(|e| {
            // only a block past the end needs new space (mdextend)
            if e.code == sqlstate::DISK_FULL {
                extend_error(&path, &io::Error::from_raw_os_error(28))
            } else {
                e
            }
        })
    }

    /// Writes a zero block at `blkno`, the fork's new end, before the
    /// buffer for it is handed out (`smgrzeroextend`), so a full disk is
    /// an ERROR here rather than a failed write at checkpoint.
    pub fn zero_extend(&self, rel: &RelFileLocator, fork: Fork, blkno: u32) -> Result<()> {
        self.zero_extend_by(rel, fork, blkno, 1)
    }

    /// `mdzeroextend`: `n` zero blocks from `blkno` on, allocated with
    /// `posix_fallocate` when more than 8 (as stock), else written.
    pub fn zero_extend_by(
        &self,
        rel: &RelFileLocator,
        fork: Fork,
        mut blkno: u32,
        mut n: u32,
    ) -> Result<()> {
        while n > 0 {
            // within one segment
            let k = n.min(RELSEG_SIZE - blkno % RELSEG_SIZE);
            let path = Self::seg_path(rel, fork, blkno / RELSEG_SIZE);
            let offset = (blkno % RELSEG_SIZE) as u64 * BLCKSZ as u64;
            let len = k as u64 * BLCKSZ as u64;
            let f = self.file(&path, true).map_err(|e| open_error(&path, &e))?;
            (self.injected(&path, false))
                .and_then(|()| self.space_for(Some(&f), offset + len))
                .and_then(
                    |()| match k > 8 && crate::fsync::fallocate_file(&f, offset, len)? {
                        true => Ok(()),
                        false => f.write_all_at(&vec![0; len as usize], offset),
                    },
                )
                .map_err(|e| extend_error(&path, &e))?;
            (blkno, n) = (blkno + k, n - k);
        }
        Ok(())
    }

    /// `fsync` every segment of a fork.
    pub fn sync_rel(&self, rel: &RelFileLocator, fork: Fork) -> Result<()> {
        for segno in 0.. {
            let path = Self::seg_path(rel, fork, segno);
            if !self.root.join(&path).exists() {
                return Ok(());
            }
            self.sync(&path)?;
        }
        Ok(())
    }

    fn seg_path(rel: &RelFileLocator, fork: Fork, segno: u32) -> String {
        let p = rel.path(fork);
        if segno == 0 {
            p
        } else {
            format!("{p}.{segno}")
        }
    }

    /// Whether the fork's first segment exists (`smgrexists`).
    pub fn exists(&self, rel: &RelFileLocator, fork: Fork) -> bool {
        self.root.join(rel.path(fork)).is_file()
    }

    /// Number of blocks in a fork (`mdnblocks`): full segments, then the
    /// size of the first non-full one.
    pub fn nblocks(&self, rel: &RelFileLocator, fork: Fork) -> Result<u32> {
        let mut total = 0u32;
        for segno in 0.. {
            let path = Self::seg_path(rel, fork, segno);
            let len = match std::fs::metadata(self.root.join(&path)) {
                Ok(m) => m.len(),
                Err(e) if segno > 0 && e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(open_error(&path, &e)),
            };
            let blocks = (len / BLCKSZ as u64).min(RELSEG_SIZE as u64) as u32;
            total += blocks;
            if blocks < RELSEG_SIZE {
                break;
            }
        }
        Ok(total)
    }

    /// Read one block into `buf` (`mdreadv`). Reading past the end is an
    /// error, as upstream (callers check `nblocks` first).
    /// [`Self::read_block`] of consecutive blocks from `blkno` on (one
    /// segment's, `bufs.len()` at most `RELSEG_SIZE`) in one vectored read
    /// (md.c `mdreadv`): how many came in whole (short at end of file). An
    /// error, or none at all, is reported as `read_block` reports it.
    pub fn read_blocks(
        &self,
        rel: &RelFileLocator,
        fork: Fork,
        blkno: u32,
        bufs: &mut [&mut [u8; BLCKSZ]],
    ) -> Result<usize> {
        self.read_blocks_in(None, rel, fork, blkno, bufs)
    }

    /// [`Self::read_blocks`] through a session's [`FileCache`].
    pub(crate) fn read_blocks_in(
        &self,
        cache: Option<&FileCache>,
        rel: &RelFileLocator,
        fork: Fork,
        blkno: u32,
        bufs: &mut [&mut [u8; BLCKSZ]],
    ) -> Result<usize> {
        let offset = (blkno % RELSEG_SIZE) as u64 * BLCKSZ as u64;
        let mut v: Vec<&mut [u8]> = bufs.iter_mut().map(|b| &mut b[..]).collect();
        let n = loop {
            let r = self.with_block_file(cache, rel, fork, blkno, |f| {
                crate::fsync::preadv_file(f, &mut v, offset)
            });
            match r {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                r => break r.unwrap_or(0) / BLCKSZ,
            }
        };
        if n == 0 {
            self.read_block_in(cache, rel, fork, blkno, bufs[0])?;
            return Ok(1);
        }
        Ok(n)
    }

    pub fn read_block(
        &self,
        rel: &RelFileLocator,
        fork: Fork,
        blkno: u32,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<()> {
        self.read_block_in(None, rel, fork, blkno, buf)
    }

    /// [`Self::read_block`] through a session's [`FileCache`].
    pub(crate) fn read_block_in(
        &self,
        cache: Option<&FileCache>,
        rel: &RelFileLocator,
        fork: Fork,
        blkno: u32,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<()> {
        let offset = (blkno % RELSEG_SIZE) as u64 * BLCKSZ as u64;
        let path = || Self::seg_path(rel, fork, blkno / RELSEG_SIZE);
        let n = (self.with_block_file(cache, rel, fork, blkno, |f| read_full(f, offset, buf)))
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => {
                    open_error(&path(), &e)
                }
                _ => {
                    let (code, m) = file_error(&e);
                    error!(
                        code,
                        "could not read blocks %u..%u in file \"%s\": %m",
                        blkno,
                        blkno,
                        &path(),
                        m
                    )
                }
            })?;
        if n != BLCKSZ {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "could not read blocks %u..%u in file \"%s\": read only %zu of %zu bytes",
                blkno,
                blkno,
                &path(),
                n,
                BLCKSZ
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        let shared = RelFileLocator {
            spc: GLOBAL_TABLESPACE,
            db: 0,
            rel: 1262,
            backend: None,
        };
        assert_eq!(shared.path(Fork::Main), "global/1262");
        assert_eq!(shared.path(Fork::Fsm), "global/1262_fsm");
        let r = RelFileLocator {
            spc: DEFAULT_TABLESPACE,
            db: 5,
            rel: 16384,
            backend: None,
        };
        assert_eq!(r.path(Fork::Vm), "base/5/16384_vm");
        assert_eq!(Smgr::seg_path(&r, Fork::Main, 2), "base/5/16384.2");
        assert_eq!(Smgr::seg_path(&r, Fork::Init, 1), "base/5/16384_init.1");
        let t = RelFileLocator { spc: 16400, ..r };
        assert_eq!(
            t.path(Fork::Main),
            "pg_tblspc/16400/PG_19_202610061/5/16384"
        );
        let tmp = RelFileLocator {
            backend: Some(3),
            ..r
        };
        assert_eq!(tmp.path(Fork::Init), "base/5/t3_16384_init");
    }

    /// Cached files never outlive their path: a file removed or replaced
    /// and made again reads as the new one, through any clone.
    #[test]
    fn local_cache_follows_generation() {
        let c: LocalCache<u32, u32, 2> = Default::default();
        let g = Arc::new(Gen::default());
        let get = |g: &Arc<Gen>, k, v: u32| {
            (c.with(g, k, || Ok::<_, ()>(Arc::new(v)), |x| *x)).map(|r| r.unwrap())
        };
        assert_eq!(get(&g, 1, 10), Some(10));
        assert_eq!(get(&g, 1, 11), Some(10));
        g.bump();
        assert_eq!(get(&g, 1, 12), Some(12));
        // at most N: the oldest goes
        get(&g, 2, 20);
        get(&g, 3, 30);
        assert_eq!(get(&g, 1, 13), Some(13));
        // another table's entries aren't taken for this one's
        let g2 = Arc::new(Gen::default());
        assert_eq!(get(&g2, 1, 99), Some(99));
        assert_eq!(get(&g, 1, 14), Some(14));
        // a bump while loading: used once, not kept
        let r = c.with(
            &g,
            5,
            || {
                g.bump();
                Ok::<_, ()>(Arc::new(50))
            },
            |x| *x,
        );
        assert_eq!(r, Some(Ok(50)));
        assert_eq!(get(&g, 5, 51), Some(51));
        // busy (another thread of the session): use the table
        let _busy = c.0.lock().unwrap();
        assert_eq!(get(&g, 5, 52), None);
    }

    #[test]
    fn fd_cache_follows_files() {
        let dir = std::env::temp_dir().join(format!("smgr-fds-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("base/5")).unwrap();
        let s = Smgr::new(&dir);
        let other = s.clone();
        let r = RelFileLocator {
            spc: DEFAULT_TABLESPACE,
            db: 5,
            rel: 16384,
            backend: None,
        };
        let page = |b: u8| [b; BLCKSZ];
        // (each through a session file cache of its own, as the pool reads)
        let caches = [FileCache::default(), FileCache::default()];
        let read = |s: &Smgr, blk| {
            let mut p = [0; BLCKSZ];
            let c = &caches[std::ptr::eq(s, &other) as usize];
            s.read_block_in(Some(c), &r, Fork::Main, blk, &mut p)
                .map(|_| p[0])
        };
        s.create(&r, Fork::Main).unwrap();
        s.write_block(&r, Fork::Main, 0, &page(1)).unwrap();
        assert_eq!(read(&other, 0).unwrap(), 1);
        // unlink + create: the old file's handle is gone.
        other.unlink(&r).unwrap();
        assert!(read(&s, 0).is_err());
        s.create(&r, Fork::Main).unwrap();
        other.write_block(&r, Fork::Main, 0, &page(2)).unwrap();
        assert_eq!(read(&s, 0).unwrap(), 2);
        // truncate away a later segment, then extend into it again.
        s.write_block(&r, Fork::Main, RELSEG_SIZE, &page(3))
            .unwrap();
        assert_eq!(read(&other, RELSEG_SIZE).unwrap(), 3);
        other.truncate(&r, Fork::Main, 1).unwrap();
        assert_eq!(s.nblocks(&r, Fork::Main).unwrap(), 1);
        s.write_block(&r, Fork::Main, RELSEG_SIZE, &page(4))
            .unwrap();
        assert!(dir.join("base/5/16384.1").exists());
        assert_eq!(read(&other, RELSEG_SIZE).unwrap(), 4);
        // replace_file (pg_filenode.map) is seen at once.
        s.write_at("base/5/map", 0, b"old").unwrap();
        assert_eq!(other.read_file("base/5/map", 3).unwrap(), b"old");
        s.replace_file("base/5/map.tmp", "base/5/map", b"new")
            .unwrap();
        assert_eq!(other.read_file("base/5/map", 3).unwrap(), b"new");
        // sync uses the cached handle; a removed file or a directory too.
        s.write_at("base/5/map", 0, b"x").unwrap();
        assert!(s.fds().files.contains_key("base/5/map"));
        s.sync("base/5/map").unwrap();
        // An O_DSYNC write reopens it; plain writes keep that handle.
        let bit = Smgr::sync_bit(crate::xlog::SYNC_METHOD_OPEN_DSYNC);
        s.try_write_at_with("base/5/map", 1, b"y", bit).unwrap();
        s.write_at("base/5/map", 2, b"z").unwrap();
        assert_eq!(s.fds().files["base/5/map"].2, bit);
        assert_eq!(other.read_file("base/5/map", 3).unwrap(), b"xyz");
        other.remove_file("base/5/map").unwrap();
        s.sync("base/5/map").unwrap();
        s.sync("base/5").unwrap();
        // Bounded like max_files_per_process.
        for i in 0..MAX_FILES + 5 {
            s.write_at(&format!("base/5/f{i}"), 0, b"x").unwrap();
        }
        assert_eq!(s.fds().files.len(), MAX_FILES);
        // A dropped database directory takes its handles with it.
        other.remove_dir("base/5").unwrap();
        assert!(s.fds().files.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
