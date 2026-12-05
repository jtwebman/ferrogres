//! A stand-in for the buffer manager (src/backend/storage/buffer/bufmgr.c):
//! every page we modify stays in memory until [`Buffers::flush`] writes it
//! (with its checksum) through smgr. Pages only read are not cached.
//!
//! WAL: every change to a page of a WAL-logged relation is logged before
//! the pool lock is let go. Code with its own record (heap, btree) calls
//! [`Buffers::log`], which takes full-page images as stock decides them and
//! stamps `pd_lsn`. Any other page changed under a [`PoolGuard`] is logged
//! when the guard drops, as `XLOG_FPI` images (`log_newpages`: up to 32
//! blocks per record), which stock replays whatever the access method.
//!
//! Temporary relations' pages are the owning session's local buffers
//! ([`crate::localbuf`]), never logged nor checkpointed.
//!
//! ponytail: one global lock, no eviction, write-back only at checkpoint;
//! memory grows with the pages written between checkpoints. Phase 2's
//! shared buffer pool (clock sweep, per-buffer content locks, WAL-before-data)
//! replaces this module; callers only see `with_lock`/`read`/`flush`.

use crate::localbuf::{LocalBuffers, LocalCounters};
use crate::xlog::{self, Lsn, Record, Wal};
use crate::{BLCKSZ, Fork, RelFileLocator, Result, Smgr, page};
use errors::{error, sqlstate};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};

pub type Page = Box<[u8; BLCKSZ]>;

/// A pinned local buffer (`Buffer` < 0), from [`Buffers::read_pinned`].
#[derive(Clone, Copy, Debug)]
pub struct LocalPin {
    tag: Tag,
    slot: usize,
}
pub(crate) type Tag = (RelFileLocator, Fork, u32);

pub struct Buffers {
    inner: Mutex<Pool>,
    /// The WAL, opened on first use. Lock order: pool, transaction state,
    /// WAL.
    wal: Mutex<Option<Wal>>,
    smgr: Smgr,
    /// `pg_control` as read at open, and whether it said "shut down".
    control: Vec<u8>,
    shut_down: bool,
    pub(crate) wal_settings: xlog::WalSettings,
}

impl std::fmt::Debug for Buffers {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Buffers").finish_non_exhaustive()
    }
}

/// The locked pool: modified pages plus the size of each fork including
/// blocks not yet written.
#[derive(Default)]
pub struct Pool {
    pages: HashMap<Tag, Page>,
    nblocks: HashMap<(RelFileLocator, Fork), u32>,
    /// Pages handed out for change under the current guard, with their
    /// content as of then or as last logged (`None`: a new block).
    touched: HashMap<Tag, Option<Page>>,
    /// `RelationNeedsWAL` by relation: not temp, no init fork (unlogged).
    logged: HashMap<RelFileLocator, bool>,
    /// Relations whose touched pages are logged as standard pages, holes
    /// left out whatever they hold (`log_newpage_range`'s `page_std`).
    std_pages: HashSet<RelFileLocator>,
    /// Block I/O since startup (`pg_stat_io`).
    counters: IoCounters,
    /// Each session's local buffers, by proc number.
    local: HashMap<u32, LocalBuffers>,
    local_counters: LocalCounters,
    /// `DataChecksumsEnabled`, for local pages written on eviction.
    checksums: bool,
}

/// Relation block I/O done by the pool.
#[derive(Clone, Copy, Default, Debug)]
pub struct IoCounters {
    pub extends: u64,
    pub writes: u64,
    pub fsyncs: u64,
    /// Temporary relations' (local buffers).
    pub local: LocalCounters,
}

/// The locked pool. Dropping it logs the pages changed under it that no
/// record covered (see the module doc).
pub struct PoolGuard<'a> {
    pool: MutexGuard<'a, Pool>,
    b: &'a Buffers,
}

impl std::ops::Deref for PoolGuard<'_> {
    type Target = Pool;
    fn deref(&self) -> &Pool {
        &self.pool
    }
}

impl std::ops::DerefMut for PoolGuard<'_> {
    fn deref_mut(&mut self) -> &mut Pool {
        &mut self.pool
    }
}

impl PoolGuard<'_> {
    /// Log the pages changed so far under this guard that no record
    /// covered (what dropping it does), so later records follow them.
    pub fn log_touched(&mut self) -> Result<()> {
        self.b.log_touched(&mut self.pool)
    }
}

impl Drop for PoolGuard<'_> {
    fn drop(&mut self) {
        // A failed WAL write sticks in `Wal` and fails the next flush
        // (commit); nothing else can go wrong here.
        let _ = self.b.log_touched(&mut self.pool);
    }
}

impl Pool {
    /// `RelationGetNumberOfBlocks`, counting extensions not yet on disk.
    pub fn nblocks(&mut self, smgr: &Smgr, rel: RelFileLocator, fork: Fork) -> Result<u32> {
        if let Some(&n) = self.nblocks.get(&(rel, fork)) {
            return Ok(n);
        }
        let n = if fork != Fork::Main && !smgr.exists(&rel, fork) {
            0
        } else {
            smgr.nblocks(&rel, fork)?
        };
        self.nblocks.insert((rel, fork), n);
        Ok(n)
    }

    /// A page to modify (`ReadBuffer` + exclusive lock + `MarkBufferDirty`).
    /// Disk pages are checked like a scan checks them.
    pub fn page(
        &mut self,
        smgr: &Smgr,
        checksums: bool,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Result<&mut [u8; BLCKSZ]> {
        let tag = (rel, fork, blk);
        if let Some(b) = rel.backend {
            let lb = self.local.entry(b).or_default();
            return lb.page(smgr, self.checksums, &mut self.local_counters, tag);
        }
        if let std::collections::hash_map::Entry::Vacant(e) = self.pages.entry(tag) {
            let mut p: Page = Box::new([0; BLCKSZ]);
            smgr.read_block(&rel, fork, blk, &mut p)?;
            if page::verify(&p[..], blk, checksums).is_err() {
                return Err(error!(
                    sqlstate::DATA_CORRUPTED,
                    "invalid page in block %u of relation \"%s\"",
                    blk,
                    rel.path(fork)
                ));
            }
            e.insert(p);
        }
        let p = self.pages.get_mut(&tag).unwrap();
        self.touched.entry(tag).or_insert_with(|| Some(p.clone()));
        Ok(p)
    }

    /// `MarkBufferDirty` without a record: the change to a block made under
    /// the current guard is not to be logged (nextval's unlogged fetches).
    pub fn skip_wal(&mut self, rel: RelFileLocator, fork: Fork, blk: u32) {
        self.touched.remove(&(rel, fork, blk));
    }

    /// Whether a block was changed under the current guard and not logged
    /// since.
    pub fn has_unlogged(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        let tag = (rel, fork, blk);
        match (self.touched.get(&tag), self.pages.get(&tag)) {
            (Some(Some(before)), Some(p)) => before[..] != p[..],
            (Some(None), Some(p)) => !page::is_new(&p[..]),
            _ => false,
        }
    }

    /// Log `rel`'s pages touched under this guard as standard pages, their
    /// holes left out (`log_newpage_range(..., page_std = true)`).
    pub fn standard_pages(&mut self, rel: RelFileLocator) {
        self.std_pages.insert(rel);
    }

    /// `RelationNeedsWAL` for a relation's files: not temporary, and not
    /// unlogged (an unlogged relation has an init fork, which is logged).
    pub fn needs_wal(&mut self, smgr: &Smgr, rel: RelFileLocator, fork: Fork) -> bool {
        if rel.backend.is_some() {
            return false;
        }
        fork == Fork::Init
            || *(self.logged)
                .entry(rel)
                .or_insert_with(|| !smgr.exists(&rel, Fork::Init))
    }

    /// Copy a block into `buf` without caching it: our modified copy, or
    /// the disk block (checked like a scan checks it).
    pub fn get(
        &self,
        smgr: &Smgr,
        checksums: bool,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<()> {
        if let Some(p) = self.cached(&(rel, fork, blk)) {
            buf.copy_from_slice(&p[..]);
            return Ok(());
        }
        smgr.read_block(&rel, fork, blk, buf)?;
        if page::verify(&buf[..], blk, checksums).is_err() {
            return Err(errors::error!(
                errors::sqlstate::DATA_CORRUPTED,
                "invalid page in block %u of relation \"%s\"",
                blk,
                rel.path(fork)
            ));
        }
        Ok(())
    }

    /// Add a new block initialized by `init` (`ExtendBufferedRel`).
    pub fn extend(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        init: impl FnOnce(&mut [u8]),
    ) -> Result<(u32, &mut [u8; BLCKSZ])> {
        let blk = self.nblocks(smgr, rel, fork)?;
        if let Some(b) = rel.backend {
            let lb = self.local.entry(b).or_default();
            let tag = (rel, fork, blk);
            let p = lb.extend(smgr, self.checksums, &mut self.local_counters, tag)?;
            init(&mut p[..]);
            self.nblocks.insert((rel, fork), blk + 1);
            return Ok((blk, p));
        }
        self.counters.extends += 1;
        self.nblocks.insert((rel, fork), blk + 1);
        let mut p: Page = Box::new([0; BLCKSZ]);
        init(&mut p[..]);
        self.touched.insert((rel, fork, blk), None);
        let slot = self
            .pages
            .entry((rel, fork, blk))
            .insert_entry(p)
            .into_mut();
        Ok((blk, slot))
    }

    /// Give `dst` copies of all of `src`'s blocks, ours in memory
    /// included (`RelationCopyStorage`; ALTER TABLE SET TABLESPACE).
    pub fn copy_rel(
        &mut self,
        smgr: &Smgr,
        checksums: bool,
        src: RelFileLocator,
        dst: RelFileLocator,
    ) -> Result<()> {
        let mut buf: Page = Box::new([0; BLCKSZ]);
        for fork in [Fork::Main, Fork::Fsm, Fork::Vm, Fork::Init] {
            let n = self.nblocks(smgr, src, fork)?;
            if n > 0 && fork != Fork::Main && !smgr.exists(&dst, fork) {
                smgr.create(&dst, fork)?;
            }
            for blk in 0..n {
                self.get(smgr, checksums, src, fork, blk, &mut buf)?;
                self.extend(smgr, dst, fork, |p| p.copy_from_slice(&buf[..]))?;
            }
        }
        Ok(())
    }

    /// Whether block `blk` is in the pool (modified since the last
    /// checkpoint): a "dirty buffer" for hints that don't dirty one.
    pub fn is_cached(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        let tag = (rel, fork, blk);
        match rel.backend {
            Some(b) => self.local.get(&b).is_some_and(|l| l.is_cached(&tag)),
            None => self.pages.contains_key(&tag),
        }
    }

    /// Our in-memory copy of a block, if any.
    fn cached(&self, tag: &Tag) -> Option<&Page> {
        match tag.0.backend {
            Some(b) => self.local.get(&b)?.lookup(tag),
            None => self.pages.get(tag),
        }
    }

    /// `NLocBuffer` of session `backend` (0 until its local buffers are
    /// made), after setting its `num_temp_buffers` to `temp_buffers` if
    /// they aren't made yet.
    pub fn local_buffers(&mut self, backend: u32, temp_buffers: i32) -> i32 {
        let lb = self.local.entry(backend).or_default();
        lb.set_size(temp_buffers.max(1) as usize);
        lb.nloc_buffer() as i32
    }

    /// `AtProcExit_LocalBuffers`: the session is gone, and with it its
    /// temporary relations.
    pub fn drop_local(&mut self, backend: u32) {
        self.local.remove(&backend);
    }

    /// Temporary-relation I/O since startup.
    pub fn local_counters(&self) -> LocalCounters {
        self.local_counters
    }

    /// Cut one fork to `n` blocks now (`smgrtruncate` after
    /// `DropRelationBuffers` of the blocks from `n` on).
    pub fn truncate_to(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        n: u32,
    ) -> Result<()> {
        let old = self.nblocks(smgr, rel, fork)?;
        if n >= old {
            return Ok(());
        }
        if let Some(l) = rel.backend.and_then(|b| self.local.get_mut(&b)) {
            l.drop_rel(rel, Some((fork, n)));
        }
        self.pages
            .retain(|t, _| !(t.0 == rel && t.1 == fork && t.2 >= n));
        self.touched
            .retain(|t, _| !(t.0 == rel && t.1 == fork && t.2 >= n));
        self.nblocks.insert((rel, fork), n);
        if smgr.exists(&rel, fork) && smgr.nblocks(&rel, fork)? > n {
            smgr.truncate(&rel, fork, n)?;
        }
        Ok(())
    }

    /// Drop a relation's pages without writing them (`DropRelationBuffers`).
    pub fn forget(&mut self, rel: RelFileLocator) {
        if let Some(l) = rel.backend.and_then(|b| self.local.get_mut(&b)) {
            l.drop_rel(rel, None);
        }
        self.pages.retain(|t, _| t.0 != rel);
        self.nblocks.retain(|t, _| t.0 != rel);
        self.touched.retain(|t, _| t.0 != rel);
        self.logged.remove(&rel);
    }

    /// Empty a relation now, not at commit (`RelationTruncate` to 0 blocks
    /// of every fork; heap_truncate's non-transactional truncation).
    pub fn truncate(&mut self, smgr: &Smgr, rel: RelFileLocator) -> Result<()> {
        self.forget(rel);
        for fork in [Fork::Main, Fork::Fsm, Fork::Vm] {
            smgr.truncate(&rel, fork, 0)?;
        }
        Ok(())
    }

    /// Drop a database's pages (`DropDatabaseBuffers`).
    pub fn forget_db(&mut self, db: crate::Db) {
        let ours = |r: &RelFileLocator| r.db == db.oid && r.spc == db.tablespace;
        self.pages.retain(|t, _| !ours(&t.0));
        self.nblocks.retain(|t, _| !ours(&t.0));
        self.touched.retain(|t, _| !ours(&t.0));
        self.logged.retain(|r, _| !ours(r));
        for l in self.local.values_mut() {
            l.retain(|r| !ours(r));
        }
    }

    /// Give database `dst` copies of `src`'s modified pages: what a file
    /// copy would see had the pages been flushed first (createdb's
    /// checkpoint), without writing them early.
    pub fn copy_db(&mut self, src: crate::Db, dst: crate::Db) {
        let map = |r: RelFileLocator| {
            (r.db == src.oid && r.spc == src.tablespace).then_some(RelFileLocator {
                spc: dst.tablespace,
                db: dst.oid,
                ..r
            })
        };
        let pages: Vec<_> = (self.pages.iter())
            .filter_map(|(t, p)| Some(((map(t.0)?, t.1, t.2), p.clone())))
            .collect();
        let sizes: Vec<_> = (self.nblocks.iter())
            .filter_map(|(t, &n)| Some(((map(t.0)?, t.1), n)))
            .collect();
        self.pages.extend(pages);
        self.nblocks.extend(sizes);
    }
}

impl Buffers {
    pub fn new(smgr: Smgr, control: &crate::ControlFile) -> Buffers {
        Buffers {
            inner: Mutex::new(Pool {
                checksums: control.data_checksum_version > 0,
                ..Default::default()
            }),
            wal: Default::default(),
            smgr,
            control: control.raw.clone(),
            shut_down: control.state == crate::control::DbState::Shutdowned,
            wal_settings: Default::default(),
        }
    }

    /// The block I/O counts and the WAL's (zeros if it isn't open).
    pub fn io_counters(&self) -> (IoCounters, xlog::WalStats) {
        let io = {
            let p = self.lock();
            IoCounters {
                local: p.local_counters,
                ..p.counters
            }
        };
        let wal = (self.wal.lock().unwrap_or_else(|e| e.into_inner()).as_ref()).map(|w| w.stats);
        (io, wal.unwrap_or_default())
    }

    pub fn lock(&self) -> PoolGuard<'_> {
        PoolGuard {
            pool: self.inner.lock().unwrap_or_else(|e| e.into_inner()),
            b: self,
        }
    }

    /// Run `f` on the WAL, opening it on first use (the folder must have
    /// been shut down cleanly: see [`crate::Cluster::startup`]). `begin`: we are
    /// about to write, so mark `pg_control` "in production" first, which
    /// makes a crash visible to stock (it then replays our WAL).
    pub fn with_wal<R>(
        &self,
        begin: bool,
        f: impl FnOnce(&mut Wal, &Smgr) -> Result<R>,
    ) -> Result<R> {
        let mut g = self.wal.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            if !self.shut_down {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "database system was not shut down cleanly; it needs crash recovery first"
                ));
            }
            let mut w = Wal::open(&self.smgr, &self.control)?;
            w.settings = self.wal_settings;
            *g = Some(w);
        }
        let w = g.as_mut().unwrap();
        if begin && !w.writing {
            w.set_state(&self.smgr, xlog::DB_IN_PRODUCTION)?;
            w.writing = true;
        }
        f(w, &self.smgr)
    }

    /// [`crate::Cluster::take_checkpoint_request`].
    pub fn take_checkpoint_request(&self) -> bool {
        let mut g = self.wal.lock().unwrap_or_else(|e| e.into_inner());
        g.as_mut()
            .is_some_and(|w| std::mem::take(&mut w.checkpoint_wanted))
    }

    /// Whether the WAL was opened (something was written).
    pub fn wal_open(&self) -> bool {
        self.wal.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// `XLogInsert` of a record whose blocks are pages in `pool` (all
    /// changed already, as in stock's critical sections); stamps their
    /// `pd_lsn` with the record's end. Nothing is logged (0 comes back) for
    /// relations that need no WAL.
    pub fn log(&self, pool: &mut Pool, rec: &Record) -> Result<Lsn> {
        for b in &rec.blocks {
            if !pool.needs_wal(&self.smgr, b.rel, b.fork) {
                return Ok(0);
            }
        }
        let pages: Vec<&[u8]> = (rec.blocks.iter())
            .map(|b| &pool.pages[&(b.rel, b.fork, b.blk)][..])
            .collect();
        let lsn = self.with_wal(true, |w, smgr| {
            let bytes = xlog::assemble(rec, &pages, w.redo);
            w.insert(smgr, bytes)
        })?;
        for b in &rec.blocks {
            if b.flags & xlog::REGBUF_NO_CHANGE != 0 {
                continue;
            }
            let tag = (b.rel, b.fork, b.blk);
            let p = pool.pages.get_mut(&tag).unwrap();
            if !page::is_new(&p[..]) {
                xlog::set_page_lsn(&mut p[..], lsn);
            }
            let logged = p.clone();
            pool.touched.insert(tag, Some(logged));
        }
        Ok(lsn)
    }

    /// Log the pages changed under the guard being dropped that no record
    /// covered, as `XLOG_FPI` images (`log_newpages`). New blocks that
    /// stayed all zeros need nothing (replay extends the file).
    fn log_touched(&self, pool: &mut Pool) -> Result<()> {
        if pool.touched.is_empty() {
            return Ok(());
        }
        let touched = std::mem::take(&mut pool.touched);
        let mut tags: Vec<Tag> = Vec::new();
        for (tag, before) in touched {
            let Some(p) = pool.pages.get(&tag) else {
                continue;
            };
            let changed = match before {
                Some(b) => b[..] != p[..],
                None => !page::is_new(&p[..]),
            };
            if changed && pool.needs_wal(&self.smgr, tag.0, tag.1) {
                tags.push(tag);
            }
        }
        tags.sort_by_key(|t| (t.0.spc, t.0.db, t.0.rel, t.1 as u8, t.2));
        for chunk in tags.chunk_by(|a, b| (a.0, a.1) == (b.0, b.1)) {
            for batch in chunk.chunks(xlog::MAX_BLOCKS - 1) {
                let mut rec = Record::new(xlog::RM_XLOG_ID, xlog::XLOG_FPI, 0);
                for (i, t) in batch.iter().enumerate() {
                    let p = &pool.pages[t];
                    // log_newpage's page_std: safe to leave out the hole
                    // only if it holds nothing.
                    let std = xlog::page_hole(&p[..]).is_some_and(|(lo, up)| {
                        pool.std_pages.contains(&t.0) || p[lo..up].iter().all(|&b| b == 0)
                    });
                    let flags =
                        xlog::REGBUF_FORCE_IMAGE | if std { xlog::REGBUF_STANDARD } else { 0 };
                    rec.block(i as u8, t.0, t.1, t.2, flags);
                }
                self.log(pool, &rec)?;
            }
        }
        pool.touched.clear();
        pool.std_pages.clear();
        Ok(())
    }

    /// Copy a block into `buf` for reading: our modified copy if we have one
    /// (returns `true`), else the disk block. A temporary relation's block
    /// is read into a local buffer (checked as it's read).
    pub fn read(
        &self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<bool> {
        Ok(self.read_pinned(smgr, rel, fork, blk, buf, false)?.0)
    }

    /// [`Self::read`]; `pin`: a temporary relation's block stays pinned
    /// in its local buffer until [`Self::unpin`] (a scan's current page).
    pub fn read_pinned(
        &self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        buf: &mut [u8; BLCKSZ],
        pin: bool,
    ) -> Result<(bool, Option<LocalPin>)> {
        let mut pool = self.lock();
        if let Some(b) = rel.backend {
            let pool = &mut *pool;
            let lb = pool.local.entry(b).or_default();
            let tag = (rel, fork, blk);
            let (hit, slot) = lb.read(
                smgr,
                pool.checksums,
                &mut pool.local_counters,
                tag,
                buf,
                pin,
            )?;
            return Ok((hit, slot.map(|slot| LocalPin { tag, slot })));
        }
        Ok((Self::read_shared(&pool, smgr, rel, fork, blk, buf)?, None))
    }

    /// Let go of a pin [`Self::read_pinned`] gave.
    pub fn unpin(&self, pin: LocalPin) {
        let mut pool = self.lock();
        if let Some(l) = pool.local.get_mut(&pin.tag.0.backend.unwrap_or_default()) {
            l.unpin(pin.slot, pin.tag);
        }
    }

    fn read_shared(
        pool: &Pool,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<bool> {
        if let Some(p) = pool.pages.get(&(rel, fork, blk)) {
            buf.copy_from_slice(&p[..]);
            return Ok(true);
        }
        smgr.read_block(&rel, fork, blk, buf)?;
        Ok(false)
    }

    /// Write every modified page (checksum set first) and fsync the files,
    /// then forget them (`CheckPointBuffers`). Local buffers (temporary
    /// relations) are left alone.
    pub fn flush(&self, smgr: &Smgr, checksums: bool) -> Result<()> {
        let mut pool = self.lock();
        // WAL before data.
        if self.wal_open() {
            self.with_wal(false, |w, smgr| w.flush(smgr))?;
        }
        let mut tags: Vec<Tag> = pool.pages.keys().copied().collect();
        tags.sort_by_key(|t| (t.0.rel, t.1 as u8, t.2));
        for t in &tags {
            let p = pool.pages.get_mut(t).unwrap();
            if checksums && !page::is_new(&p[..]) {
                page::set_checksum(&mut p[..], t.2);
            }
            smgr.write_block(&t.0, t.1, t.2, p)?;
        }
        pool.counters.writes += tags.len() as u64;
        tags.dedup_by_key(|t| (t.0, t.1));
        for t in &tags {
            smgr.sync_rel(&t.0, t.1)?;
        }
        pool.counters.fsyncs += tags.len() as u64;
        pool.pages.clear();
        pool.nblocks.retain(|t, _| t.0.backend.is_some());
        Ok(())
    }
}
