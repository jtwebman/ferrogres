//! The shared buffer pool (src/backend/storage/buffer/buf_init.c,
//! bufmgr.c, freelist.c): `shared_buffers` frames of `BLCKSZ` bytes, each
//! with a descriptor (tag, dirty, usage count), and a mapping table from
//! block to frame. Every block read or changed goes through a frame; a
//! block not in the pool takes a free frame or the clock sweep's victim
//! (the first frame whose usage count has run down to 0), written out
//! first if dirty, WAL flushed up to its page LSN before (`FlushBuffer`'s
//! `XLogFlush`). A checkpoint writes every dirty frame and fsyncs every
//! file written since the last one ([`Buffers::flush`], `BufferSync`).
//!
//! WAL: every change to a page of a WAL-logged relation is logged before
//! the pool lock is let go. Code with its own record (heap, btree) calls
//! [`Buffers::log`], which takes full-page images as stock decides them and
//! stamps `pd_lsn`. Any other page changed under a [`PoolGuard`] is logged
//! when the guard drops, as `XLOG_FPI` images (`log_newpages`: up to 32
//! blocks per record), which stock replays whatever the access method.
//! Pages changed under the current guard are pinned (never a victim)
//! until then.
//!
//! Temporary relations' pages are the owning session's local buffers
//! ([`crate::localbuf`]), never logged nor checkpointed.
//!
//! ponytail: one global lock (pool and mapping table), and readers copy
//! the page out under it, so a frame needs no refcount or content lock
//! beyond the guard's pins; per-buffer content locks and a partitioned
//! mapping lock are P2-1b, a background writer P2-1c, ring buffers for
//! bulk scans (`BAS_BULKREAD`) later. Callers only see
//! `with_lock`/`read`/`flush`.

use crate::localbuf::{LocalBuffers, LocalCounters};
use crate::xlog::{self, Lsn, Record, Wal};
use crate::{BLCKSZ, Fork, RelFileLocator, Result, Smgr, page};
use errors::{error, sqlstate};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

pub type Page = Box<[u8; BLCKSZ]>;

/// `shared_buffers`' default, 128MB.
pub const DEFAULT_NBUFFERS: usize = 16384;

/// `BM_MAX_USAGE_COUNT`.
const MAX_USAGE: u8 = 5;

/// A pinned local buffer (`Buffer` < 0), from [`Buffers::read_pinned`].
#[derive(Clone, Copy, Debug)]
pub struct LocalPin {
    tag: Tag,
    slot: usize,
}
pub(crate) type Tag = (RelFileLocator, Fork, u32);

type SharedWal = Arc<Mutex<Option<Wal>>>;

pub struct Buffers {
    inner: Mutex<Pool>,
    /// The WAL, opened on first use. Lock order: pool, transaction state,
    /// WAL. The pool holds it too, to flush before writing a victim.
    wal: SharedWal,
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

/// `BufferDesc`: what a frame holds (`None`: free) and its state.
#[derive(Clone, Copy, Default)]
struct Desc {
    tag: Option<Tag>,
    dirty: bool,
    usage: u8,
}

/// The frames and their mapping table. In a `RefCell` inside the locked
/// [`Pool`], so a read through `&Pool` keeps the page it read in.
struct Frames {
    descs: Vec<Desc>,
    /// `BufferBlocks`: frame `i` is `blocks[i * BLCKSZ..][..BLCKSZ]`.
    /// Zeroed lazily by the OS, so untouched frames cost no memory.
    blocks: Vec<u8>,
    /// Frames past `NBuffers`, made while every frame is pinned (an index
    /// build changes all its pages under one guard) and gone when the
    /// guard drops ([`Frames::shrink`]).
    // ponytail: stock's builds bypass shared buffers (bulk_write.c);
    // until ours do, a build bigger than the pool holds it all in memory.
    extra: Vec<Page>,
    /// The buffer mapping table (buf_table.c).
    map: HashMap<Tag, usize>,
    /// Frames holding nothing (freelist.c's free list).
    free: Vec<usize>,
    /// The clock hand (`nextVictimBuffer`).
    next_victim: usize,
    /// Fork files written since the last checkpoint, which fsyncs them
    /// (md.c `register_dirty_segment`).
    unsynced: HashSet<(RelFileLocator, Fork)>,
    wal: SharedWal,
    checksums: bool,
    counters: IoCounters,
}

/// The locked pool: the frames, plus the size of each fork including
/// blocks not yet written.
pub struct Pool {
    frames: RefCell<Frames>,
    nblocks: HashMap<(RelFileLocator, Fork), u32>,
    /// Pages handed out for change under the current guard, with their
    /// content as of then or as last logged (`None`: a new block).
    touched: HashMap<Tag, Option<Page>>,
    /// `RelationNeedsWAL` by relation: not temp, no init fork (unlogged).
    logged: HashMap<RelFileLocator, bool>,
    /// Relations whose touched pages are logged as standard pages, holes
    /// left out whatever they hold (`log_newpage_range`'s `page_std`).
    std_pages: HashSet<RelFileLocator>,
    /// Each session's local buffers, by proc number.
    local: HashMap<u32, LocalBuffers>,
    local_counters: LocalCounters,
    /// Extending under a `BulkInsertState` (BAS_BULKWRITE), for the
    /// extends' I/O context.
    pub(crate) bulk: bool,
    /// `DataChecksumsEnabled`, for local pages written on eviction.
    checksums: bool,
}

/// Relation block I/O done by the pool.
#[derive(Clone, Copy, Default, Debug)]
pub struct IoCounters {
    pub extends: u64,
    /// Written by checkpoints.
    pub writes: u64,
    pub fsyncs: u64,
    /// Frames reused for another block, and of those the dirty ones
    /// written first (by the backend that needed the frame).
    pub evictions: u64,
    pub evict_writes: u64,
    /// Temporary relations' (local buffers).
    pub local: LocalCounters,
    /// Shared I/O done under a buffer access strategy, by pg_stat_io
    /// context (bulkread 0, bulkwrite 1, vacuum 4; the others unused).
    pub ctx: [CtxIo; 5],
}

/// One I/O context's counts (`PgStat_BktypeIO` of a strategy context).
#[derive(Clone, Copy, Default, Debug)]
pub struct CtxIo {
    pub hits: u64,
    pub reads: u64,
    pub extends: u64,
    pub reuses: u64,
    pub evictions: u64,
    pub writes: u64,
}

/// `pg_stat_io` context of a vacuum ring and of a bulk write.
pub const CTX_BULKWRITE: usize = 1;
pub const CTX_VACUUM: usize = 4;

/// `BufferAccessStrategy` of the running operation (freelist.c
/// `GetAccessStrategy`): a ring of frames its blocks cycle through.
struct Ring {
    ctx: usize,
    slots: Vec<Option<usize>>,
    cur: usize,
}

thread_local! {
    // ponytail: per connection thread (a connection runs on one), not
    // passed down every read call; one strategy at a time.
    static RING: RefCell<Option<Ring>> = const { RefCell::new(None) };
}

/// Ends the strategy [`vacuum_ring`] began.
pub struct RingGuard;

impl Drop for RingGuard {
    fn drop(&mut self) {
        RING.with(|r| *r.borrow_mut() = None);
    }
}

/// `GetAccessStrategy(BAS_VACUUM)` for this thread's operation:
/// `limit_kb` is BUFFER_USAGE_LIMIT, or the `vacuum_buffer_usage_limit`
/// GUC when not given (< 0); 0 means no ring.
// matches src/backend/storage/buffer/freelist.c GetAccessStrategyWithSize
pub fn vacuum_ring(limit_kb: i32, nbuffers: usize) -> Option<RingGuard> {
    if limit_kb <= 0 {
        return None;
    }
    let n = (limit_kb as usize * 1024 / BLCKSZ).clamp(1, (nbuffers / 8).max(1));
    RING.with(|r| {
        *r.borrow_mut() = Some(Ring {
            ctx: CTX_VACUUM,
            slots: vec![None; n],
            cur: 0,
        })
    });
    Some(RingGuard)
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

    /// Write out and drop the blocks of `rel` (one fork, or all) just
    /// built through the pool, as stock's `smgr_bulk_write` puts them in
    /// the file without shared buffers: they count no extends and the next
    /// read of them is a read, not a hit.
    // matches src/backend/storage/smgr/bulk_write.c smgr_bulk_flush
    pub fn bulk_flush(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Option<Fork>,
    ) -> Result<()> {
        self.log_touched()?;
        let f = self.pool.frames.get_mut();
        let mut dirty: Vec<(u8, u32, usize)> = (0..f.descs.len())
            .filter_map(|i| match f.descs[i].tag {
                Some((r, fk, b))
                    if r == rel && fork.is_none_or(|x| x == fk) && f.descs[i].dirty =>
                {
                    Some((fk as u8, b, i))
                }
                _ => None,
            })
            .collect();
        dirty.sort();
        for &(_, _, i) in &dirty {
            f.write_buffer(smgr, i)?;
        }
        f.counters.extends = f.counters.extends.saturating_sub(dirty.len() as u64);
        self.pool
            .drop_where(|t| t.0 == rel && fork.is_none_or(|x| x == t.1));
        Ok(())
    }

    /// Give `dst` copies of all of `src`'s blocks (`RelationCopyStorage`;
    /// ALTER TABLE SET TABLESPACE), logged as images 31 blocks at a time
    /// as the guard would, so a relation bigger than the pool fits.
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
                if (blk + 1) % (xlog::MAX_BLOCKS as u32 - 1) == 0 {
                    self.log_touched()?;
                }
            }
            self.log_touched()?;
            self.bulk_flush(smgr, dst, Some(fork))?;
        }
        Ok(())
    }
}

impl Drop for PoolGuard<'_> {
    fn drop(&mut self) {
        // A failed WAL write sticks in `Wal` and fails the next flush
        // (commit); nothing else can go wrong here.
        let _ = self.b.log_touched(&mut self.pool);
        let f = self.pool.frames.get_mut();
        if f.descs.len() > f.nbuffers() {
            // A failed write leaves the frame for the next guard.
            let _ = f.shrink(&self.b.smgr);
        }
    }
}

fn copy_page(p: &[u8; BLCKSZ]) -> Page {
    Box::new(*p)
}

fn invalid_page(rel: &RelFileLocator, fork: Fork, blk: u32) -> errors::PgError {
    error!(
        sqlstate::DATA_CORRUPTED,
        "invalid page in block %u of relation \"%s\"",
        blk,
        rel.path(fork)
    )
}

impl Frames {
    fn new(n: usize, wal: SharedWal, checksums: bool) -> Frames {
        let n = n.max(16);
        Frames {
            descs: vec![Desc::default(); n],
            blocks: vec![0; n * BLCKSZ],
            extra: Vec::new(),
            map: HashMap::with_capacity(n),
            free: (0..n).rev().collect(),
            next_victim: 0,
            unsynced: HashSet::new(),
            wal,
            checksums,
            counters: IoCounters::default(),
        }
    }

    /// `NBuffers`.
    fn nbuffers(&self) -> usize {
        self.blocks.len() / BLCKSZ
    }

    fn frame(&self, i: usize) -> &[u8; BLCKSZ] {
        match i.checked_sub(self.nbuffers()) {
            Some(x) => &self.extra[x],
            None => self.blocks[i * BLCKSZ..][..BLCKSZ].try_into().unwrap(),
        }
    }

    fn frame_mut(&mut self, i: usize) -> &mut [u8; BLCKSZ] {
        match i.checked_sub(self.nbuffers()) {
            Some(x) => &mut self.extra[x],
            None => (&mut self.blocks[i * BLCKSZ..][..BLCKSZ])
                .try_into()
                .unwrap(),
        }
    }

    /// Write out and drop the overflow frames, none pinned now.
    fn shrink(&mut self, smgr: &Smgr) -> Result<()> {
        while self.descs.len() > self.nbuffers() {
            let i = self.descs.len() - 1;
            if self.descs[i].dirty {
                self.write_buffer(smgr, i)?;
                self.counters.evict_writes += 1;
            }
            if let Some(t) = self.descs[i].tag {
                self.map.remove(&t);
                self.counters.evictions += 1;
            }
            self.descs.pop();
            self.extra.pop();
        }
        let n = self.descs.len();
        self.free.retain(|&i| i < n);
        self.next_victim %= n;
        Ok(())
    }

    /// `FlushBuffer`: WAL up to the page's LSN first, then the page with
    /// its checksum set; the frame is clean after.
    fn write_buffer(&mut self, smgr: &Smgr, i: usize) -> Result<()> {
        let (rel, fork, blk) = self.descs[i].tag.expect("a dirty frame holds a block");
        let lsn = xlog::page_lsn(&self.frame(i)[..]);
        if let Some(w) = self.wal.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            w.flush_to(smgr, lsn)?;
        }
        let checksums = self.checksums;
        let p = self.frame_mut(i);
        if checksums && !page::is_new(&p[..]) {
            page::set_checksum(&mut p[..], blk);
        }
        smgr.write_block(&rel, fork, blk, p)?;
        self.descs[i].dirty = false;
        self.unsynced.insert((rel, fork));
        Ok(())
    }

    /// `StrategyGetBuffer` + `InvalidateVictimBuffer`: a free frame, else
    /// the clock sweep's first frame with no usage left, written out if
    /// dirty and forgotten. `pinned`: pages changed under the current
    /// guard, which stay.
    // matches src/backend/storage/buffer/freelist.c StrategyGetBuffer
    fn victim(&mut self, smgr: &Smgr, pinned: &HashMap<Tag, Option<Page>>) -> Result<usize> {
        // GetBufferFromRing: the next ring slot's frame, if nothing else
        // is using it (usage count 1 at most), is reused.
        let ring = RING.with(|r| {
            r.borrow_mut().as_mut().map(|r| {
                r.cur = (r.cur + 1) % r.slots.len();
                (r.ctx, r.cur, r.slots[r.cur])
            })
        });
        let Some((ctx, slot, cand)) = ring else {
            let (i, ev) = self.victim_raw(smgr, pinned)?;
            self.counters.evictions += ev.is_some() as u64;
            self.counters.evict_writes += (ev == Some(true)) as u64;
            return Ok(i);
        };
        if let Some(b) = cand
            && b < self.nbuffers()
            && self.descs[b].usage <= 1
            && let Some(t) = self.descs[b].tag
            && !pinned.contains_key(&t)
        {
            if self.descs[b].dirty {
                self.write_buffer(smgr, b)?;
                self.counters.ctx[ctx].writes += 1;
            }
            self.counters.ctx[ctx].reuses += 1;
            self.map.remove(&t);
            self.descs[b].tag = None;
            return Ok(b);
        }
        let (i, ev) = self.victim_raw(smgr, pinned)?;
        let c = &mut self.counters.ctx[ctx];
        c.evictions += ev.is_some() as u64;
        c.writes += (ev == Some(true)) as u64;
        RING.with(|r| {
            if let Some(r) = r.borrow_mut().as_mut() {
                r.slots[slot] = Some(i);
            }
        });
        Ok(i)
    }

    /// The clock sweep's victim: its frame and, if it held a block,
    /// whether it was written out first.
    fn victim_raw(
        &mut self,
        smgr: &Smgr,
        pinned: &HashMap<Tag, Option<Page>>,
    ) -> Result<(usize, Option<bool>)> {
        if let Some(i) = self.free.pop() {
            return Ok((i, None));
        }
        let n = self.descs.len();
        // Every pinned page is in a frame of its own: all pinned, where
        // stock fails with "no unpinned buffers available", we grow.
        if pinned.len() >= n {
            self.extra.push(Box::new([0; BLCKSZ]));
            self.descs.push(Desc::default());
            return Ok((n, None));
        }
        let i = loop {
            let i = self.next_victim;
            self.next_victim = (i + 1) % n;
            let d = &mut self.descs[i];
            if d.tag.is_some_and(|t| pinned.contains_key(&t)) {
                continue;
            }
            if d.usage == 0 {
                break i;
            }
            d.usage -= 1;
        };
        let dirty = self.descs[i].dirty;
        if dirty {
            self.write_buffer(smgr, i)?;
        }
        if let Some(t) = self.descs[i].tag.take() {
            self.map.remove(&t);
        }
        Ok((i, Some(dirty)))
    }

    /// Put `tag` in frame `i` (from [`Self::victim`]).
    fn install(&mut self, i: usize, tag: Tag, dirty: bool) {
        self.descs[i] = Desc {
            tag: Some(tag),
            dirty,
            usage: 1,
        };
        self.map.insert(tag, i);
    }

    /// `ReadBuffer` of a shared block: its frame (read in if need be,
    /// usage counted) and whether it was a hit. `None` if the disk page
    /// fails the check a scan makes: then it isn't kept, and `buf` gets it.
    fn read_in(
        &mut self,
        smgr: &Smgr,
        tag: Tag,
        pinned: &HashMap<Tag, Option<Page>>,
        buf: Option<&mut [u8; BLCKSZ]>,
    ) -> Result<(Option<usize>, bool)> {
        let ring = RING.with(|r| r.borrow().as_ref().map(|r| r.ctx));
        if let Some(&i) = self.map.get(&tag) {
            let d = &mut self.descs[i];
            // PinBuffer: a strategy only starts a usage count
            d.usage = match ring {
                Some(_) => d.usage.max(1),
                None => (d.usage + 1).min(MAX_USAGE),
            };
            if let Some(c) = ring {
                self.counters.ctx[c].hits += 1;
            }
            return Ok((Some(i), true));
        }
        let i = self.victim(smgr, pinned)?;
        if let Some(c) = ring {
            self.counters.ctx[c].reads += 1;
        }
        let (rel, fork, blk) = tag;
        if let Err(e) = smgr.read_block(&rel, fork, blk, self.frame_mut(i)) {
            self.free.push(i);
            return Err(e);
        }
        if page::verify(&self.frame(i)[..], blk, self.checksums).is_err() {
            if let Some(b) = buf {
                b.copy_from_slice(&self.frame(i)[..]);
            }
            self.free.push(i);
            return Ok((None, false));
        }
        self.install(i, tag, false);
        Ok((Some(i), false))
    }

    /// Forget the frames of blocks `drop` picks, unwritten
    /// (`DropRelationBuffers`).
    fn drop_where(&mut self, drop: impl Fn(&Tag) -> bool) {
        let (descs, free) = (&mut self.descs, &mut self.free);
        self.map.retain(|t, &mut i| {
            if !drop(t) {
                return true;
            }
            descs[i] = Desc::default();
            free.push(i);
            false
        });
    }
}

impl Pool {
    fn with_size(n: usize, wal: SharedWal, checksums: bool) -> Pool {
        Pool {
            frames: RefCell::new(Frames::new(n, wal, checksums)),
            nblocks: HashMap::new(),
            touched: HashMap::new(),
            logged: HashMap::new(),
            std_pages: HashSet::new(),
            local: HashMap::new(),
            local_counters: LocalCounters::default(),
            bulk: false,
            checksums,
        }
    }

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
        _checksums: bool,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Result<&mut [u8; BLCKSZ]> {
        let tag = (rel, fork, blk);
        if let Some(b) = rel.backend {
            let lb = self.local.entry(b).or_default();
            return lb.page(smgr, self.checksums, &mut self.local_counters, tag);
        }
        let f = self.frames.get_mut();
        let Some(i) = f.read_in(smgr, tag, &self.touched, None)?.0 else {
            return Err(invalid_page(&rel, fork, blk));
        };
        f.descs[i].dirty = true;
        (self.touched)
            .entry(tag)
            .or_insert_with(|| Some(copy_page(f.frame(i))));
        Ok(self.frames.get_mut().frame_mut(i))
    }

    /// The frame holding a shared block, if it's in the pool.
    fn frame_of(&mut self, tag: &Tag) -> Option<&mut [u8; BLCKSZ]> {
        let f = self.frames.get_mut();
        let i = *f.map.get(tag)?;
        Some(f.frame_mut(i))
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
        let f = self.frames.borrow();
        let p = f.map.get(&tag).map(|&i| f.frame(i));
        match (self.touched.get(&tag), p) {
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

    /// Copy a block into `buf` (`ReadBuffer` + share lock; the block stays
    /// in the pool). A disk block is checked like a scan checks it.
    pub fn get(
        &self,
        smgr: &Smgr,
        checksums: bool,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<()> {
        let tag = (rel, fork, blk);
        if let Some(b) = rel.backend {
            if let Some(p) = self.local.get(&b).and_then(|l| l.lookup(&tag)) {
                buf.copy_from_slice(&p[..]);
                return Ok(());
            }
            smgr.read_block(&rel, fork, blk, buf)?;
            return match page::verify(&buf[..], blk, checksums) {
                Ok(()) => Ok(()),
                Err(_) => Err(invalid_page(&rel, fork, blk)),
            };
        }
        let mut f = self.frames.borrow_mut();
        match f.read_in(smgr, tag, &self.touched, None)?.0 {
            Some(i) => {
                buf.copy_from_slice(&f.frame(i)[..]);
                Ok(())
            }
            None => Err(invalid_page(&rel, fork, blk)),
        }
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
        let tag = (rel, fork, blk);
        if let Some(b) = rel.backend {
            let lb = self.local.entry(b).or_default();
            let p = lb.extend(smgr, self.checksums, &mut self.local_counters, tag)?;
            init(&mut p[..]);
            self.nblocks.insert((rel, fork), blk + 1);
            return Ok((blk, p));
        }
        let f = self.frames.get_mut();
        let i = match f.map.get(&tag) {
            Some(&i) => i,
            None => {
                let i = f.victim(smgr, &self.touched)?;
                f.install(i, tag, true);
                i
            }
        };
        f.descs[i].dirty = true;
        if self.bulk {
            f.counters.ctx[CTX_BULKWRITE].extends += 1;
        } else {
            f.counters.extends += 1;
        }
        self.nblocks.insert((rel, fork), blk + 1);
        self.touched.insert(tag, None);
        let p = self.frames.get_mut().frame_mut(i);
        p.fill(0);
        init(&mut p[..]);
        Ok((blk, p))
    }

    /// Whether block `blk` is in the pool (a buffer hit).
    pub fn is_cached(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        let tag = (rel, fork, blk);
        match rel.backend {
            Some(b) => self.local.get(&b).is_some_and(|l| l.is_cached(&tag)),
            None => self.frames.borrow().map.contains_key(&tag),
        }
    }

    /// Whether block `blk` is in the pool and dirty: for hints that don't
    /// dirty a clean buffer. (A temporary relation's: in its local
    /// buffers.)
    pub fn is_dirty(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        if rel.backend.is_some() {
            return self.is_cached(rel, fork, blk);
        }
        let f = self.frames.borrow();
        (f.map.get(&(rel, fork, blk))).is_some_and(|&i| f.descs[i].dirty)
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

    /// Forget the shared blocks `drop` picks, unwritten.
    fn drop_where(&mut self, drop: impl Fn(&Tag) -> bool) {
        self.frames.get_mut().drop_where(&drop);
        self.touched.retain(|t, _| !drop(t));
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
        self.drop_where(|t| t.0 == rel && t.1 == fork && t.2 >= n);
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
        self.drop_where(|t| t.0 == rel);
        self.nblocks.retain(|t, _| t.0 != rel);
        self.frames.get_mut().unsynced.retain(|t| t.0 != rel);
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

    /// Write `db`'s dirty pages (`FlushDatabaseBuffers`), so a copy of
    /// its files sees them (CREATE DATABASE's file copy).
    pub fn flush_db(&mut self, smgr: &Smgr, db: crate::Db) -> Result<()> {
        let f = self.frames.get_mut();
        let dirty: Vec<usize> = (0..f.descs.len())
            .filter(|&i| {
                let d = &f.descs[i];
                d.dirty
                    && d.tag
                        .is_some_and(|t| t.0.db == db.oid && t.0.spc == db.tablespace)
            })
            .collect();
        for i in dirty {
            f.write_buffer(smgr, i)?;
            f.counters.writes += 1;
        }
        Ok(())
    }

    /// Write every dirty page and fsync every file written since the last
    /// checkpoint (`BufferSync` + `ProcessSyncRequests`); the WAL must be
    /// flushed already.
    pub(crate) fn write_dirty(&mut self, smgr: &Smgr) -> Result<()> {
        let f = self.frames.get_mut();
        let mut dirty: Vec<(Tag, usize)> = (f.descs.iter().enumerate())
            .filter(|(_, d)| d.dirty)
            .map(|(i, d)| (d.tag.unwrap(), i))
            .collect();
        dirty.sort_by_key(|(t, _)| (t.0.rel, t.1 as u8, t.2));
        for &(_, i) in &dirty {
            f.write_buffer(smgr, i)?;
        }
        f.counters.writes += dirty.len() as u64;
        let mut files: Vec<_> = std::mem::take(&mut f.unsynced).into_iter().collect();
        files.sort_by_key(|t| (t.0.rel, t.1 as u8));
        for t in &files {
            smgr.sync_rel(&t.0, t.1)?;
        }
        f.counters.fsyncs += files.len() as u64;
        // Every block is on disk now: smgr knows the sizes.
        self.nblocks.retain(|t, _| t.0.backend.is_some());
        Ok(())
    }

    /// Crash recovery's pool (xlogutils.c): `n` frames and no WAL behind
    /// them, so a victim is written at once (what it replays is on disk).
    pub(crate) fn for_redo(n: usize, checksums: bool) -> Pool {
        Pool::with_size(n, SharedWal::default(), checksums)
    }

    /// `XLogReadBufferExtended` (recovery only): the frame of block `blk`,
    /// pinned until [`Self::redo_unpin`]. `zero` (`RBM_ZERO_AND_LOCK`):
    /// zeroed and dirty; else read in. A block past the end comes back
    /// only if `zero` or `extend` (`RBM_ZERO_ON_ERROR`): the fork grows to
    /// it with zeroed, dirty pages. `None`: past the end, else (`Err`) a
    /// disk page failing its check.
    pub(crate) fn redo_buffer(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        zero: bool,
        extend: bool,
    ) -> Result<Option<usize>> {
        let n = self.nblocks(smgr, rel, fork)?;
        let f = self.frames.get_mut();
        let i = if blk >= n || zero {
            if blk >= n && !zero && !extend {
                return Ok(None);
            }
            let mut i = 0;
            for b in n.min(blk)..=blk {
                let tag = (rel, fork, b);
                i = match f.map.get(&tag) {
                    Some(&i) => i,
                    None => {
                        let i = f.victim(smgr, &self.touched)?;
                        f.install(i, tag, true);
                        i
                    }
                };
                f.descs[i].dirty = true;
                f.frame_mut(i).fill(0);
            }
            self.nblocks.insert((rel, fork), n.max(blk + 1));
            i
        } else {
            (f.read_in(smgr, (rel, fork, blk), &self.touched, None)?.0)
                .ok_or_else(|| invalid_page(&rel, fork, blk))?
        };
        self.touched.insert((rel, fork, blk), None);
        Ok(Some(i))
    }

    /// The page in frame `i` (from [`Self::redo_buffer`]), marked dirty
    /// if `dirty` (`MarkBufferDirty`).
    pub(crate) fn redo_frame(&mut self, i: usize, dirty: bool) -> &mut [u8; BLCKSZ] {
        let f = self.frames.get_mut();
        f.descs[i].dirty |= dirty;
        f.frame_mut(i)
    }

    /// The frame of a block [`Self::redo_buffer`] pinned.
    pub(crate) fn redo_pinned(&mut self, tag: &Tag) -> Option<usize> {
        self.frames.get_mut().map.get(tag).copied()
    }

    /// Let go of the frames pinned for the record just replayed; overflow
    /// frames (more pinned than the pool holds) are written out and go.
    pub(crate) fn redo_unpin(&mut self, smgr: &Smgr) -> Result<()> {
        self.touched.clear();
        let f = self.frames.get_mut();
        if f.descs.len() > f.nbuffers() {
            f.shrink(smgr)?;
        }
        Ok(())
    }

    /// Drop a database's pages (`DropDatabaseBuffers`).
    pub fn forget_db(&mut self, db: crate::Db) {
        let ours = |r: &RelFileLocator| r.db == db.oid && r.spc == db.tablespace;
        self.drop_where(|t| ours(&t.0));
        self.nblocks.retain(|t, _| !ours(&t.0));
        self.frames.get_mut().unsynced.retain(|t| !ours(&t.0));
        self.logged.retain(|r, _| !ours(r));
        for l in self.local.values_mut() {
            l.retain(|r| !ours(r));
        }
    }
}

impl Buffers {
    pub fn new(smgr: Smgr, control: &crate::ControlFile) -> Buffers {
        let wal = SharedWal::default();
        let checksums = control.data_checksum_version > 0;
        Buffers {
            inner: Mutex::new(Pool::with_size(DEFAULT_NBUFFERS, wal.clone(), checksums)),
            wal,
            smgr,
            control: control.raw.clone(),
            shut_down: control.state == crate::control::DbState::Shutdowned,
            wal_settings: Default::default(),
        }
    }

    /// Make the pool `n` frames (`shared_buffers`, at least 16). Only
    /// before first use: a pool holding pages keeps its size.
    pub fn set_size(&self, n: usize) {
        let mut p = self.lock();
        let f = p.frames.get_mut();
        if f.map.is_empty() && f.descs.len() != n.max(16) {
            *f = Frames::new(n, self.wal.clone(), f.checksums);
        }
    }

    /// Take over crash recovery's pool ([`Pool::for_redo`]): its frames'
    /// memory, not what they hold (all written; unlogged relations were
    /// reset under them). A second pool of the same size would get the
    /// freed memory back from malloc and zero all of it.
    pub fn adopt(&self, redo: Pool) {
        let mut f = redo.frames.into_inner();
        let n = f.nbuffers();
        f.descs = vec![Desc::default(); n];
        f.map.clear();
        f.free = (0..n).rev().collect();
        f.next_victim = 0;
        f.counters = IoCounters::default();
        f.wal = self.wal.clone();
        *self.lock().frames.get_mut() = f;
    }

    /// The block I/O counts and the WAL's (zeros if it isn't open).
    pub fn io_counters(&self) -> (IoCounters, xlog::WalStats) {
        let io = {
            let p = self.lock();
            IoCounters {
                local: p.local_counters,
                ..p.frames.borrow().counters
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
        let f = pool.frames.get_mut();
        let mut frames = Vec::with_capacity(rec.blocks.len());
        for b in &rec.blocks {
            let tag = (b.rel, b.fork, b.blk);
            // Changed under this guard, so pinned in the pool.
            let i = (f.read_in(&self.smgr, tag, &pool.touched, None)?.0)
                .ok_or_else(|| invalid_page(&b.rel, b.fork, b.blk))?;
            frames.push(i);
        }
        let pages: Vec<&[u8]> = frames.iter().map(|&i| &f.frame(i)[..]).collect();
        let lsn = self.with_wal(true, |w, smgr| {
            let bytes = xlog::assemble(rec, &pages, w.redo);
            w.insert(smgr, bytes)
        })?;
        for (b, &i) in rec.blocks.iter().zip(&frames) {
            if b.flags & xlog::REGBUF_NO_CHANGE != 0 {
                continue;
            }
            let p = f.frame_mut(i);
            if !page::is_new(&p[..]) {
                xlog::set_page_lsn(&mut p[..], lsn);
            }
            let logged = copy_page(p);
            pool.touched.insert((b.rel, b.fork, b.blk), Some(logged));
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
            let Some(p) = pool.frame_of(&tag) else {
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
                    let std_rel = pool.std_pages.contains(&t.0);
                    let p = pool.frame_of(t).expect("logged pages are pinned");
                    // log_newpage's page_std: safe to leave out the hole
                    // only if it holds nothing.
                    let std = xlog::page_hole(&p[..])
                        .is_some_and(|(lo, up)| std_rel || p[lo..up].iter().all(|&b| b == 0));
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

    /// Copy a block into `buf` for reading: returns whether it was in the
    /// pool (a hit; else it was read in and stays, unless it failed the
    /// check, which is the caller's to make). A temporary relation's block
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
        let pool = &mut *pool;
        let tag = (rel, fork, blk);
        if let Some(b) = rel.backend {
            let lb = pool.local.entry(b).or_default();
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
        let f = pool.frames.get_mut();
        let (i, hit) = f.read_in(smgr, tag, &pool.touched, Some(buf))?;
        if let Some(i) = i {
            buf.copy_from_slice(&f.frame(i)[..]);
        }
        Ok((hit, None))
    }

    /// Let go of a pin [`Self::read_pinned`] gave.
    pub fn unpin(&self, pin: LocalPin) {
        let mut pool = self.lock();
        if let Some(l) = pool.local.get_mut(&pin.tag.0.backend.unwrap_or_default()) {
            l.unpin(pin.slot, pin.tag);
        }
    }

    /// Write every dirty page (checksum set first), WAL flushed first, and
    /// fsync every file written since the last checkpoint
    /// (`CheckPointBuffers`: `BufferSync` + `ProcessSyncRequests`). Local
    /// buffers (temporary relations) are left alone.
    pub fn flush(&self, smgr: &Smgr, _checksums: bool) -> Result<()> {
        let mut pool = self.lock();
        // WAL before data.
        if self.wal_open() {
            self.with_wal(false, |w, smgr| w.flush(smgr))?;
        }
        pool.write_dirty(smgr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(n: u32) -> RelFileLocator {
        RelFileLocator {
            spc: 1663,
            db: 5,
            rel: n,
            backend: None,
        }
    }

    /// Blocks go through a 16-frame pool: dirty victims are written
    /// before their frame is reused and read back as written; pages
    /// changed under the guard are pinned, the pool growing past them.
    #[test]
    fn sweep_evicts_and_writes_back() {
        let dir = std::env::temp_dir().join(format!("bufmgr-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("base/5")).unwrap();
        let smgr = Smgr::new(&dir);
        smgr.create(&rel(1), Fork::Main).unwrap();
        let mut pool = Pool::with_size(16, SharedWal::default(), false);
        for b in 0..40u32 {
            let (blk, p) = (pool.extend(&smgr, rel(1), Fork::Main, |p| {
                page::init(p, 0);
                p[200] = b as u8 + 1;
            }))
            .unwrap();
            assert_eq!(blk, b);
            p[201] = 7;
            pool.touched.clear();
        }
        assert_eq!(pool.frames.borrow().map.len(), 16);
        assert!(pool.frames.borrow().counters.evict_writes >= 24);
        let mut buf = [0u8; BLCKSZ];
        for b in 0..40u32 {
            pool.get(&smgr, false, rel(1), Fork::Main, b, &mut buf)
                .unwrap();
            assert_eq!((buf[200], buf[201]), (b as u8 + 1, 7), "block {b}");
        }
        for b in 0..16u32 {
            pool.page(&smgr, false, rel(1), Fork::Main, b).unwrap();
        }
        // All 16 pinned: the pool grows, and shrinks back once unpinned.
        pool.page(&smgr, false, rel(1), Fork::Main, 20).unwrap()[202] = 9;
        assert_eq!(pool.frames.borrow().descs.len(), 17);
        pool.touched.clear();
        pool.frames.get_mut().shrink(&smgr).unwrap();
        assert_eq!(pool.frames.borrow().descs.len(), 16);
        pool.get(&smgr, false, rel(1), Fork::Main, 20, &mut buf)
            .unwrap();
        assert_eq!(buf[202], 9);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
