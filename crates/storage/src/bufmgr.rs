//! The shared buffer pool (src/backend/storage/buffer/buf_init.c,
//! bufmgr.c, buf_table.c, freelist.c): `shared_buffers` frames of
//! `BLCKSZ` bytes. Each frame has a descriptor whose atomic state holds its
//! pin count, usage count and dirty flag (buf_internals.h `BufferDesc`),
//! and a content lock over its tag and page. The mapping table from block
//! to frame is split in `NUM_BUFFER_PARTITIONS` partitions, each with its
//! own lock. A block not in the pool takes the clock sweep's victim (an
//! unpinned frame whose usage count has run down to 0, found through an
//! atomic clock hand), written out first if dirty, WAL flushed up to its
//! page LSN before (`FlushBuffer`'s `XLogFlush`). A checkpoint writes every
//! dirty frame and fsyncs every file written since the last one
//! ([`Buffers::flush`], `BufferSync`).
//!
//! Readers ([`Buffers::read`], [`Buffers::share`]) pin a frame, copy its
//! page under the shared content lock and unpin it: they wait only for a
//! frame being read in or held by a writer. A writer takes each page it
//! changes out of its frame (the frame stays pinned and readers of it
//! wait: the exclusive content lock, `LockBuffer(BUFFER_LOCK_EXCLUSIVE)`)
//! and puts it back when its changes are logged ([`Buffers::unlock`]), at
//! the latest when the guard drops. Writers from [`Buffers::write`] run
//! concurrently: they take page locks in upstream's order (heap: hio.c's;
//! btree: child before parent, left before right, the metapage last) and
//! never wait for the writer lock while holding one. Narrow locks of
//! their own: the relation extension lock (one per fork, around the size
//! and the new block's frame), the mapping partitions and frame slots
//! (DROP/TRUNCATE buffer invalidation waits for pages out), and the
//! frameless-block set (a block held with no frame).
//!
//! WAL: every change to a page of a WAL-logged relation is logged before
//! the page goes back. Code with its own record (heap, btree) calls
//! [`Buffers::log`], which takes full-page images as stock decides them and
//! stamps `pd_lsn`. Any other page changed under a [`PoolGuard`] is logged
//! when the guard drops, as `XLOG_FPI` images (`log_newpages`: up to 32
//! blocks per record), which stock replays whatever the access method.
//!
//! Changing a page in place (stock's `START_CRIT_SECTION`, change,
//! `MarkBufferDirty`, `XLogInsert`, `PageSetLSN`). A page held for change
//! is the frame's own page: [`Pool::hold`] moves its `Box` out of the slot
//! (no copy) and marks the slot `held`, which is the exclusive content
//! lock; the pin keeps the frame from being reused. Readers wait for it,
//! and a held page can't be written out, so no one sees a half-changed
//! page and no torn one reaches the disk. Code with its own record changes
//! it through [`Pool::held_mut`] and logs; [`Buffers::log`] takes a
//! full-page image of the page as changed if its LSN is at or before the
//! redo pointer (as stock), stamps `pd_lsn` and marks it dirty. It goes
//! back to its frame with `BM_DIRTY` set under the slot lock before
//! `held` clears, so dirty before anyone else can see it. WAL before
//! data: only `flush_frame` writes a frame, after flushing WAL up to its
//! `pd_lsn`; checksums are set on the frame just before the write
//! (`write_page`). Other changes go through [`Pool::page`], which keeps a
//! copy as of hand-out to find the changes no record covered and log them
//! as images when the page goes back. `held_mut` keeps none: a page it
//! handed out that no record covered by then (an error between change and
//! record) is logged whole, so no unlogged change reaches the disk.
//!
//! Scans copy each page out of its frame; reading it in place under the
//! pin (`heapgettup_pagemode`, the buffer README's rules 2 and 5) was
//! built and measured in P5-61 and gained nothing on Linux or macOS (the
//! copy's cache misses move to the deform; baseline/parity.md "P5-61").
//! What it takes, should that change: under the frame's share lock take
//! each normal tuple's line pointer and header fields (other sessions set
//! hints and xmax in headers while we only pin); then the tuple bytes are
//! stable while pinned, as a held page is the frame's own `Box` moved out
//! and back, only unpinned frames are victims, and inserts, updates,
//! deletes, locks, freezing, hints and checksums touch only free space or
//! headers; tuples move only in `repair_fragmentation`, which then must
//! ask [`Pool::cleanup_ok`] with the page held (VACUUM doesn't today: it
//! relies on scans copying) and, without it, change line pointers only
//! (logged without `XLHP_CLEANUP_LOCK`). Catalog inplace updates and
//! standby redo (full-page images over pinned pages) would keep copying.
//!
//! Temporary relations' pages are the owning session's local buffers
//! ([`crate::localbuf`]), never logged nor checkpointed, and need no
//! lock: a pool takes its session's out of the table while it uses them.
//!
//! [`Buffers::lock`] (the writer lock: one such writer at a time,
//! concurrently with [`Buffers::write`] writers) is left to
//! `create_database_dir`, which holds it while copying. A checkpoint
//! ([`Buffers::flush`]) holds no pool-wide lock. A background writer is
//! P2-1c.

use crate::localbuf::{LocalBuffers, LocalCounters};
use crate::xlog::{self, Lsn, Record, Wal};
use crate::{BLCKSZ, Fork, RelFileLocator, Result, Smgr, page};
use errors::{PgError, error, report, sqlstate};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard,
};
use std::time::{Duration, Instant};

pub type Page = Box<[u8; BLCKSZ]>;

/// `shared_buffers`' default, 128MB.
pub const DEFAULT_NBUFFERS: usize = 16384;

/// `BM_MAX_USAGE_COUNT`.
const MAX_USAGE: u32 = 5;

/// `NUM_BUFFER_PARTITIONS`.
const NUM_BUFFER_PARTITIONS: usize = 128;

// The descriptor state word (buf_internals.h): 18 bits of pin count, 4 of
// usage count, then flags.
const REFCOUNT_ONE: u32 = 1;
const REFCOUNT_MASK: u32 = (1 << 18) - 1;
const USAGE_SHIFT: u32 = 18;
const USAGE_ONE: u32 = 1 << USAGE_SHIFT;
const USAGE_MASK: u32 = 0xF << USAGE_SHIFT;
const BM_DIRTY: u32 = 1 << 22;
/// Someone waits for the pins to go ([`Shared::wait_pins`]).
const BM_PIN_COUNT_WAITER: u32 = 1 << 23;

fn refcount(s: u32) -> u32 {
    s & REFCOUNT_MASK
}

fn usage(s: u32) -> u32 {
    (s & USAGE_MASK) >> USAGE_SHIFT
}

/// A buffer pin from [`Buffers::pin_block`], let go when dropped.
pub(crate) struct BlockPin<'a> {
    b: &'a Buffers,
    i: Option<usize>,
}

impl Drop for BlockPin<'_> {
    fn drop(&mut self) {
        if let Some(i) = self.i {
            self.b.unpin_frame(i);
        }
    }
}

/// A page lock from [`Buffers::page_lock`], let go when dropped.
pub(crate) struct PageLock {
    sh: Arc<Shared>,
    key: (RelFileLocator, u32),
}

impl Drop for PageLock {
    fn drop(&mut self) {
        lk(&self.sh.page_locks).remove(&self.key);
        self.sh.page_cv.notify_all();
    }
}

/// A pinned local buffer (`Buffer` < 0), from [`Buffers::read_pinned`].
#[derive(Clone, Copy, Debug)]
pub struct LocalPin {
    tag: Tag,
    slot: usize,
}
pub(crate) type Tag = (RelFileLocator, Fork, u32);

/// One frame as pg_buffercache sees it ([`Buffers::buffer_infos`]).
pub struct BufInfo {
    pub tag: Option<(RelFileLocator, Fork, u32)>,
    pub dirty: bool,
    pub usage: u32,
    pub pins: u32,
}

type SharedWal = Arc<Mutex<Option<Wal>>>;

/// What a checkpoint did (xlog.c `CheckpointStatsData`), for its log
/// line (`LogCheckpointEnd`) and pg_stat_checkpointer.
// ponytail: SLRU pages written aren't counted (read as 0).
#[derive(Clone, Copy, Debug, Default)]
pub struct CheckpointStats {
    pub bufs_written: u64,
    pub slru_written: u64,
    /// WAL segment files preallocated, removed and recycled.
    pub segs_added: u32,
    pub segs_removed: u32,
    pub segs_recycled: u32,
    /// The buffer write pass, the fsyncs after it, the whole checkpoint.
    pub write: Duration,
    pub sync: Duration,
    pub total: Duration,
    /// Files fsynced (relation forks here), the longest fsync and their sum.
    pub sync_rels: u32,
    pub longest_sync: Duration,
    pub agg_sync: Duration,
    /// `PrevCheckPointDistance` and `CheckPointDistanceEstimate`, bytes.
    pub distance: u64,
    pub estimate: u64,
}

fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `e` as a PANIC, the WAL stopped by it ([`Wal::fail`]).
fn panic(wal: &SharedWal, mut e: errors::PgError) -> errors::PgError {
    e.severity = errors::Severity::Panic;
    if let Some(w) = lk(wal).as_mut() {
        w.fail(e.clone());
    }
    e
}

fn rd<T>(m: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    m.read().unwrap_or_else(|e| e.into_inner())
}

fn wr<T>(m: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    m.write().unwrap_or_else(|e| e.into_inner())
}

use crate::{FastMap as TagMap, FastSet};

/// `BufTableHashPartition`.
const IO_SHARDS: usize = 16;

/// A shard of [`Shared::io`]: a waiter counts itself in `waiters`, then
/// looks again and waits under `lock`, which a wake takes when any count.
#[derive(Default)]
struct IoWaits {
    lock: Mutex<()>,
    cv: Condvar,
    waiters: AtomicUsize,
}

impl IoWaits {
    /// Wait under `lock` until `done` (looked at under it), at most 1 ms
    /// at a time: a frame reused meanwhile is noticed by the time out.
    fn wait_until(&self, mut done: impl FnMut() -> bool) {
        self.waiters.fetch_add(1, Ordering::SeqCst);
        // pairs with the waker's fence: it sees us counted, or we see
        // what it changed
        fence(Ordering::SeqCst);
        let mut g = lk(&self.lock);
        while !done() {
            g = (self.cv.wait_timeout(g, Duration::from_millis(1)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        drop(g);
        self.waiters.fetch_sub(1, Ordering::SeqCst);
    }

    fn wake(&self) {
        if self.waiters.load(Ordering::SeqCst) > 0 {
            let _g = lk(&self.lock);
            self.cv.notify_all();
        }
    }
}

fn partition(t: &Tag) -> usize {
    let h = (t.0.rel ^ t.0.db.rotate_left(11) ^ (t.1 as u32).rotate_left(29))
        .wrapping_mul(0x9E37_79B1)
        ^ t.2.wrapping_mul(0x85EB_CA6B);
    (h ^ (h >> 15)) as usize % NUM_BUFFER_PARTITIONS
}

pub struct Buffers {
    /// Made on first use, or by [`Self::set_size`] / [`Self::adopt`].
    sh: OnceLock<Arc<Shared>>,
    /// The WAL, opened on first use. Lock order: writer lock, buffer
    /// mapping partition, frame content, transaction state, WAL. The
    /// frames hold it too, to flush before writing a victim.
    wal: SharedWal,
    smgr: Smgr,
    /// `pg_control` as read at open, and whether it said "shut down".
    control: Vec<u8>,
    shut_down: bool,
    checksums: bool,
    /// `XLogHintBitIsNeeded()`: data checksums or `wal_log_hints`.
    log_hints: AtomicBool,
    pub(crate) wal_settings: xlog::WalSettings,
    /// What the WAL wakes after each flush (the walsenders).
    pub(crate) wakeup: Arc<crate::slot::WalSndWakeup>,
    /// `RecoveryInProgress()`: a standby replaying; no WAL may be written.
    pub(crate) recovery: std::sync::atomic::AtomicBool,
    pub(crate) min_recovery: Arc<MinRecovery>,
    /// The I/O workers read streams hand their reads to ([`crate::aio`]).
    aio: crate::aio::Workers,
}

impl std::fmt::Debug for Buffers {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Buffers").finish_non_exhaustive()
    }
}

/// A frame's content, under its content lock: the block it holds and its
/// page (made on first use). `held`: the page is out, being read in or
/// changed by a writer (`BM_IO_IN_PROGRESS` / exclusive lock); wait.
#[derive(Default)]
struct Slot {
    tag: Option<Tag>,
    held: bool,
    page: Option<Page>,
}

/// A frame's descriptor (`BufferDesc`): its state word and content lock,
/// on a cache line of their own (`BUFFERDESC_PAD_TO_SIZE`), so threads
/// using neighboring frames don't bounce one line between them.
#[repr(align(64))]
#[derive(Default)]
struct Desc {
    /// `BufferDesc.state`.
    state: AtomicU32,
    slot: RwLock<Slot>,
}

/// A mapping table partition and its lock, padded to a cache line
/// (`LWLockPadded`, `PG_CACHE_LINE_SIZE`).
#[repr(align(128))]
#[derive(Default)]
struct Part(RwLock<TagMap<Tag, usize>>);

/// The frames, their descriptors and the mapping table, shared by every
/// connection.
struct Shared {
    desc: Vec<Desc>,
    /// The buffer mapping table (buf_table.c), by partition.
    parts: Vec<Part>,
    /// The clock hand (`nextVictimBuffer`).
    next_victim: AtomicUsize,
    /// Waiting for a held frame to come back (`WaitIO`), for its pins
    /// to go, or for a frameless block: by frame (or the block's mapping
    /// partition), so a put-back wakes only waiters of frames like its own
    /// (stock: each buffer's own lock and condition variable).
    io: [IoWaits; IO_SHARDS],
    /// The writer lock of [`Buffers::lock`] pools (`true`: free).
    writer: Mutex<bool>,
    writer_cv: Condvar,
    /// Each session's local buffers, by proc number; `None` while a pool
    /// of that session has them out.
    local: Mutex<HashMap<u32, Option<Box<LocalBuffers>>>>,
    local_cv: Condvar,
    local_counters: Mutex<LocalCounters>,
    /// The relation extension locks held (lmgr.c
    /// `LockRelationForExtension`, one per fork here) and how many wait
    /// for one (no futex wake per extension when nobody does).
    ext: Mutex<(HashSet<(RelFileLocator, Fork)>, u32)>,
    ext_cv: Condvar,
    /// The page locks held (lmgr.c `LockPage`, ExclusiveLock only: GIN's
    /// pending-list cleanup lock on its metapage).
    page_locks: Mutex<HashSet<(RelFileLocator, u32)>>,
    page_cv: Condvar,
    /// Blocks a pool holds with no frame (every frame was pinned): others
    /// wait for them to be written out.
    frameless: Mutex<FastSet<Tag>>,
    /// `frameless`'s size, so a miss skips its lock when it's empty
    /// (changed for a tag under the tag's partition lock, then read there).
    frameless_n: AtomicUsize,
    /// Each fork's size, counting blocks not yet written: a cell per fork
    /// that sessions also read from their own caches ([`SessionIo`]'s
    /// `sizes`), so a hot relation's size is read without this lock.
    nblocks: RwLock<TagMap<(RelFileLocator, Fork), Arc<AtomicU32>>>,
    /// Bumped under `nblocks`' write lock whenever cells go.
    nblocks_gen: Arc<crate::smgr::Gen>,
    /// `RelationNeedsWAL` by relation: not temp, no init fork (unlogged).
    logged: RwLock<TagMap<RelFileLocator, bool>>,
    /// Bumped whenever entries of `logged` go (a pool's own copy of one,
    /// [`Pool::needs_wal`], is good while it stays).
    logged_gen: AtomicU64,
    /// Fork files written since the last checkpoint, which fsyncs them
    /// (md.c `register_dirty_segment`).
    unsynced: Mutex<HashSet<(RelFileLocator, Fork)>>,
    counters: Mutex<IoCounters>,
    /// The clock sweep's evictions and evict writes, counted apart from
    /// `counters`: every buffer miss makes one.
    sweep_evictions: [AtomicU64; 2],
    wal: SharedWal,
    checksums: bool,
    smgr: Smgr,
    /// Stress tests' jitter ([`Buffers::set_jitter`]): the longest sleep
    /// in µs (0: off), and a counter its coin flips come from.
    jitter: AtomicU32,
    jitter_seq: AtomicU64,
    /// [`Buffers::tids_recycled`].
    recycled: AtomicU64,
    min_recovery: Arc<MinRecovery>,
    /// [`Buffers::wakeup`]: how far WAL is durable, read without a lock.
    wal_flushed: Arc<crate::slot::WalSndWakeup>,
}

/// `minRecoveryPoint` upkeep during archive recovery (xlog.c
/// `UpdateMinRecoveryPoint`): no page may reach the disk with an LSN past
/// `pg_control`'s `minRecoveryPoint`, or a standby restarted after a crash
/// would call itself consistent before replaying up to that page.
#[derive(Debug, Default)]
pub(crate) struct MinRecovery {
    /// `updateMinRecoveryPoint`: archive recovery, before its end.
    pub active: std::sync::atomic::AtomicBool,
    /// `replayEndRecPtr` and its timeline: the end of the record being
    /// replayed (set before its redo), so no page holds a later LSN.
    pub replaying: AtomicU64,
    pub replaying_tli: AtomicU32,
    /// `LocalMinRecoveryPoint`: `pg_control`'s value as last seen.
    local: AtomicU64,
    /// `ControlFileLock`: every rewrite of `pg_control` during recovery.
    pub lock: Mutex<()>,
}

impl MinRecovery {
    /// `UpdateMinRecoveryPoint(lsn, false)`: before a page with LSN `lsn`
    /// is written, `minRecoveryPoint` covers it (moved to the record being
    /// replayed, so it moves rarely).
    // matches src/backend/access/transam/xlog.c UpdateMinRecoveryPoint
    pub(crate) fn update(&self, smgr: &Smgr, lsn: Lsn) -> Result<()> {
        if !self.active.load(Ordering::SeqCst) || lsn <= self.local.load(Ordering::SeqCst) {
            return Ok(());
        }
        let _g = lk(&self.lock);
        if !self.active.load(Ordering::SeqCst) {
            return Ok(());
        }
        let mut c = crate::ControlFile::read(smgr)?.raw;
        let cur = crate::u64_at(&c, xlog::CONTROL_MIN_RECOVERY);
        self.local.store(cur, Ordering::SeqCst);
        // ponytail: no "xlog min recovery request ... is past current
        // point" WARNING for a page LSN beyond replay (a corrupt page): the
        // replay position is used, as stock does
        let new = self.replaying.load(Ordering::SeqCst);
        if cur < lsn && cur < new {
            let at = xlog::CONTROL_MIN_RECOVERY;
            c[at..at + 8].copy_from_slice(&new.to_le_bytes());
            let tli = self.replaying_tli.load(Ordering::SeqCst);
            c[at + 8..at + 12].copy_from_slice(&tli.to_le_bytes());
            let state = crate::u32_at(&c, 16);
            xlog::write_control(smgr, &mut c, state)?;
            self.local.store(new, Ordering::SeqCst);
        }
        Ok(())
    }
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
#[derive(Debug)]
struct Ring {
    ctx: usize,
    slots: Vec<Option<usize>>,
    cur: usize,
}

/// This session's shared buffer hits, reads, buffers dirtied and written
/// (`pgBufferUsage`'s `shared_blks_hit`, `_read`, `_dirtied`, `_written`;
/// hits, reads and dirtied are what vacuum's cost balance and report
/// count) and its local buffers' (`local_blks_*`).
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct BufferUsage {
    pub hits: u64,
    pub reads: u64,
    pub dirtied: u64,
    pub written: u64,
    pub local_hits: u64,
    pub local_reads: u64,
    pub local_dirtied: u64,
    pub local_written: u64,
}

/// One session's buffer and WAL accounting (what stock keeps in backend
/// globals): the running operation's access strategy ring, `pgBufferUsage`
/// and `pgWalUsage`. Lives on the session's [`crate::Cluster`] view.
// ponytail: one strategy at a time; local buffers aren't counted.
#[derive(Default, Debug)]
pub struct SessionIo {
    ring: Strategy,
    usage: Mutex<BufferUsage>,
    /// Shared hits, counted apart from `usage` for the same reason.
    hits: AtomicU64,
    wal: Mutex<xlog::WalUsage>,
    /// This session's `wal_compression` ([`xlog::wal_compression`]).
    pub wal_compression: std::sync::atomic::AtomicU8,
    /// The session's wait event (`my_wait_event_info`).
    pub wait: crate::wait_event::WaitSlot,
    /// The backend's own copy of `RedoRecPtr`, as of its last WAL insert
    /// (0: none yet, the current one counts).
    pub(crate) redo: std::sync::atomic::AtomicU64,
    /// The shared heap blocks a scan of ours holds pinned
    /// ([`crate::Cluster::pin`]: `PrivateRefCount`), once per pin.
    /// (Sharded by [`partition`]: a parallel scan's threads pin
    /// different blocks at once.)
    pins: [Mutex<Vec<Tag>>; 16],
    /// The running statement's `zero_damaged_pages` and
    /// `ignore_checksum_failure` (the session sets them as it starts one).
    pub zero_damaged_pages: AtomicBool,
    pub ignore_checksum_failure: AtomicBool,
    /// What reading damaged pages raised ([`Self::take_damaged`]).
    damaged: Mutex<Damaged>,
    /// The segment files this session reads blocks from.
    files: crate::smgr::FileCache,
    /// The size cells of the forks it reads ([`Shared::nblocks`]).
    sizes: crate::smgr::LocalCache<(RelFileLocator, Fork), AtomicU32, 16>,
    /// The xmin and fast-path lock slots its last transaction had.
    pub(crate) xmin_hint: crate::xact::SlotHint<crate::xact::XminSlot>,
    pub(crate) fast_hint: crate::xact::SlotHint<crate::lmgr::FastSlot>,
    /// The empty held/touched maps of its last writing [`Pool`], for the
    /// next (a btree insert makes a pool per entry: no table alloc each).
    spare: Spare,
    /// The accounting of this session's running parallel workers
    /// ([`Self::worker`]), whose pins are the session's too.
    workers: Mutex<Vec<std::sync::Weak<SessionIo>>>,
}

#[derive(Default)]
struct Spare(Mutex<SpareMaps>);

/// [`Pool`]'s `held`, `touched`, `rec_buf` and `wal_rel`.
type SpareMaps = (
    HeldMap,
    TagMap<Tag, Option<Page>>,
    Vec<u8>,
    Option<(RelFileLocator, bool, u64)>,
);

impl std::fmt::Debug for Spare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Spare")
    }
}

/// Messages for the session to send (or log), and checksum failures per
/// database (0: shared relations) for pg_stat_database.
pub type Damaged = (Vec<PgError>, Vec<(u32, u32)>);

impl SessionIo {
    /// `HoldingBufferPinThatDelaysRecovery` for block `blk` of `rel`'s
    /// `fork`.
    pub fn holds_pin(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        let tag = (rel, fork, blk);
        lk(&self.pins[partition(&tag) % 16]).contains(&tag)
            || (lk(&self.workers).iter())
                .filter_map(std::sync::Weak::upgrade)
                .any(|w| w.holds_pin(rel, fork, blk))
    }

    /// A parallel worker's own accounting (a backend's own globals in
    /// stock): its counters, pins and file caches apart from the
    /// leader's, so the participants of a parallel scan don't write one
    /// set of cache lines per page they touch (TPC-H Q8's index probes:
    /// ~20% more CPU per row in parallel than serial). The statement's
    /// settings come along; [`Self::absorb`] adds the counts back.
    pub fn worker(&self) -> Arc<SessionIo> {
        let w = Arc::new(SessionIo::default());
        for (to, from) in [
            (&w.zero_damaged_pages, &self.zero_damaged_pages),
            (&w.ignore_checksum_failure, &self.ignore_checksum_failure),
        ] {
            to.store(from.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        (w.wal_compression).store(
            self.wal_compression.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        let mut ws = lk(&self.workers);
        ws.retain(|w| w.strong_count() > 0);
        ws.push(Arc::downgrade(&w));
        w
    }

    /// `InstrAccumParallelQuery`: a finished worker's buffer and WAL usage
    /// added to the leader's, its damaged-page reports handed over.
    // matches src/backend/executor/instrument.c InstrAccumParallelQuery
    pub fn absorb(&self, w: &SessionIo) {
        let b = w.buffer_usage();
        self.hits.fetch_add(b.hits, Ordering::Relaxed);
        self.count_usage(|u| {
            u.reads += b.reads;
            u.dirtied += b.dirtied;
            u.written += b.written;
            u.local_hits += b.local_hits;
            u.local_reads += b.local_reads;
            u.local_dirtied += b.local_dirtied;
            u.local_written += b.local_written;
        });
        self.add_wal(w.wal_usage());
        let (msgs, fails) = w.take_damaged();
        let mut d = lk(&self.damaged);
        d.0.extend(msgs);
        d.1.extend(fails);
    }

    pub(crate) fn note_pin(&self, tag: Tag, pinned: bool) {
        let mut v = lk(&self.pins[partition(&tag) % 16]);
        if pinned {
            v.push(tag);
        } else if let Some(i) = v.iter().position(|t| *t == tag) {
            v.swap_remove(i);
        }
    }

    /// What reading damaged pages raised since the last call.
    pub fn take_damaged(&self) -> Damaged {
        std::mem::take(&mut *lk(&self.damaged))
    }

    /// Run `f` reading with `zero_damaged_pages` on, saying nothing
    /// (`RBM_ZERO_ON_ERROR`): damaged pages come into the pool as zeros.
    pub fn zero_on_error<R>(&self, f: impl FnOnce() -> R) -> R {
        let was = self.zero_damaged_pages.swap(true, Ordering::Relaxed);
        let n = {
            let d = lk(&self.damaged);
            (d.0.len(), d.1.len())
        };
        let r = f();
        self.zero_damaged_pages.store(was, Ordering::Relaxed);
        let mut d = lk(&self.damaged);
        d.0.truncate(n.0);
        d.1.truncate(n.1);
        r
    }

    /// `PageIsVerified` of a page just read, with this statement's
    /// `zero_damaged_pages` / `ignore_checksum_failure`: whether it may be
    /// used (a damaged page zeroed, or one failing only its checksum let
    /// through, each with a WARNING).
    pub(crate) fn verify_read(&self, page: &mut [u8; BLCKSZ], tag: Tag, checksums: bool) -> bool {
        match page::verify(&page[..], tag.2, checksums) {
            Ok(()) => true,
            Err(log) => self.damaged(page, tag, log),
        }
    }

    // matches bufmgr.c buffer_readv_complete_one (one block, reported at
    // once as buffer_readv_report does)
    #[cold]
    fn damaged(&self, page: &mut [u8; BLCKSZ], tag: Tag, log: Option<PgError>) -> bool {
        let (rel, fork, blk) = tag;
        let mut d = lk(&self.damaged);
        let checkfail = log.is_some();
        if checkfail {
            d.1.push((rel.db, 1));
        }
        d.0.extend(log);
        let path = rel.path(fork);
        if checkfail
            && self.ignore_checksum_failure.load(Ordering::Relaxed)
            && page::header_sane(&page[..])
        {
            d.0.push(report!(
                Warning,
                sqlstate::DATA_CORRUPTED,
                "ignoring checksum failure in block %u of relation \"%s\"",
                blk,
                path
            ));
            return true;
        }
        if self.zero_damaged_pages.load(Ordering::Relaxed) {
            page.fill(0);
            d.0.push(report!(
                Warning,
                sqlstate::DATA_CORRUPTED,
                "invalid page in block %u of relation \"%s\"; zeroing out page",
                blk,
                path
            ));
            return true;
        }
        false
    }

    /// This session's [`BufferUsage`] so far.
    pub fn buffer_usage(&self) -> BufferUsage {
        let mut u = *lk(&self.usage);
        u.hits += self.hits.load(Ordering::Relaxed);
        u
    }

    /// This session's [`xlog::WalUsage`] so far.
    pub fn wal_usage(&self) -> xlog::WalUsage {
        *lk(&self.wal)
    }

    pub(crate) fn add_wal(&self, d: xlog::WalUsage) {
        let mut u = lk(&self.wal);
        u.records += d.records;
        u.fpi += d.fpi;
        u.bytes += d.bytes;
        u.fpi_bytes += d.fpi_bytes;
    }

    fn count_usage(&self, f: impl FnOnce(&mut BufferUsage)) {
        f(&mut lk(&self.usage));
    }

    fn ring_ctx(&self) -> Option<usize> {
        self.ring.ctx()
    }

    fn set_ring(&self, ring: Option<Ring>) {
        self.ring.set(ring)
    }

    /// `GetAccessStrategy(BAS_VACUUM)` for this session's operation:
    /// `limit_kb` is BUFFER_USAGE_LIMIT, or the `vacuum_buffer_usage_limit`
    /// GUC when not given (< 0); 0 means no ring.
    // matches src/backend/storage/buffer/freelist.c GetAccessStrategyWithSize
    pub fn vacuum_ring(self: &Arc<Self>, limit_kb: i32, nbuffers: usize) -> Option<RingGuard> {
        if limit_kb <= 0 {
            return None;
        }
        let n = (limit_kb as usize * 1024 / BLCKSZ).clamp(1, (nbuffers / 8).max(1));
        self.set_ring(Some(Ring {
            ctx: CTX_VACUUM,
            slots: vec![None; n],
            cur: 0,
        }));
        Some(RingGuard(self.clone()))
    }

    /// `GetAccessStrategy(BAS_BULKREAD)`: a 256kB ring (verify_heapam, large scans).
    pub fn bulkread_ring(self: &Arc<Self>) -> RingGuard {
        self.set_ring(Some(Ring {
            ctx: 0,
            slots: vec![None; 256 * 1024 / BLCKSZ],
            cur: 0,
        }));
        RingGuard(self.clone())
    }
}

/// A buffer access strategy (`BufferAccessStrategy`): the ring the
/// session's operation ([`SessionIo`]) or a big scan
/// ([`Buffers::scan_strategy`]) cycles its blocks through, if any.
#[derive(Debug, Default)]
pub struct Strategy {
    ring: Mutex<Option<Ring>>,
    /// `ring` is set: a read without one takes no lock (parallel workers
    /// share a session's).
    has: AtomicBool,
}

impl Strategy {
    fn ctx(&self) -> Option<usize> {
        if !self.has.load(Ordering::Acquire) {
            return None;
        }
        lk(&self.ring).as_ref().map(|r| r.ctx)
    }

    fn set(&self, ring: Option<Ring>) {
        let mut r = lk(&self.ring);
        self.has.store(ring.is_some(), Ordering::Release);
        *r = ring;
    }
}

/// Ends the strategy [`SessionIo::vacuum_ring`] began.
pub struct RingGuard(Arc<SessionIo>);

impl Drop for RingGuard {
    fn drop(&mut self) {
        self.0.set_ring(None);
    }
}

fn copy_page(p: &[u8; BLCKSZ]) -> Page {
    Box::new(*p)
}

fn new_page() -> Page {
    Box::new([0; BLCKSZ])
}

fn invalid_page(rel: &RelFileLocator, fork: Fork, blk: u32) -> errors::PgError {
    error!(
        sqlstate::DATA_CORRUPTED,
        "invalid page in block %u of relation \"%s\"",
        blk,
        rel.path(fork)
    )
}

/// What [`Shared::load`] found.
enum Loaded {
    /// Someone else put the block in frame `.0` meanwhile (pinned for us).
    Mapped(usize),
    /// We read it: into frame `idx` (mapped to the block, held, pinned
    /// for us; `None`: every frame is pinned, so no frame), `ok` if it
    /// passed the check a scan makes.
    Fresh {
        idx: Option<usize>,
        page: Page,
        ok: bool,
    },
}

impl Shared {
    fn new(n: usize, wal: SharedWal, checksums: bool, smgr: Smgr) -> Shared {
        let n = n.max(16);
        Shared {
            desc: (0..n).map(|_| Desc::default()).collect(),
            parts: (0..NUM_BUFFER_PARTITIONS)
                .map(|_| Part::default())
                .collect(),
            next_victim: AtomicUsize::new(0),
            io: Default::default(),
            writer: Mutex::new(true),
            writer_cv: Condvar::new(),
            local: Mutex::default(),
            local_cv: Condvar::new(),
            local_counters: Mutex::default(),
            ext: Mutex::default(),
            ext_cv: Condvar::new(),
            page_locks: Mutex::default(),
            page_cv: Condvar::new(),
            frameless: Mutex::default(),
            frameless_n: AtomicUsize::new(0),
            nblocks: RwLock::default(),
            nblocks_gen: Arc::default(),
            logged: RwLock::default(),
            logged_gen: AtomicU64::new(0),
            unsynced: Mutex::default(),
            counters: Mutex::default(),
            sweep_evictions: Default::default(),
            wal,
            checksums,
            smgr,
            jitter: AtomicU32::new(0),
            jitter_seq: AtomicU64::new(0),
            recycled: AtomicU64::new(0),
            min_recovery: Default::default(),
            wal_flushed: Default::default(),
        }
    }

    /// `NBuffers`.
    fn nbuffers(&self) -> usize {
        self.desc.len()
    }

    /// Frame `i`'s state word (`BufferDesc.state`).
    fn state(&self, i: usize) -> &AtomicU32 {
        &self.desc[i].state
    }

    /// Frame `i`'s content lock and what it guards.
    fn slot(&self, i: usize) -> &RwLock<Slot> {
        &self.desc[i].slot
    }

    fn acquire_writer(&self) {
        let mut g = lk(&self.writer);
        while !std::mem::take(&mut *g) {
            g = self.writer_cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn release_writer(&self) {
        *lk(&self.writer) = true;
        self.writer_cv.notify_one();
    }

    /// Session `b`'s local buffers, out of the table until
    /// [`Self::put_local`] (made on first use).
    fn take_local(&self, b: u32) -> Box<LocalBuffers> {
        let mut m = lk(&self.local);
        loop {
            match m.entry(b).or_insert_with(|| Some(Box::default())).take() {
                Some(lb) => return lb,
                None => m = self.local_cv.wait(m).unwrap_or_else(|e| e.into_inner()),
            }
        }
    }

    fn put_local(&self, b: u32, lb: Box<LocalBuffers>) {
        lk(&self.local).insert(b, Some(lb));
        self.local_cv.notify_all();
    }

    /// `LockRelationForExtension`.
    // matches src/backend/storage/lmgr/lmgr.c LockRelationForExtension
    fn lock_ext(&self, k: (RelFileLocator, Fork)) {
        let mut g = lk(&self.ext);
        while !g.0.insert(k) {
            g.1 += 1;
            g = self.ext_cv.wait(g).unwrap_or_else(|e| e.into_inner());
            g.1 -= 1;
        }
    }

    /// `UnlockRelationForExtension`.
    fn unlock_ext(&self, k: (RelFileLocator, Fork)) {
        let mut g = lk(&self.ext);
        g.0.remove(&k);
        let waiters = g.1 > 0;
        drop(g);
        if waiters {
            self.ext_cv.notify_all();
        }
    }

    /// Until no pool holds `tag` without a frame.
    fn wait_frameless(&self, tag: &Tag) {
        let w = &self.io[partition(tag) % IO_SHARDS];
        w.wait_until(|| !lk(&self.frameless).contains(tag));
    }

    /// `PinBuffer`: one more pin, and a usage count (a strategy only
    /// starts one).
    // matches src/backend/storage/buffer/bufmgr.c PinBuffer
    fn pin(&self, i: usize, ring: bool) {
        let a = self.state(i);
        let mut s = a.load(Ordering::Relaxed);
        loop {
            let mut n = s + REFCOUNT_ONE;
            let u = usage(s);
            if (ring && u == 0) || (!ring && u < MAX_USAGE) {
                n += USAGE_ONE;
            }
            match a.compare_exchange_weak(s, n, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return,
                Err(x) => s = x,
            }
        }
    }

    /// A pin that leaves the usage count alone (`PinBuffer_Locked`, or
    /// `IncrBufferRefCount`).
    fn pin_raw(&self, i: usize) {
        self.state(i).fetch_add(REFCOUNT_ONE, Ordering::Acquire);
    }

    /// `UnpinBuffer`, waking a [`Self::wait_pins`] waiter
    /// (`BM_PIN_COUNT_WAITER`).
    fn unpin(&self, i: usize) {
        let old = self.state(i).fetch_sub(REFCOUNT_ONE, Ordering::Release);
        if old & BM_PIN_COUNT_WAITER != 0 {
            self.state(i)
                .fetch_and(!BM_PIN_COUNT_WAITER, Ordering::Relaxed);
            self.wake(i);
        }
    }

    /// `LockBufferForCleanup`'s sleep: until `tag`'s frame has at most
    /// `pins` pins (or is gone from the pool), woken by an unpin.
    // matches src/backend/storage/buffer/bufmgr.c LockBufferForCleanup
    fn wait_pins(&self, tag: &Tag, pins: u32, until: Option<Instant>) {
        let Some(i) = self.mapped(tag) else {
            return;
        };
        // (the flag set under the mutex the unpin's wake takes: no lost
        // wakeup; the timeout covers a frame reused meanwhile)
        self.io[i % IO_SHARDS].wait_until(|| {
            let Some(i) = self.mapped(tag) else {
                return true;
            };
            let s = self
                .state(i)
                .fetch_or(BM_PIN_COUNT_WAITER, Ordering::SeqCst);
            refcount(s) <= pins || until.is_some_and(|u| Instant::now() >= u)
        });
    }

    fn dirty(&self, i: usize) -> bool {
        self.state(i).load(Ordering::Acquire) & BM_DIRTY != 0
    }

    /// `BufTableLookup` + `PinBuffer`: the frame holding `tag`, pinned.
    /// Not counted: the caller counts one hit per block access
    /// ([`Self::count_hit`]), not one per retry after waiting for the
    /// frame's I/O or lock.
    fn lookup_pin(&self, tag: &Tag, ring: bool) -> Option<usize> {
        let part = rd(&self.parts[partition(tag)].0);
        let &i = part.get(tag)?;
        self.pin(i, ring);
        Some(i)
    }

    /// `TrackBufferHit`: a block found in the pool (also one whose read
    /// another participant had in progress: stock counts the waiter's
    /// hit, the reader's read), in ring context `ctx` if any.
    // matches src/backend/storage/buffer/bufmgr.c TrackBufferHit
    fn count_hit(&self, io: &SessionIo, ctx: Option<usize>) {
        io.hits.fetch_add(1, Ordering::Relaxed);
        if let Some(c) = ctx {
            lk(&self.counters).ctx[c].hits += 1;
        }
    }

    fn mapped(&self, tag: &Tag) -> Option<usize> {
        rd(&self.parts[partition(tag)].0).get(tag).copied()
    }

    /// With [`Buffers::set_jitter`] on, one time in four a sleep of up to
    /// its µs: after a page copy (between reading a page and acting on
    /// it) and after letting a page go (between two locks).
    fn jitter(&self) {
        let max = self.jitter.load(Ordering::Relaxed);
        if max == 0 {
            return;
        }
        // splitmix64 of a shared counter
        let mut z = (self.jitter_seq).fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        if z & 3 == 0 {
            std::thread::sleep(Duration::from_micros((z >> 32) % max as u64 + 1));
        }
    }

    /// Wake whoever waits for frame `i` (that came back, or lost a pin).
    fn wake(&self, i: usize) {
        fence(Ordering::SeqCst);
        self.io[i % IO_SHARDS].wake();
    }

    /// `WaitIO`: until frame `i` no longer holds `tag` out.
    fn wait_io(&self, i: usize, tag: &Tag) {
        self.io[i % IO_SHARDS].wait_until(|| {
            let s = rd(self.slot(i));
            !s.held || s.tag != Some(*tag)
        });
    }

    /// Put back a page taken out of frame `i` (`TerminateBufferIO` /
    /// releasing the exclusive lock), dirty if `dirty`, and unpin.
    fn put_back(&self, io: &SessionIo, i: usize, page: Page, dirty: bool) {
        {
            let mut s = wr(self.slot(i));
            s.page = Some(page);
            s.held = false;
            if dirty && self.state(i).fetch_or(BM_DIRTY, Ordering::Release) & BM_DIRTY == 0 {
                io.count_usage(|u| u.dirtied += 1);
            }
        }
        self.wake(i);
        self.unpin(i);
    }

    /// Put back a page whose block is gone (its read failed, or it was
    /// dropped): the frame holds nothing after, and is unpinned.
    fn put_back_invalid(&self, i: usize, tag: Tag, page: Page) {
        self.drop_page(i, tag, page);
        self.wake(i);
        self.unpin(i);
    }

    /// [`Self::put_back_invalid`] without the wake and unpin.
    fn drop_page(&self, i: usize, tag: Tag, page: Page) {
        let mut part = wr(&self.parts[partition(&tag)].0);
        if part.get(&tag) == Some(&i) {
            part.remove(&tag);
        }
        let mut s = wr(self.slot(i));
        if s.tag == Some(tag) {
            s.tag = None;
        }
        s.page = Some(page);
        s.held = false;
        self.state(i)
            .fetch_and(!(BM_DIRTY | USAGE_MASK), Ordering::Release);
    }

    /// An I/O worker's half of [`Buffers::start_reads`]: read `run`'s
    /// pages (frames held for blocks `tag` on) with one vectored read and
    /// put each back, or drop it from its frame if it couldn't be read or
    /// fails its check (the scan then reads it again, which reports it).
    // matches src/backend/storage/buffer/bufmgr.c buffer_readv_complete
    fn complete_reads(&self, smgr: &Smgr, tag: Tag, mut run: Vec<(usize, Page)>) {
        let (rel, fork, blk) = tag;
        let got = {
            let mut bufs: Vec<&mut [u8; BLCKSZ]> = run.iter_mut().map(|(_, p)| &mut **p).collect();
            smgr.read_blocks(&rel, fork, blk, &mut bufs).unwrap_or(0)
        };
        self.jitter();
        // (all back, then one wake for the lot: `TerminateBufferIO` each)
        // The read's own pin goes before its page is published: a scan that
        // sees the page must not find that pin (buffer_readv_complete
        // unpins inside the completion, before the waiter wakes), else its
        // ConditionalLockBufferForCleanup fails and the opportunistic prune
        // is skipped. The scan holds a pin of its own on the frame meanwhile.
        let mut shards = 0u32;
        for (k, (v, page)) in run.into_iter().enumerate() {
            shards |= 1 << (v % IO_SHARDS);
            let t = (rel, fork, blk + k as u32);
            self.unpin(v);
            if k < got && page::verify(&page[..], t.2, self.checksums).is_ok() {
                let mut s = wr(self.slot(v));
                s.page = Some(page);
                s.held = false;
            } else {
                self.drop_page(v, t, page);
            }
        }
        fence(Ordering::SeqCst);
        for (k, w) in self.io.iter().enumerate() {
            if shards & (1 << k) != 0 {
                w.wake();
            }
        }
    }

    /// A block held without a frame is let go.
    fn forget_frameless(&self, tag: &Tag) {
        if lk(&self.frameless).remove(tag) {
            self.frameless_n.fetch_sub(1, Ordering::SeqCst);
            self.wake(partition(tag));
        }
    }

    /// `XLogFlush(lsn)` before a page write; during recovery (no WAL to
    /// write) `minRecoveryPoint` moves past `lsn` instead.
    fn flush_wal(&self, smgr: &Smgr, lsn: Lsn) -> Result<()> {
        // XLogFlush's `record <= LogwrtResult.Flush` without a lock (0
        // until WAL was written: never during recovery)
        if lsn <= self.wal_flushed.flushed.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut open = true;
        xlog::flush_upto(smgr, || {
            let mut g = lk(&self.wal);
            let Some(w) = g.as_mut() else {
                open = false;
                return Ok(xlog::Take::Done);
            };
            w.chunk_unless_flushed(lsn)
        })?;
        if open {
            return Ok(());
        }
        self.min_recovery.update(smgr, lsn)
    }

    /// Write a page with its checksum set (the WAL behind it flushed
    /// already); its file is fsynced at the next checkpoint.
    fn write_page(&self, smgr: &Smgr, (rel, fork, blk): Tag, p: &mut [u8; BLCKSZ]) -> Result<()> {
        if self.checksums && !page::is_new(&p[..]) {
            page::set_checksum(&mut p[..], blk);
        }
        smgr.write_block(&rel, fork, blk, p)?;
        lk(&self.unsynced).insert((rel, fork));
        Ok(())
    }

    /// `FlushBuffer` of frame `i` if it still holds `tag` and is dirty:
    /// WAL up to the page's LSN first, then the page; the frame is clean
    /// after. Whether it was written. `wait`: a page out for change is
    /// waited for (`SyncOneBuffer`'s share lock), else skipped.
    // matches src/backend/storage/buffer/bufmgr.c FlushBuffer
    fn flush_frame(&self, smgr: &Smgr, i: usize, tag: Tag, wait: bool) -> Result<bool> {
        loop {
            let lsn = {
                let s = rd(self.slot(i));
                if s.tag != Some(tag) {
                    return Ok(false);
                }
                if s.held {
                    if !wait {
                        return Ok(false);
                    }
                    drop(s);
                    self.wait_io(i, &tag);
                    continue;
                }
                if !self.dirty(i) {
                    return Ok(false);
                }
                xlog::page_lsn(&s.page.as_ref().unwrap()[..])
            };
            self.flush_wal(smgr, lsn)?;
            let mut s = wr(self.slot(i));
            if s.held || s.tag != Some(tag) || !self.dirty(i) {
                if wait && s.held {
                    continue;
                }
                return Ok(false);
            }
            let p = s.page.as_mut().unwrap();
            if xlog::page_lsn(&p[..]) != lsn {
                continue;
            }
            self.write_page(smgr, tag, p)?;
            self.state(i).fetch_and(!BM_DIRTY, Ordering::Release);
            return Ok(true);
        }
    }

    /// `ClockSweepTick` until an unpinned frame with no usage left, which
    /// comes back pinned; `None` once a whole round found every frame
    /// pinned ("no unpinned buffers available").
    // matches src/backend/storage/buffer/freelist.c StrategyGetBuffer
    fn sweep(&self) -> Option<usize> {
        let n = self.nbuffers();
        let mut tries = n;
        loop {
            let i = self.next_victim.fetch_add(1, Ordering::Relaxed) % n;
            let a = self.state(i);
            let mut s = a.load(Ordering::Relaxed);
            loop {
                if refcount(s) != 0 {
                    tries -= 1;
                    if tries == 0 {
                        return None;
                    }
                    break;
                }
                let (n2, found) = if usage(s) != 0 {
                    (s - USAGE_ONE, false)
                } else {
                    (s + REFCOUNT_ONE, true)
                };
                match a.compare_exchange_weak(s, n2, Ordering::Acquire, Ordering::Relaxed) {
                    Ok(_) if found => return Some(i),
                    Ok(_) => {
                        tries = n;
                        break;
                    }
                    Err(x) => s = x,
                }
            }
        }
    }

    /// `InvalidateVictimBuffer` of frame `i`, pinned by us: its block
    /// written out if dirty, then unmapped. `None` (and unpinned): someone
    /// else pinned or dirtied it meanwhile, pick another. Else whether it
    /// held a block, and if so whether that was written first.
    // matches src/backend/storage/buffer/bufmgr.c InvalidateVictimBuffer
    fn evict(&self, smgr: &Smgr, i: usize) -> Result<Option<Option<bool>>> {
        let mut wrote = false;
        // (the tag read first: a guard in the `if` would live through it)
        let tag = rd(self.slot(i)).tag;
        if self.dirty(i)
            && let Some(t) = tag
        {
            match self.flush_frame(smgr, i, t, false) {
                Ok(w) => wrote = w,
                Err(e) => {
                    self.unpin(i);
                    return Err(e);
                }
            }
        }
        loop {
            let Some(t) = rd(self.slot(i)).tag else {
                return Ok(Some(wrote.then_some(true)));
            };
            let mut part = wr(&self.parts[partition(&t)].0);
            let mut s = wr(self.slot(i));
            if s.tag != Some(t) {
                continue;
            }
            let st = self.state(i).load(Ordering::Acquire);
            if refcount(st) != 1 || st & BM_DIRTY != 0 || s.held {
                drop(s);
                drop(part);
                self.unpin(i);
                return Ok(None);
            }
            if part.get(&t) == Some(&i) {
                part.remove(&t);
            }
            s.tag = None;
            return Ok(Some(Some(wrote)));
        }
    }

    /// `GetVictimBuffer`: a frame holding nothing, pinned by us, from the
    /// running strategy's ring if it can be reused (usage count 1 at
    /// most), else the clock sweep's. `None`: every frame is pinned.
    // matches src/backend/storage/buffer/bufmgr.c GetVictimBuffer
    fn victim(&self, io: &SessionIo, smgr: &Smgr, st: &Strategy) -> Result<Option<usize>> {
        let ring = match st.has.load(Ordering::Acquire) {
            false => None,
            true => lk(&st.ring).as_mut().map(|r| {
                r.cur = (r.cur + 1) % r.slots.len();
                (r.ctx, r.cur, r.slots[r.cur])
            }),
        };
        // GetBufferFromRing
        if let Some((ctx, _, Some(b))) = ring {
            let a = self.state(b);
            let s = a.load(Ordering::Relaxed);
            // (StrategyRejectBuffer: a bulk read leaves a dirty frame to
            // the sweep rather than write it)
            // ponytail: stock rejects only when writing it needs a WAL flush
            if refcount(s) == 0
                && usage(s) <= 1
                && !(ctx == 0 && s & BM_DIRTY != 0)
                && a.compare_exchange(s, s + REFCOUNT_ONE, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
            {
                let w = io.wait.start(crate::wait_event::DATA_FILE_WRITE);
                let ev = self.evict(smgr, b)?;
                drop(w);
                match ev {
                    Some(Some(w)) => {
                        let c = &mut lk(&self.counters).ctx[ctx];
                        c.writes += w as u64;
                        c.reuses += 1;
                        return Ok(Some(b));
                    }
                    // held nothing: take the sweep's
                    Some(None) => self.unpin(b),
                    None => {}
                }
            }
        }
        loop {
            let Some(i) = self.sweep() else {
                return Ok(None);
            };
            let w = io.wait.start(crate::wait_event::DATA_FILE_WRITE);
            let ev = self.evict(smgr, i)?;
            drop(w);
            let Some(ev) = ev else {
                continue;
            };
            match ring {
                Some((ctx, slot, _)) => {
                    let c = &mut lk(&self.counters).ctx[ctx];
                    c.evictions += ev.is_some() as u64;
                    c.writes += (ev == Some(true)) as u64;
                    if let Some(r) = lk(&st.ring).as_mut() {
                        r.slots[slot] = Some(i);
                    }
                }
                None => {
                    let [e, w] = &self.sweep_evictions;
                    e.fetch_add(ev.is_some() as u64, Ordering::Relaxed);
                    w.fetch_add((ev == Some(true)) as u64, Ordering::Relaxed);
                }
            }
            if ev == Some(true) {
                io.count_usage(|u| u.written += 1);
            }
            return Ok(Some(i));
        }
    }

    /// A frame for `tag` (`BufferAlloc`): a victim, mapped to it and held
    /// for us (pinned, usage count 1). `Err(j)`: frame `j` holds it
    /// already (pinned for us). `Ok(None)`: every frame is pinned; then
    /// `register` says we hold the block without a frame (others wait
    /// for it in [`Self::frameless`]). Waits for a block another pool
    /// holds without a frame.
    // matches src/backend/storage/buffer/bufmgr.c BufferAlloc
    fn alloc(
        &self,
        io: &SessionIo,
        smgr: &Smgr,
        tag: Tag,
        register: bool,
        st: &Strategy,
    ) -> Result<std::result::Result<Option<(usize, Page)>, usize>> {
        let (v, mut part) = loop {
            let v = self.victim(io, smgr, st)?;
            let part = wr(&self.parts[partition(&tag)].0);
            if let Some(&j) = part.get(&tag) {
                self.pin(j, st.ctx().is_some());
                drop(part);
                if let Some(v) = v {
                    self.unpin(v);
                }
                return Ok(Err(j));
            }
            if self.frameless_n.load(Ordering::SeqCst) != 0 && lk(&self.frameless).contains(&tag) {
                drop(part);
                if let Some(v) = v {
                    self.unpin(v);
                }
                self.wait_frameless(&tag);
                continue;
            }
            match v {
                Some(v) => break (v, part),
                None => {
                    if register && lk(&self.frameless).insert(tag) {
                        self.frameless_n.fetch_add(1, Ordering::SeqCst);
                    }
                    return Ok(Ok(None));
                }
            }
        };
        part.insert(tag, v);
        let page = {
            let mut s = wr(self.slot(v));
            s.tag = Some(tag);
            s.held = true;
            s.page.take().unwrap_or_else(new_page)
        };
        let a = self.state(v);
        let mut s = a.load(Ordering::Relaxed);
        while let Err(x) = a.compare_exchange_weak(
            s,
            (s & !USAGE_MASK) | USAGE_ONE,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            s = x;
        }
        Ok(Ok(Some((v, page))))
    }

    /// Read `tag` in (`ReadBuffer`'s miss path): see [`Loaded`].
    /// `register`: see [`Self::alloc`].
    fn load(&self, io: &SessionIo, smgr: &Smgr, tag: Tag, register: bool) -> Result<Loaded> {
        let (idx, mut page) = match self.alloc(io, smgr, tag, register, &io.ring)? {
            Err(j) => return Ok(Loaded::Mapped(j)),
            Ok(Some((v, p))) => (Some(v), p),
            Ok(None) => (None, new_page()),
        };
        if let Some(c) = io.ring_ctx() {
            lk(&self.counters).ctx[c].reads += 1;
        }
        io.count_usage(|u| u.reads += 1);
        let (rel, fork, blk) = tag;
        let w = io.wait.start(crate::wait_event::DATA_FILE_READ);
        let r = smgr.read_block_in(Some(&io.files), &rel, fork, blk, &mut page);
        drop(w);
        if let Err(e) = r {
            match idx {
                Some(v) => self.put_back_invalid(v, tag, page),
                None => self.forget_frameless(&tag),
            }
            return Err(e);
        }
        let ok = io.verify_read(&mut page, tag, self.checksums);
        Ok(Loaded::Fresh { idx, page, ok })
    }

    /// `StartReadBuffers` + `WaitReadBuffers` of a read stream: block
    /// `tag` and up to `ahead` blocks after it that aren't in the pool,
    /// read in with one vectored read, through `st`'s ring. Their frames
    /// come back pinned in block order, `tag`'s first; a read-ahead block
    /// that fails its check is dropped silently (read again when reached,
    /// which reports it). `None`: every frame is pinned, or someone else
    /// read `tag` in meanwhile (its frame pinned in `.1`, a hit).
    // matches src/backend/storage/buffer/bufmgr.c StartReadBuffersImpl
    fn load_run(
        &self,
        io: &SessionIo,
        smgr: &Smgr,
        tag: Tag,
        ahead: u32,
        st: &Strategy,
    ) -> Result<std::result::Result<Vec<usize>, Option<usize>>> {
        let (rel, fork, blk) = tag;
        let mut run = match self.alloc(io, smgr, tag, false, st)? {
            Err(j) => return Ok(Err(Some(j))),
            Ok(None) => return Ok(Err(None)),
            Ok(Some(f)) => vec![f],
        };
        // (one segment's blocks; a block someone holds without a frame
        // ends the run, as it may wait for ours)
        let ahead = ahead.min(crate::RELSEG_SIZE - 1 - blk % crate::RELSEG_SIZE);
        for b in blk + 1..=blk + ahead {
            let t = (rel, fork, b);
            if self.frameless_n.load(Ordering::SeqCst) != 0 || self.mapped(&t).is_some() {
                break;
            }
            match self.alloc(io, smgr, t, false, st)? {
                Ok(Some(f)) => run.push(f),
                Ok(None) => break,
                Err(j) => {
                    self.unpin(j);
                    break;
                }
            }
        }
        let w = io.wait.start(crate::wait_event::DATA_FILE_READ);
        let r = {
            let mut bufs: Vec<&mut [u8; BLCKSZ]> = run.iter_mut().map(|(_, p)| &mut **p).collect();
            smgr.read_blocks_in(Some(&io.files), &rel, fork, blk, &mut bufs)
        };
        drop(w);
        let got = match r {
            Ok(n) => n,
            Err(e) => {
                for (k, (v, page)) in run.into_iter().enumerate() {
                    self.put_back_invalid(v, (rel, fork, blk + k as u32), page);
                }
                return Err(e);
            }
        };
        let ctx = st.ctx();
        let mut frames = Vec::with_capacity(got);
        for (k, (v, mut page)) in run.into_iter().enumerate() {
            let t = (rel, fork, blk + k as u32);
            let ok = k < got
                && match k {
                    0 => io.verify_read(&mut page, t, self.checksums),
                    _ => !frames.is_empty() && page::verify(&page[..], t.2, self.checksums).is_ok(),
                };
            if !ok {
                self.put_back_invalid(v, t, page);
                continue;
            }
            if let Some(c) = ctx {
                lk(&self.counters).ctx[c].reads += 1;
            }
            io.count_usage(|u| u.reads += 1);
            self.pin_raw(v);
            self.put_back(io, v, page, false);
            if frames.len() == k {
                frames.push(v);
            } else {
                self.unpin(v); // after a gap: not consecutive
            }
        }
        if frames.is_empty() {
            return Err(invalid_page(&rel, fork, blk));
        }
        Ok(Ok(frames))
    }

    /// `ReadBuffer` + share lock of a shared block, copied into `buf`:
    /// whether it was in the pool, and whether it passed the check a scan
    /// makes (else `buf` has it, and it isn't kept).
    fn read(
        &self,
        io: &SessionIo,
        smgr: &Smgr,
        tag: Tag,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<(bool, bool)> {
        self.read_with(io, smgr, tag, &mut |p| buf.copy_from_slice(p))
    }

    /// [`Self::read`] handing the page to `f` (once, under the frame's
    /// share lock when it was in the pool) instead of copying it.
    fn read_with(
        &self,
        io: &SessionIo,
        smgr: &Smgr,
        tag: Tag,
        f: &mut dyn FnMut(&[u8; BLCKSZ]),
    ) -> Result<(bool, bool)> {
        let ring = io.ring_ctx();
        /// Unpins when dropped: a panic in `f` leaves no pin behind.
        struct Pinned<'a>(&'a Shared, usize);
        impl Drop for Pinned<'_> {
            fn drop(&mut self) {
                self.0.unpin(self.1);
            }
        }
        loop {
            let (i, hit) = match self.lookup_pin(&tag, ring.is_some()) {
                Some(i) => (i, true),
                None => match self.load(io, smgr, tag, false)? {
                    Loaded::Mapped(j) => (j, true),
                    // back in its frame first, so `f` reads it there
                    Loaded::Fresh {
                        idx: Some(v),
                        page,
                        ok: true,
                    } => {
                        self.pin_raw(v);
                        self.put_back(io, v, page, false);
                        (v, false)
                    }
                    Loaded::Fresh { idx, page, ok } => {
                        f(&page);
                        match idx {
                            Some(v) if ok => self.put_back(io, v, page, false),
                            Some(v) => self.put_back_invalid(v, tag, page),
                            None => {}
                        }
                        return Ok((false, ok));
                    }
                },
            };
            let pin = Pinned(self, i);
            let done = {
                let s = rd(self.slot(i));
                if s.tag != Some(tag) {
                    false
                } else if s.held {
                    drop(s);
                    self.wait_io(i, &tag);
                    false
                } else {
                    f(s.page.as_ref().unwrap());
                    true
                }
            };
            drop(pin);
            if done {
                // (one hit for the access, however many waits it took;
                // after a failed read of someone else's, ours counts
                // the read instead, as WaitReadBuffers' retry does)
                if hit {
                    self.count_hit(io, ring);
                }
                self.jitter();
                return Ok((hit, true));
            }
        }
    }

    /// `RelationGetNumberOfBlocks`, counting extensions not yet on disk;
    /// through `io`'s cache of size cells if given.
    fn nblocks(
        &self,
        io: Option<&SessionIo>,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
    ) -> Result<u32> {
        let load = || self.nblocks_cell(smgr, rel, fork);
        let get = |n: &AtomicU32| n.load(Ordering::SeqCst);
        if let Some(r) = io.and_then(|io| io.sizes.with(&self.nblocks_gen, (rel, fork), load, get))
        {
            return r;
        }
        if let Some(n) = rd(&self.nblocks).get(&(rel, fork)) {
            return Ok(get(n));
        }
        let n = self.nblocks_cell(smgr, rel, fork)?;
        Ok(get(&n))
    }

    /// The cell of a fork's size, made from the file's if there is none.
    fn nblocks_cell(&self, smgr: &Smgr, rel: RelFileLocator, fork: Fork) -> Result<Arc<AtomicU32>> {
        if let Some(n) = rd(&self.nblocks).get(&(rel, fork)) {
            return Ok(n.clone());
        }
        // Looked up and stored under one lock, so a checkpoint forgetting
        // the sizes can't leave one read before its writes behind.
        let mut m = wr(&self.nblocks);
        if let Some(n) = m.get(&(rel, fork)) {
            return Ok(n.clone());
        }
        let n = if fork != Fork::Main && !smgr.exists(&rel, fork) {
            0
        } else {
            smgr.nblocks(&rel, fork)?
        };
        let n = Arc::new(AtomicU32::new(n));
        m.insert((rel, fork), n.clone());
        Ok(n)
    }

    fn set_nblocks(&self, rel: RelFileLocator, fork: Fork, n: u32) {
        let mut m = wr(&self.nblocks);
        match m.get(&(rel, fork)) {
            Some(c) => c.store(n, Ordering::SeqCst),
            None => drop(m.insert((rel, fork), Arc::new(AtomicU32::new(n)))),
        }
    }

    /// Drop the size cells `drop` picks.
    fn forget_nblocks(&self, drop: impl Fn(&(RelFileLocator, Fork)) -> bool) {
        let mut m = wr(&self.nblocks);
        self.nblocks_gen.bump();
        m.retain(|t, _| !drop(t));
    }

    /// `RelationNeedsWAL` for a relation's files: not temporary, and not
    /// unlogged (an unlogged relation has an init fork, which is logged).
    fn needs_wal(&self, smgr: &Smgr, rel: RelFileLocator, fork: Fork) -> bool {
        if rel.backend.is_some() {
            return false;
        }
        if fork == Fork::Init {
            return true;
        }
        if let Some(&l) = rd(&self.logged).get(&rel) {
            return l;
        }
        let l = !smgr.exists(&rel, Fork::Init);
        wr(&self.logged).insert(rel, l);
        l
    }

    /// Unmap the blocks `drop` picks: their frames, still holding them.
    fn unmap_where(&self, drop: &impl Fn(&Tag) -> bool) -> Vec<(Tag, usize)> {
        let mut gone = Vec::new();
        for p in &self.parts {
            wr(&p.0).retain(|t, &mut i| {
                if drop(t) {
                    gone.push((*t, i));
                    return false;
                }
                true
            });
        }
        gone
    }

    /// Unmap the blocks of `rel` below `sizes[fork]`, one lookup each
    /// (`FindAndDropRelationBuffers`).
    fn unmap_blocks(&self, rel: RelFileLocator, sizes: &[(Fork, u32)]) -> Vec<(Tag, usize)> {
        let mut gone = Vec::new();
        for &(fork, n) in sizes {
            for b in 0..n {
                let tag = (rel, fork, b);
                if let Some(i) = wr(&self.parts[partition(&tag)].0).remove(&tag) {
                    gone.push((tag, i));
                }
            }
        }
        gone
    }

    /// Forget what frames unmapped by [`Self::unmap_where`] hold,
    /// unwritten (`InvalidateBuffer`), once no one has them out.
    fn invalidate(&self, gone: Vec<(Tag, usize)>) {
        for (t, i) in gone {
            loop {
                let mut s = wr(self.slot(i));
                if s.tag != Some(t) {
                    break;
                }
                if s.held {
                    drop(s);
                    self.wait_io(i, &t);
                    continue;
                }
                s.tag = None;
                self.state(i)
                    .fetch_and(!(BM_DIRTY | USAGE_MASK), Ordering::Release);
                break;
            }
        }
    }

    /// The frames holding dirty blocks `pick` picks, or blocks out for
    /// change (maybe dirty when back), by block.
    fn dirty_frames(&self, pick: &impl Fn(&Tag) -> bool) -> Vec<(Tag, usize)> {
        let mut v: Vec<(Tag, usize)> = (0..self.nbuffers())
            .filter_map(|i| {
                let s = rd(self.slot(i));
                let t = s.tag?;
                ((s.held || self.dirty(i)) && pick(&t)).then_some((t, i))
            })
            .collect();
        v.sort_by_key(|(t, _)| (t.0.spc, t.0.db, t.0.rel, t.1 as u8, t.2));
        v
    }

    /// Forget what the frames hold (after crash recovery, whose blocks
    /// are all written), keeping their memory.
    fn reset(&mut self, wal: SharedWal) {
        for d in &mut self.desc {
            *d.state.get_mut() = 0;
            let s = d.slot.get_mut().unwrap_or_else(|e| e.into_inner());
            s.tag = None;
            s.held = false;
        }
        for p in &mut self.parts {
            p.0.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        }
        *self.next_victim.get_mut() = 0;
        *self.counters.get_mut().unwrap_or_else(|e| e.into_inner()) = IoCounters::default();
        self.sweep_evictions = Default::default();
        self.forget_nblocks(|_| true);
        self.logged
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.logged_gen.fetch_add(1, Ordering::SeqCst);
        *self.writer.get_mut().unwrap_or_else(|e| e.into_inner()) = true;
        self.wal = wal;
    }
}

/// A page a [`Pool`] took out of its frame (`idx`; `None`: every frame
/// was pinned, so it has none and is written out when let go).
struct Held {
    idx: Option<usize>,
    page: Page,
    dirty: bool,
    /// Changed in place ([`Pool::held_mut`]) since its last record, with
    /// no copy kept to compare: logged as an image if no record covers
    /// it by the time it is let go.
    unlogged: bool,
}

/// The pages a [`Pool`] holds, by tag: a few (the usual one or two of an
/// index insert) found by a scan of the Vec, with no hashing; past
/// [`HeldMap::FEW`] a map of positions as well (bulk writes hold many).
#[derive(Default)]
struct HeldMap {
    v: Vec<(Tag, Held)>,
    /// Position in `v` by tag, kept once `v` outgrew `FEW` (else empty).
    pos: TagMap<Tag, usize>,
}

impl HeldMap {
    const FEW: usize = 8;

    fn find(&self, tag: &Tag) -> Option<usize> {
        if self.pos.is_empty() {
            self.v.iter().position(|(t, _)| t == tag)
        } else {
            self.pos.get(tag).copied()
        }
    }
    fn len(&self) -> usize {
        self.v.len()
    }
    fn capacity(&self) -> usize {
        self.v.capacity().max(self.pos.capacity())
    }
    fn contains_key(&self, tag: &Tag) -> bool {
        self.find(tag).is_some()
    }
    fn get(&self, tag: &Tag) -> Option<&Held> {
        self.find(tag).map(|i| &self.v[i].1)
    }
    fn get_mut(&mut self, tag: &Tag) -> Option<&mut Held> {
        self.find(tag).map(|i| &mut self.v[i].1)
    }
    /// `h` held as `tag`, which isn't yet.
    fn insert_new(&mut self, tag: Tag, h: Held) -> &mut Held {
        self.v.push((tag, h));
        let n = self.v.len();
        if !self.pos.is_empty() {
            self.pos.insert(tag, n - 1);
        } else if n > Self::FEW {
            self.pos = self
                .v
                .iter()
                .enumerate()
                .map(|(i, (t, _))| (*t, i))
                .collect();
        }
        &mut self.v[n - 1].1
    }
    fn remove(&mut self, tag: &Tag) -> Option<Held> {
        let i = self.find(tag)?;
        let (_, h) = self.v.swap_remove(i);
        if !self.pos.is_empty() {
            self.pos.remove(tag);
            if let Some((moved, _)) = self.v.get(i) {
                self.pos.insert(*moved, i);
            }
        }
        Some(h)
    }
    fn keys(&self) -> impl Iterator<Item = &Tag> {
        self.v.iter().map(|(t, _)| t)
    }
    fn iter(&self) -> impl Iterator<Item = (&Tag, &Held)> {
        self.v.iter().map(|(t, h)| (t, h))
    }
    /// Take out the pages `pick` picks.
    fn extract_where(&mut self, pick: impl Fn(&Tag) -> bool) -> Vec<(Tag, Held)> {
        let (out, keep) = std::mem::take(&mut self.v)
            .into_iter()
            .partition(|(t, _)| pick(t));
        self.v = keep;
        self.pos.clear();
        if self.v.len() > Self::FEW {
            self.pos = self
                .v
                .iter()
                .enumerate()
                .map(|(i, (t, _))| (*t, i))
                .collect();
        }
        out
    }
}

impl std::ops::Index<&Tag> for HeldMap {
    type Output = Held;
    fn index(&self, tag: &Tag) -> &Held {
        self.get(tag).expect("a held page")
    }
}

/// One connection's use of the pool: the pages it holds for change (out
/// of their frames, pinned: their exclusive content locks), its
/// session's local buffers while it uses them, and for a
/// [`Buffers::lock`] pool the writer lock.
pub struct Pool {
    sh: Arc<Shared>,
    io: Arc<SessionIo>,
    /// Made by [`Buffers::lock`]: changes take the writer lock.
    global: bool,
    /// Holds the writer lock.
    writer: bool,
    /// Made by [`Buffers::share`]: for reading.
    share: bool,
    /// The local buffers of the session (proc number) this pool took
    /// them for, and the I/O done on them since.
    local: RefCell<Option<(u32, Box<LocalBuffers>)>>,
    local_io: RefCell<LocalCounters>,
    held: HeldMap,
    /// Pages handed out for change under the current guard, with their
    /// content as of then or as last logged (`None`: a new block).
    touched: TagMap<Tag, Option<Page>>,
    /// Relations whose touched pages are logged as standard pages, holes
    /// left out whatever they hold (`log_newpage_range`'s `page_std`).
    std_pages: FastSet<RelFileLocator>,
    /// Extending under a `BulkInsertState` (BAS_BULKWRITE), for the
    /// extends' I/O context.
    pub(crate) bulk: bool,
    /// The bytes of the record [`Buffers::log`] assembles (room reused).
    rec_buf: Vec<u8>,
    /// The last relation [`Self::needs_wal`] answered for (not its init
    /// fork), the answer, and [`Shared::logged_gen`] as of then (kept
    /// for the session's next pool with the maps).
    wal_rel: Option<(RelFileLocator, bool, u64)>,
}

impl Pool {
    /// Heap line pointers that index entries pointed at are about to
    /// become `LP_UNUSED` (VACUUM's second heap pass, or its redo): bump
    /// [`Buffers::tids_recycled`] before the page (and its map bit) is
    /// changed.
    pub(crate) fn note_tids_recycled(&self) {
        self.sh.recycled.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.release();
    }
}

/// A guard on the pool. Dropping it logs the pages changed under it that
/// no record covered (see the module doc) and lets them go.
pub struct PoolGuard<'a> {
    pool: Pool,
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
    /// covered (what dropping it does), so later records follow them, and
    /// let them go.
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
        let ours = |t: &Tag| t.0 == rel && fork.is_none_or(|x| x == t.1);
        let n = self.pool.write_frames(smgr, &ours, &mut |_| ())?;
        let mut c = lk(&self.pool.sh.counters);
        c.extends = c.extends.saturating_sub(n);
        drop(c);
        self.pool.drop_where(ours);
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
        let mut buf: Page = new_page();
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
        self.pool.release();
    }
}

impl Pool {
    /// `global`: a [`Buffers::lock`] pool; `share`: a [`Buffers::share`]
    /// one.
    fn new(sh: Arc<Shared>, io: Arc<SessionIo>, global: bool, share: bool) -> Pool {
        if global {
            sh.acquire_writer();
        }
        let (held, touched, rec_buf, wal_rel) = match io.spare.0.try_lock() {
            Ok(mut m) if !share => std::mem::take(&mut *m),
            _ => Default::default(),
        };
        Pool {
            sh,
            io,
            global,
            writer: global,
            share,
            local: RefCell::new(None),
            local_io: RefCell::default(),
            held,
            touched,
            std_pages: FastSet::default(),
            bulk: false,
            rec_buf,
            wal_rel,
        }
    }

    /// Session `b`'s local buffers (taken out of the shared table for
    /// this pool's life: no other pool of the session can use them
    /// meanwhile), the counters for I/O on them, and the session's I/O
    /// state (what a read of a damaged page needs).
    fn local_mut(&mut self, b: u32) -> (&mut LocalBuffers, &mut LocalCounters, &SessionIo) {
        let sh = &self.sh;
        let l = self.local.get_mut();
        if let Some((x, lb)) = l.take_if(|(x, _)| *x != b) {
            sh.put_local(x, lb);
        }
        let (_, lb) = l.get_or_insert_with(|| (b, sh.take_local(b)));
        (&mut **lb, self.local_io.get_mut(), &self.io)
    }

    /// [`Self::local_mut`] through a shared reference.
    fn with_local<R>(
        &self,
        b: u32,
        f: impl FnOnce(&mut LocalBuffers, &mut LocalCounters) -> R,
    ) -> R {
        let sh = &self.sh;
        let mut l = self.local.borrow_mut();
        if let Some((x, lb)) = l.take_if(|(x, _)| *x != b) {
            sh.put_local(x, lb);
        }
        let (_, lb) = l.get_or_insert_with(|| (b, sh.take_local(b)));
        f(lb, &mut self.local_io.borrow_mut())
    }

    /// About to change shared pages: a [`Buffers::lock`] pool takes the
    /// writer lock if need be.
    fn need_writer(&mut self) {
        debug_assert!(!self.share, "a change through a read-only pool guard");
        if self.global && !self.writer {
            self.sh.acquire_writer();
            self.writer = true;
        }
    }

    /// Put back every page held and the local buffers, then let the
    /// writer lock go.
    fn release(&mut self) {
        self.return_held();
        // (a pool's maps that grew big are not kept; nor none: a second
        // release would put back empty ones over the spare)
        if !self.share
            && (self.held.capacity() | self.touched.capacity()) != 0
            && self.held.capacity() <= 16
            && self.touched.capacity() <= 16
            && let Ok(mut m) = self.io.spare.0.try_lock()
        {
            self.touched.clear();
            // (a full-page image record's room is kept, not a bigger one)
            let mut buf = std::mem::take(&mut self.rec_buf);
            if buf.capacity() > 4 * BLCKSZ {
                buf = Vec::new();
            }
            *m = (
                std::mem::take(&mut self.held),
                std::mem::take(&mut self.touched),
                buf,
                self.wal_rel,
            );
        }
        if let Some((b, lb)) = self.local.get_mut().take() {
            self.sh.put_local(b, lb);
        }
        let io = std::mem::take(self.local_io.get_mut());
        if io.reads + io.writes + io.extends + io.hits + io.evictions + io.dirtied > 0 {
            // (ExtendBufferedRelLocal counts the new block written)
            self.io.count_usage(|u| {
                u.local_hits += io.hits;
                u.local_reads += io.reads;
                u.local_dirtied += io.dirtied;
                u.local_written += io.writes + io.extends;
            });
            let mut c = lk(&self.sh.local_counters);
            c.reads += io.reads;
            c.writes += io.writes;
            c.extends += io.extends;
            c.hits += io.hits;
            c.evictions += io.evictions;
        }
        if std::mem::take(&mut self.writer) {
            self.sh.release_writer();
        }
    }

    /// Put back the pages taken out of their frames.
    fn return_held(&mut self) {
        self.return_held_where(&|_| true);
    }

    /// Put back the pages `pick` picks (`UnlockReleaseBuffer`); one with
    /// no frame is written out now if dirty (an eviction).
    fn return_held_where(&mut self, pick: &dyn Fn(&Tag) -> bool) {
        if self.held.len() <= 1 {
            // (no Vec for the usual one page)
            let first = self.held.keys().next().copied();
            if let Some(t) = first
                && pick(&t)
            {
                self.return_one(t);
            }
            return;
        }
        let tags: Vec<Tag> = self.held.keys().filter(|t| pick(t)).copied().collect();
        for tag in tags {
            self.return_one(tag);
        }
    }

    /// Put back block `tag` if held ([`Self::return_held_where`] of one).
    fn return_one(&mut self, tag: Tag) {
        let Some(h) = self.held.remove(&tag) else {
            return;
        };
        match h.idx {
            Some(i) => self.sh.put_back(&self.io, i, h.page, h.dirty),
            None => {
                let sh = &self.sh;
                if h.dirty {
                    let mut p = h.page;
                    // A page that can't be written has no frame to
                    // stay in (stock errors earlier: "no unpinned
                    // buffers available"): PANIC, so no checkpoint
                    // passes it and crash recovery restores it.
                    // ponytail: readers see the old page until the
                    // server restarts (no PANIC crash-restart yet).
                    let lsn = xlog::page_lsn(&p[..]);
                    if let Err(e) = (sh.flush_wal(&sh.smgr, lsn))
                        .and_then(|()| sh.write_page(&sh.smgr, tag, &mut p))
                    {
                        panic(&sh.wal, e);
                    }
                    let mut c = lk(&sh.counters);
                    c.evictions += 1;
                    c.evict_writes += 1;
                }
                sh.forget_frameless(&tag);
            }
        }
    }

    /// Whether this pool holds block `tag` for change (a temporary
    /// relation's block always: it needs no lock).
    pub(crate) fn holds(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        rel.backend.is_some() || self.held.contains_key(&(rel, fork, blk))
    }

    /// `IsBufferCleanupOK` of a block held for change: no one else has
    /// its frame pinned (`pins`: the pins of ours on it besides the hold,
    /// as [`Buffers::pin_frame`] gave). A temporary relation's block
    /// always; one held without a frame never.
    pub(crate) fn cleanup_ok(&self, rel: RelFileLocator, fork: Fork, blk: u32, pins: u32) -> bool {
        if rel.backend.is_some() {
            return true;
        }
        match self.held.get(&(rel, fork, blk)) {
            Some(Held { idx: Some(i), .. }) => {
                refcount(self.sh.state(*i).load(Ordering::Acquire)) == 1 + pins
            }
            _ => false,
        }
    }

    /// Let go of a block held for change that has no unlogged change
    /// (unlogged hints such as the FSM's, or a new page still zero);
    /// false (and kept) if it has one. Temporary relations' blocks have
    /// no lock to let go.
    pub(crate) fn unlock_unlogged(&mut self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        let tag = (rel, fork, blk);
        if rel.backend.is_some() || !self.held.contains_key(&tag) {
            return true;
        }
        if self.has_unlogged(rel, fork, blk) {
            return false;
        }
        self.touched.remove(&tag);
        self.return_one(tag);
        true
    }

    /// `smgrzeroextend` by one block: a zero block written out at the
    /// end of `fork`, left in the pool clean, as stock's FSM extension
    /// leaves it (its first hint then dirties it). Its block number.
    pub(crate) fn extend_zero(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
    ) -> Result<u32> {
        let (b, _) = self.extend(smgr, rel, fork, |_| {})?;
        let tag = (rel, fork, b);
        if rel.backend.is_none() {
            self.touched.remove(&tag);
            let h = self.held.get_mut(&tag).unwrap();
            self.sh.write_page(smgr, tag, &mut h.page)?;
            h.dirty = false;
            self.return_one(tag);
        }
        Ok(b)
    }

    /// Take block `tag` out of its frame for change (`ReadBuffer` +
    /// `LockBuffer(BUFFER_LOCK_EXCLUSIVE)`), read in if need be and
    /// checked like a scan checks it; `new`: a block being added, whose
    /// content the caller sets.
    fn hold(&mut self, smgr: &Smgr, tag: Tag, new: bool) -> Result<&mut Held> {
        if let Some(i) = self.held.find(&tag) {
            return Ok(&mut self.held.v[i].1);
        }
        let h = Self::take(&self.sh, &self.io, smgr, tag, new, false)?;
        Ok(self.held.insert_new(tag, h.expect("waited for it")))
    }

    /// Take `tag` out of its frame: [`Self::hold`]'s work. `nowait`
    /// (`ConditionalLockBuffer`): `None` if someone else has it out.
    fn take(
        sh: &Shared,
        io: &Arc<SessionIo>,
        smgr: &Smgr,
        tag: Tag,
        new: bool,
        nowait: bool,
    ) -> Result<Option<Held>> {
        let ring = io.ring_ctx().is_some();
        // one hit per access, not one per wait for the frame's lock
        let mut hit = false;
        let mut count_hit = || {
            if !std::mem::replace(&mut hit, true) {
                io.hits.fetch_add(1, Ordering::Relaxed);
            }
        };
        loop {
            let i = match sh.lookup_pin(&tag, ring) {
                Some(i) => {
                    count_hit();
                    i
                }
                None if new => match sh.alloc(io, smgr, tag, true, &io.ring)? {
                    Err(j) => j,
                    Ok(Some((v, page))) => {
                        return Ok(Some(Held {
                            idx: Some(v),
                            page,
                            dirty: true,
                            unlogged: false,
                        }));
                    }
                    Ok(None) => {
                        return Ok(Some(Held {
                            idx: None,
                            page: new_page(),
                            dirty: true,
                            unlogged: false,
                        }));
                    }
                },
                None => match sh.load(io, smgr, tag, true)? {
                    Loaded::Mapped(j) => {
                        count_hit();
                        j
                    }
                    Loaded::Fresh { idx, page, ok } => {
                        if !ok {
                            match idx {
                                Some(v) => sh.put_back_invalid(v, tag, page),
                                None => sh.forget_frameless(&tag),
                            }
                            return Err(invalid_page(&tag.0, tag.1, tag.2));
                        }
                        return Ok(Some(Held {
                            idx,
                            page,
                            dirty: false,
                            unlogged: false,
                        }));
                    }
                },
            };
            let mut s = wr(sh.slot(i));
            if s.tag != Some(tag) {
                drop(s);
                sh.unpin(i);
                continue;
            }
            if s.held {
                drop(s);
                if nowait {
                    sh.unpin(i);
                    return Ok(None);
                }
                sh.wait_io(i, &tag);
                sh.unpin(i);
                continue;
            }
            let page = s.page.take().expect("a frame holding a block has its page");
            s.held = true;
            return Ok(Some(Held {
                idx: Some(i),
                page,
                dirty: new,
                unlogged: false,
            }));
        }
    }

    /// `LockBuffer(BUFFER_LOCK_EXCLUSIVE)` without dirtying: block `blk`
    /// held for change from now on (a temporary relation's needs no
    /// lock), checked like a scan checks it.
    pub fn lock_page(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Result<&[u8; BLCKSZ]> {
        if rel.backend.is_some() {
            return self.page(smgr, false, rel, fork, blk).map(|p| &*p);
        }
        self.need_writer();
        Ok(&self.hold(smgr, (rel, fork, blk), false)?.page)
    }

    /// [`Self::lock_page`] if no one else holds the block
    /// (`ConditionalLockBuffer`), else `None`.
    pub fn try_lock_page(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Result<Option<&[u8; BLCKSZ]>> {
        let tag = (rel, fork, blk);
        if rel.backend.is_some() || self.held.contains_key(&tag) {
            return self.lock_page(smgr, rel, fork, blk).map(Some);
        }
        self.need_writer();
        match Self::take(&self.sh, &self.io, smgr, tag, false, true)? {
            None => Ok(None),
            Some(h) => Ok(Some(&self.held.insert_new(tag, h).page)),
        }
    }

    /// `RelationGetNumberOfBlocks`, counting extensions not yet on disk.
    pub fn nblocks(&mut self, smgr: &Smgr, rel: RelFileLocator, fork: Fork) -> Result<u32> {
        self.sh.nblocks(Some(&self.io), smgr, rel, fork)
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
            let checksums = self.sh.checksums;
            let (lb, io, sio) = self.local_mut(b);
            return lb.page(smgr, checksums, io, sio, tag);
        }
        self.need_writer();
        self.hold(smgr, tag, false)?;
        let h = self.held.get_mut(&tag).unwrap();
        h.dirty = true;
        (self.touched)
            .entry(tag)
            .or_insert_with(|| Some(copy_page(&h.page)));
        Ok(&mut h.page)
    }

    /// A page to change in place for a change its own record covers
    /// (`ReadBuffer` + exclusive lock + `MarkBufferDirty` in a critical
    /// section): unlike [`Self::page`] no copy is kept to find unlogged
    /// changes by, so the caller logs the change ([`Buffers::log`]) before
    /// letting the block go; if it doesn't (an error came first) the page
    /// is logged whole when let go, as an image. Disk pages are checked
    /// like a scan checks them.
    pub fn held_mut(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Result<&mut [u8; BLCKSZ]> {
        if let Some(b) = rel.backend {
            let checksums = self.sh.checksums;
            let (lb, io, sio) = self.local_mut(b);
            return lb.page(smgr, checksums, io, sio, (rel, fork, blk));
        }
        self.need_writer();
        let h = self.hold(smgr, (rel, fork, blk), false)?;
        h.dirty = true;
        h.unlogged = true;
        Ok(&mut h.page)
    }

    /// The page of a shared block held for change under this guard.
    fn frame_of(&mut self, tag: &Tag) -> Option<&mut [u8; BLCKSZ]> {
        self.held.get_mut(tag).map(|h| &mut *h.page)
    }

    /// `MarkBufferDirty` without a record: the change to a block made under
    /// the current guard is not to be logged (nextval's unlogged fetches).
    pub fn skip_wal(&mut self, rel: RelFileLocator, fork: Fork, blk: u32) {
        let tag = (rel, fork, blk);
        self.touched.remove(&tag);
        if let Some(h) = self.held.get_mut(&tag) {
            h.unlogged = false;
        }
    }

    /// Whether a block was changed under the current guard and not logged
    /// since.
    pub fn has_unlogged(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        let tag = (rel, fork, blk);
        let h = self.held.get(&tag);
        if h.is_some_and(|h| h.unlogged) {
            return true;
        }
        if self.touched.is_empty() {
            return false;
        }
        match (self.touched.get(&tag), h.map(|h| &h.page)) {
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
        if fork == Fork::Init {
            return true;
        }
        let g = self.sh.logged_gen.load(Ordering::SeqCst);
        if let Some((r, l, at)) = self.wal_rel
            && r == rel
            && at == g
        {
            return l;
        }
        let l = self.sh.needs_wal(smgr, rel, fork);
        self.wal_rel = Some((rel, l, g));
        l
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
        if let Some(h) = self.held.get(&tag) {
            buf.copy_from_slice(&h.page[..]);
            return Ok(());
        }
        if let Some(b) = rel.backend {
            let hit = self.with_local(b, |l, _| {
                l.lookup(&tag)
                    .map(|p| buf.copy_from_slice(&p[..]))
                    .is_some()
            });
            if hit {
                return Ok(());
            }
            let w = self.io.wait.start(crate::wait_event::DATA_FILE_READ);
            smgr.read_block(&rel, fork, blk, buf)?;
            drop(w);
            if !self.io.verify_read(buf, tag, checksums) {
                return Err(invalid_page(&rel, fork, blk));
            }
            return Ok(());
        }
        match self.sh.read(&self.io, smgr, tag, buf)? {
            (_, true) => Ok(()),
            (_, false) => Err(invalid_page(&rel, fork, blk)),
        }
    }

    /// [`Self::get`] without the copy: `f` sees the page in place (under
    /// the frame's share lock, or held by this pool), so it must not
    /// touch the buffer pool. A temporary relation's block is copied.
    pub fn read_with<R>(
        &self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        f: impl FnOnce(&[u8; BLCKSZ]) -> R,
    ) -> Result<R> {
        let tag = (rel, fork, blk);
        if let Some(h) = self.held.get(&tag) {
            return Ok(f(&h.page));
        }
        if rel.backend.is_some() {
            let mut p = new_page();
            self.get(smgr, self.sh.checksums, rel, fork, blk, &mut p)?;
            return Ok(f(&p));
        }
        let (mut f, mut r) = (Some(f), None);
        let mut g = |p: &[u8; BLCKSZ]| r = f.take().map(|f| f(p));
        match self.sh.read_with(&self.io, smgr, tag, &mut g)? {
            (_, true) => Ok(r.expect("read_with calls f")),
            (_, false) => Err(invalid_page(&rel, fork, blk)),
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
        if let Some(b) = rel.backend {
            let blk = self.nblocks(smgr, rel, fork)?;
            let checksums = self.sh.checksums;
            let sh = self.sh.clone();
            let (lb, io, _) = self.local_mut(b);
            let p = lb.extend(smgr, checksums, io, (rel, fork, blk))?;
            init(&mut p[..]);
            sh.set_nblocks(rel, fork, blk + 1);
            return Ok((blk, p));
        }
        let blk = self.extend_by(smgr, rel, fork, 1, init)?;
        Ok((blk, &mut self.held.get_mut(&(rel, fork, blk)).unwrap().page))
    }

    /// Add `n` new blocks, all held, the first initialized by `init`, the
    /// others zero (`ExtendBufferedRelBy`): the file grows by all of them
    /// at once (`smgrzeroextend`). The first block's number.
    pub fn extend_by(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        n: u32,
        init: impl FnOnce(&mut [u8]),
    ) -> Result<u32> {
        if rel.backend.is_some() {
            let (blk, _) = self.extend(smgr, rel, fork, init)?;
            fn zero(_: &mut [u8]) {}
            for _ in 1..n {
                self.extend(smgr, rel, fork, zero)?;
            }
            return Ok(blk);
        }
        self.need_writer();
        // The relation extension lock over the size and the new blocks'
        // frames, so two extenders never get the same block.
        let k = (rel, fork);
        self.sh.lock_ext(k);
        let r = self.nblocks(smgr, rel, fork).and_then(|blk| {
            smgr.zero_extend_by(&rel, fork, blk, n)?;
            // (held before anyone can see them in the size)
            for b in blk..blk + n {
                self.hold(smgr, (rel, fork, b), true)?;
            }
            self.sh.set_nblocks(rel, fork, blk + n);
            Ok(blk)
        });
        self.sh.unlock_ext(k);
        let blk = r?;
        {
            let mut c = lk(&self.sh.counters);
            if self.bulk {
                c.ctx[CTX_BULKWRITE].extends += n as u64;
            } else {
                c.extends += n as u64;
            }
        }
        // (ExtendBufferedRelShared counts the new blocks written)
        self.io.count_usage(|u| u.written += n as u64);
        let mut init = Some(init);
        for b in blk..blk + n {
            let tag = (rel, fork, b);
            self.touched.insert(tag, None);
            let h = self.held.get_mut(&tag).unwrap();
            h.dirty = true;
            h.page.fill(0);
            if let Some(f) = init.take() {
                f(&mut h.page[..]);
            }
        }
        Ok(blk)
    }

    /// Whether block `blk` is in the pool (a buffer hit).
    pub fn is_cached(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        let tag = (rel, fork, blk);
        match rel.backend {
            Some(b) => self.with_local(b, |l, _| l.is_cached(&tag)),
            None => self.held.contains_key(&tag) || self.sh.mapped(&tag).is_some(),
        }
    }

    /// Whether block `blk` is in the pool and dirty: for hints that don't
    /// dirty a clean buffer. (A temporary relation's: in its local
    /// buffers.)
    pub fn is_dirty(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        if rel.backend.is_some() {
            return self.is_cached(rel, fork, blk);
        }
        let tag = (rel, fork, blk);
        if let Some(h) = self.held.get(&tag) {
            return h.dirty || h.idx.is_some_and(|i| self.sh.dirty(i));
        }
        self.sh.mapped(&tag).is_some_and(|i| self.sh.dirty(i))
    }

    /// `NLocBuffer` of session `backend` (0 until its local buffers are
    /// made), after setting its `num_temp_buffers` to `temp_buffers` if
    /// they aren't made yet.
    pub fn local_buffers(&mut self, backend: u32, temp_buffers: i32) -> i32 {
        let (lb, _, _) = self.local_mut(backend);
        lb.set_size(temp_buffers.max(1) as usize);
        lb.nloc_buffer() as i32
    }

    /// `AtProcExit_LocalBuffers`: the session is gone, and with it its
    /// temporary relations.
    pub fn drop_local(&mut self, backend: u32) {
        self.local_mut(backend);
        self.local.get_mut().take();
        lk(&self.sh.local).remove(&backend);
    }

    /// Forget the shared blocks `drop` picks, unwritten.
    fn drop_where(&mut self, drop: impl Fn(&Tag) -> bool) {
        let gone = self.sh.unmap_where(&drop);
        self.drop_held(drop, gone);
    }

    /// [`Self::drop_where`] after the pool's map was done with.
    fn drop_held(&mut self, drop: impl Fn(&Tag) -> bool, gone: Vec<(Tag, usize)>) {
        for (t, h) in self.held.extract_where(&drop) {
            if let Some(i) = h.idx {
                self.sh.put_back_invalid(i, t, h.page);
            }
        }
        self.touched.retain(|t, _| !drop(t));
        self.sh.invalidate(gone);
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
        if let Some(b) = rel.backend {
            self.local_mut(b).0.drop_rel(rel, Some((fork, n)));
        }
        self.drop_where(|t| t.0 == rel && t.1 == fork && t.2 >= n);
        self.sh.set_nblocks(rel, fork, n);
        if smgr.exists(&rel, fork) && smgr.nblocks(&rel, fork)? > n {
            smgr.truncate(&rel, fork, n)?;
        }
        Ok(())
    }

    /// Drop a relation's pages without writing them (`DropRelationBuffers`).
    /// Like `FindAndDropRelationBuffers`: a relation under
    /// `NBuffers / 32` blocks (the larger of the size cell and the file
    /// for each fork, so no mapped block is past it) is looked up block
    /// by block, else the whole map is scanned.
    pub fn forget(&mut self, smgr: &Smgr, rel: RelFileLocator) {
        if let Some(b) = rel.backend {
            self.local_mut(b).0.drop_rel(rel, None);
        }
        let mut sizes = Vec::new();
        let mut total = 0u64;
        for fork in [Fork::Main, Fork::Fsm, Fork::Vm, Fork::Init] {
            let cell = rd(&self.sh.nblocks)
                .get(&(rel, fork))
                .map_or(0, |n| n.load(Ordering::SeqCst));
            // (an unreadable size: scan)
            let file = if smgr.exists(&rel, fork) {
                smgr.nblocks(&rel, fork).unwrap_or(u32::MAX)
            } else {
                0
            };
            let n = cell.max(file);
            total += n as u64;
            sizes.push((fork, n));
        }
        if total <= (self.sh.nbuffers() / 32) as u64 {
            let gone = self.sh.unmap_blocks(rel, &sizes);
            self.drop_held(|t| t.0 == rel, gone);
        } else {
            self.drop_where(|t| t.0 == rel);
        }
        self.sh.forget_nblocks(|t| t.0 == rel);
        lk(&self.sh.unsynced).retain(|t| t.0 != rel);
        wr(&self.sh.logged).remove(&rel);
        self.sh.logged_gen.fetch_add(1, Ordering::SeqCst);
    }

    /// Empty a relation now, not at commit (`RelationTruncate` to 0 blocks
    /// of every fork; heap_truncate's non-transactional truncation).
    pub fn truncate(&mut self, smgr: &Smgr, rel: RelFileLocator) -> Result<()> {
        self.forget(smgr, rel);
        for fork in [Fork::Main, Fork::Fsm, Fork::Vm] {
            smgr.truncate(&rel, fork, 0)?;
        }
        Ok(())
    }

    /// Write the dirty blocks `pick` picks (WAL flushed up to each page's
    /// LSN first): the ones this guard holds, then the frames'. How many.
    /// `delay(progress)` after each frame of the pass over the frames
    /// (`BufferSync`'s `CheckpointWriteDelay`; progress from 0 to 1).
    fn write_frames(
        &mut self,
        smgr: &Smgr,
        pick: &impl Fn(&Tag) -> bool,
        delay: &mut dyn FnMut(f64),
    ) -> Result<u64> {
        let sh = &*self.sh;
        let mut n = 0;
        let mut mine: Vec<&Tag> = self.held.keys().filter(|t| pick(t)).collect();
        mine.sort_by_key(|t| (t.0.spc, t.0.db, t.0.rel, t.1 as u8, t.2));
        for t in mine.into_iter().copied().collect::<Vec<_>>() {
            let h = self.held.get_mut(&t).unwrap();
            if h.dirty || h.idx.is_some_and(|i| sh.dirty(i)) {
                sh.flush_wal(smgr, xlog::page_lsn(&h.page[..]))?;
                sh.write_page(smgr, t, &mut h.page)?;
                h.dirty = false;
                if let Some(i) = h.idx {
                    sh.state(i).fetch_and(!BM_DIRTY, Ordering::Release);
                }
                n += 1;
            }
        }
        // Pages other pools have out for change are waited for, so what
        // was logged before now is written (`BufferSync`).
        let frames = sh.dirty_frames(pick);
        let total = frames.len().max(1) as f64;
        for (k, (t, i)) in frames.into_iter().enumerate() {
            if self.held.contains_key(&t) {
                continue;
            }
            sh.pin_raw(i);
            let r = sh.flush_frame(smgr, i, t, true);
            sh.unpin(i);
            n += r? as u64;
            delay((k + 1) as f64 / total);
        }
        let frameless: Vec<Tag> = (lk(&sh.frameless).iter())
            .filter(|t| pick(t) && !self.held.contains_key(t))
            .copied()
            .collect();
        for t in frameless {
            sh.wait_frameless(&t);
        }
        Ok(n)
    }

    /// Write `db`'s dirty pages (`FlushDatabaseBuffers`), so a copy of
    /// its files sees them (CREATE DATABASE's file copy).
    pub fn flush_db(&mut self, smgr: &Smgr, db: crate::Db) -> Result<()> {
        let ours = |t: &Tag| t.0.db == db.oid && t.0.spc == db.tablespace;
        let n = self.write_frames(smgr, &ours, &mut |_| ())?;
        lk(&self.sh.counters).writes += n;
        Ok(())
    }

    /// Write every dirty page and fsync every file written since the last
    /// checkpoint (`BufferSync` + `ProcessSyncRequests`); the WAL must be
    /// flushed already. A failed fsync is a PANIC that stops the WAL.
    /// `delay` paces the writes ([`Self::write_frames`]). Returns the
    /// pages written, the time writing and fsyncing took and the fsyncs.
    pub(crate) fn write_dirty(
        &mut self,
        smgr: &Smgr,
        delay: &mut dyn FnMut(f64),
    ) -> Result<CheckpointStats> {
        let t0 = Instant::now();
        let n = self.write_frames(smgr, &|_: &Tag| true, delay)?;
        lk(&self.sh.counters).writes += n;
        let t1 = Instant::now();
        let mut files: Vec<_> = std::mem::take(&mut *lk(&self.sh.unsynced))
            .into_iter()
            .collect();
        files.sort_by_key(|t| (t.0.rel, t.1 as u8));
        let mut st = CheckpointStats {
            bufs_written: n,
            write: t1 - t0,
            sync_rels: files.len() as u32,
            ..Default::default()
        };
        for (k, t) in files.iter().enumerate() {
            let s0 = Instant::now();
            if let Err(e) = smgr.sync_rel(&t.0, t.1) {
                lk(&self.sh.unsynced).extend(&files[k..]);
                return Err(panic(&self.sh.wal, e));
            }
            let took = s0.elapsed();
            st.longest_sync = st.longest_sync.max(took);
            st.agg_sync += took;
        }
        lk(&self.sh.counters).fsyncs += files.len() as u64;
        st.sync = t1.elapsed();
        // (The sizes stay: an extension made since may not be on disk.)
        Ok(st)
    }

    /// Crash recovery's pool (xlogutils.c): `n` frames and no WAL behind
    /// them, so a victim is written at once (what it replays is on disk).
    pub(crate) fn for_redo(smgr: &Smgr, n: usize, checksums: bool) -> Pool {
        let sh = Shared::new(n, SharedWal::default(), checksums, smgr.clone());
        Pool::new(Arc::new(sh), Default::default(), true, false)
    }

    /// `XLogReadBufferExtended` (recovery only): block `blk` held until
    /// [`Self::redo_unpin`]. `zero` (`RBM_ZERO_AND_LOCK`): zeroed and
    /// dirty; else read in. A block past the end comes back only if `zero`
    /// or `extend` (`RBM_ZERO_ON_ERROR`): the fork grows to it with
    /// zeroed, dirty pages. `false`: past the end, else (`Err`) a disk page
    /// failing its check.
    pub(crate) fn redo_buffer(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        zero: bool,
        extend: bool,
    ) -> Result<bool> {
        let n = self.nblocks(smgr, rel, fork)?;
        if blk >= n || zero {
            if blk >= n && !zero && !extend {
                return Ok(false);
            }
            for b in n.min(blk)..=blk {
                let h = self.hold(smgr, (rel, fork, b), true)?;
                h.dirty = true;
                h.page.fill(0);
            }
            self.sh.set_nblocks(rel, fork, n.max(blk + 1));
        } else {
            self.hold(smgr, (rel, fork, blk), false)?;
        }
        Ok(true)
    }

    /// The page of a block [`Self::redo_buffer`] holds, marked dirty if
    /// `dirty` (`MarkBufferDirty`).
    pub(crate) fn redo_frame(&mut self, tag: &Tag, dirty: bool) -> &mut [u8; BLCKSZ] {
        let h = self.held.get_mut(tag).expect("redo_buffer holds it");
        h.dirty |= dirty;
        &mut h.page
    }

    /// Whether [`Self::redo_buffer`] holds a block.
    pub(crate) fn redo_pinned(&self, tag: &Tag) -> bool {
        self.held.contains_key(tag)
    }

    /// Let go of the blocks held for the record just replayed.
    pub(crate) fn redo_unpin(&mut self, _smgr: &Smgr) -> Result<()> {
        self.touched.clear();
        self.return_held();
        Ok(())
    }

    /// Drop a database's pages (`DropDatabaseBuffers`).
    pub fn forget_db(&mut self, db: crate::Db) {
        let ours = |r: &RelFileLocator| r.db == db.oid && r.spc == db.tablespace;
        self.drop_where(|t| ours(&t.0));
        self.sh.forget_nblocks(|t| ours(&t.0));
        lk(&self.sh.unsynced).retain(|t| !ours(&t.0));
        wr(&self.sh.logged).retain(|r, _| !ours(r));
        self.sh.logged_gen.fetch_add(1, Ordering::SeqCst);
        if let Some((_, l)) = self.local.get_mut() {
            l.retain(|r| !ours(r));
        }
        // A session's temporary relations are in its own database, which
        // DROP DATABASE made sure no one uses: local buffers another pool
        // has out are left alone.
        for l in lk(&self.sh.local).values_mut().flatten() {
            l.retain(|r| !ours(r));
        }
    }

    /// The frames, for [`Buffers::adopt`].
    fn into_shared(mut self) -> Arc<Shared> {
        self.release();
        self.sh.clone()
    }
}

impl Buffers {
    pub fn new(smgr: Smgr, control: &crate::ControlFile) -> Buffers {
        Buffers {
            sh: OnceLock::new(),
            wal: SharedWal::default(),
            smgr,
            control: control.raw.clone(),
            shut_down: control.state == crate::control::DbState::Shutdowned,
            checksums: control.data_checksum_version > 0,
            log_hints: (control.data_checksum_version > 0).into(),
            wal_settings: Default::default(),
            wakeup: Default::default(),
            recovery: Default::default(),
            min_recovery: Default::default(),
            // io_method=worker, io_max_workers=8 until told otherwise
            aio: crate::aio::Workers::new(8),
        }
    }

    /// `io_method` / `io_max_workers`: read streams hand their reads to
    /// up to `n` I/O worker threads; 0 (`io_method=sync`) reads in the
    /// backend.
    pub fn set_io_workers(&self, n: usize) {
        self.aio.set(n)
    }

    /// `wal_log_hints` (at startup): hint changes are WAL-logged with it
    /// or checksums ([`Self::log_hints`]).
    pub fn set_wal_log_hints(&self, on: bool) {
        self.log_hints
            .store(self.checksums || on, Ordering::Relaxed);
    }

    /// `XLogHintBitIsNeeded()`: a hint change's first since the checkpoint
    /// logs the page (`FPI_FOR_HINT`).
    pub fn log_hints(&self) -> bool {
        self.log_hints.load(Ordering::Relaxed)
    }

    /// Whether read streams read asynchronously ([`Self::start_reads`]).
    pub fn async_reads(&self) -> bool {
        self.aio.enabled()
    }

    /// Replay's pool on the shared frames (hot standby): each record's
    /// pages are held (exclusively locked) while it is replayed.
    pub(crate) fn redo_pool(&self) -> Pool {
        Pool::new(self.shared().clone(), Default::default(), false, false)
    }

    /// The WAL from here on (the end of recovery: promotion).
    pub(crate) fn install_wal(&self, mut w: Wal) {
        w.settings = self.wal_settings;
        w.wakeup = self.wakeup.clone();
        w.publish_flushed();
        *lk(&self.wal) = Some(w);
    }

    fn shared(&self) -> &Arc<Shared> {
        self.sh
            .get_or_init(|| Arc::new(self.make_shared(DEFAULT_NBUFFERS)))
    }

    fn make_shared(&self, n: usize) -> Shared {
        let mut sh = Shared::new(n, self.wal.clone(), self.checksums, self.smgr.clone());
        sh.min_recovery = self.min_recovery.clone();
        sh.wal_flushed = self.wakeup.clone();
        sh
    }

    /// Make the pool `n` frames (`shared_buffers`, at least 16). Only
    /// before first use: a pool in use keeps its size.
    pub fn set_size(&self, n: usize) {
        let _ = self.sh.set(Arc::new(self.make_shared(n)));
    }

    /// Take over crash recovery's pool ([`Pool::for_redo`]): its frames'
    /// memory, not what they hold (all written; unlogged relations were
    /// reset under them). A second pool of the same size would get the
    /// freed memory back from malloc and zero all of it.
    pub fn adopt(&self, redo: Pool) {
        let sh = match Arc::try_unwrap(redo.into_shared()) {
            Ok(mut sh) => {
                sh.reset(self.wal.clone());
                sh.min_recovery = self.min_recovery.clone();
                sh.wal_flushed = self.wakeup.clone();
                sh
            }
            Err(sh) => self.make_shared(sh.nbuffers()),
        };
        let _ = self.sh.set(Arc::new(sh));
    }

    /// The block I/O counts and the WAL's (zeros if it isn't open).
    pub fn io_counters(&self) -> (IoCounters, xlog::WalStats) {
        let sh = self.shared();
        let mut io = IoCounters {
            local: *lk(&sh.local_counters),
            ..*lk(&sh.counters)
        };
        io.evictions += sh.sweep_evictions[0].load(Ordering::Relaxed);
        io.evict_writes += sh.sweep_evictions[1].load(Ordering::Relaxed);
        let wal = lk(&self.wal).as_ref().map(|w| w.stats());
        (io, wal.unwrap_or_default())
    }

    /// The pool for changing pages, holding the writer lock until
    /// dropped: one such writer at a time, for the callers whose page
    /// lock order isn't audited yet (see the module doc).
    pub fn lock(&self, io: &Arc<SessionIo>) -> PoolGuard<'_> {
        PoolGuard {
            pool: Pool::new(self.shared().clone(), io.clone(), true, false),
            b: self,
        }
    }

    /// The pool for changing pages concurrently with other writers: each
    /// page held for change is its frame's exclusive content lock, so
    /// callers take them in upstream's order and let them go as soon as
    /// they are logged ([`Self::unlock`], [`PoolGuard::log_touched`]).
    pub fn write(&self, io: &Arc<SessionIo>) -> PoolGuard<'_> {
        PoolGuard {
            pool: Pool::new(self.shared().clone(), io.clone(), false, false),
            b: self,
        }
    }

    /// The pool for reading pages: each read sees one page as of then,
    /// as writers go on.
    pub fn share(&self, io: &Arc<SessionIo>) -> PoolGuard<'_> {
        PoolGuard {
            pool: Pool::new(self.shared().clone(), io.clone(), false, true),
            b: self,
        }
    }

    /// `UnlockReleaseBuffer` of a block `pool` holds for change, its
    /// changes no record covered logged first (as the guard's drop
    /// would).
    pub fn unlock(&self, pool: &mut Pool, rel: RelFileLocator, fork: Fork, blk: u32) -> Result<()> {
        let tag = (rel, fork, blk);
        if rel.backend.is_some() || !pool.held.contains_key(&tag) {
            return Ok(());
        }
        self.log_changed_where(pool, &|t| *t == tag)?;
        if !pool.touched.is_empty() {
            pool.touched.remove(&tag);
        }
        pool.return_one(tag);
        self.shared().jitter();
        Ok(())
    }

    /// Stress tests: sleep up to `max_us` µs now and then after a page
    /// copy or a page let go ([`Shared::jitter`]), so that concurrent
    /// writers interleave in the narrow gaps a lock protocol must cover;
    /// 0 turns it off. Set after the pool's size.
    pub fn set_jitter(&self, max_us: u32) {
        self.shared().jitter.store(max_us, Ordering::Relaxed);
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
        let mut g = lk(&self.wal);
        if g.is_none() {
            if self.recovery.load(Ordering::SeqCst) {
                // matches xloginsert.c XLogInsert's XLogInsertAllowed check
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "cannot make new WAL entries during recovery"
                ));
            }
            if !self.shut_down {
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "database system was not shut down cleanly; it needs crash recovery first"
                ));
            }
            let mut w = Wal::open(&self.smgr, &self.control)?;
            w.settings = self.wal_settings;
            w.wakeup = self.wakeup.clone();
            w.publish_flushed();
            *g = Some(w);
        }
        let w = g.as_mut().unwrap();
        if begin && !w.writing {
            w.set_state(&self.smgr, xlog::DB_IN_PRODUCTION)?;
            w.writing = true;
        }
        f(w, &self.smgr)
    }

    /// `XLogFlush(upto)` (everything inserted with `Lsn::MAX`; `begin` as
    /// in [`Self::with_wal`]) with the write and fsync outside the WAL
    /// lock, so inserts go on meanwhile. The writer takes all WAL inserted
    /// by the time it got the write lock: commits waiting for that lock
    /// find theirs flushed when they get it (group commit).
    // matches src/backend/access/transam/xlog.c XLogFlush
    pub fn flush_wal_to(&self, begin: bool, upto: Lsn) -> Result<()> {
        if upto <= self.wakeup.flushed.load(Ordering::Acquire) {
            return Ok(());
        }
        xlog::flush_upto(&self.smgr, || {
            self.with_wal(begin, |w, _| w.chunk_unless_flushed(upto))
        })
    }

    /// [`crate::Cluster::take_checkpoint_request`].
    pub fn take_checkpoint_request(&self) -> bool {
        lk(&self.wal)
            .as_ref()
            .is_some_and(|w| w.take_checkpoint_wanted())
    }

    /// Whether the WAL was opened (something was written).
    pub fn wal_open(&self) -> bool {
        lk(&self.wal).is_some()
    }

    /// `e`; a PANIC stops the WAL ([`Wal::fail`]).
    pub(crate) fn stop_wal_on_panic(&self, e: errors::PgError) -> errors::PgError {
        if e.severity == errors::Severity::Panic {
            return panic(&self.wal, e);
        }
        e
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
        pool.need_writer();
        // A block registered only for its cleanup lock (REGBUF_NO_CHANGE:
        // hash's primary bucket page, pinned but not locked by the writer)
        // isn't taken: a copy does for the record.
        // (a Vec: a record has few blocks, and no hasher state to make)
        let mut copies: Vec<(Tag, Page)> = Vec::new();
        for b in &rec.blocks {
            let tag = (b.rel, b.fork, b.blk);
            if b.flags & xlog::REGBUF_NO_CHANGE != 0 && !pool.held.contains_key(&tag) {
                let mut p = new_page();
                let checksums = pool.sh.checksums;
                pool.get(&self.smgr, checksums, b.rel, b.fork, b.blk, &mut p)?;
                copies.push((tag, p));
                continue;
            }
            // Changed under this guard, so held already.
            pool.hold(&self.smgr, tag, false)?;
        }
        let buf = std::mem::take(&mut pool.rec_buf);
        let lsn = {
            let page_of = |b: &xlog::BlockRef| {
                let tag = (b.rel, b.fork, b.blk);
                match copies.iter().find(|(t, _)| *t == tag) {
                    Some((_, p)) => &p[..],
                    None => &pool.held[&tag].page[..],
                }
            };
            // (on the stack: a record has at most MAX_BLOCKS blocks)
            let mut on_stack: [&[u8]; xlog::MAX_BLOCKS] = [&[]; xlog::MAX_BLOCKS];
            let many: Vec<&[u8]>;
            let pages: &[&[u8]] = if rec.blocks.len() <= xlog::MAX_BLOCKS {
                for (p, b) in on_stack.iter_mut().zip(&rec.blocks) {
                    *p = page_of(b);
                }
                &on_stack[..rec.blocks.len()]
            } else {
                many = rec.blocks.iter().map(page_of).collect();
                &many
            };
            let mut a = xlog::assemble_for(rec, pages, &pool.io, buf);
            let lsn = self.with_wal(true, |w, smgr| {
                xlog::insert_counted(w, smgr, &mut a, rec, pages, &pool.io)
            });
            pool.rec_buf = a.bytes;
            lsn?
        };
        for b in &rec.blocks {
            if b.flags & xlog::REGBUF_NO_CHANGE != 0 {
                continue;
            }
            let tag = (b.rel, b.fork, b.blk);
            let h = pool.held.get_mut(&tag).unwrap();
            if !page::is_new(&h.page[..]) {
                xlog::set_page_lsn(&mut h.page[..], lsn);
            }
            h.dirty = true;
            // Logged as it is now: no unlogged change left (a later
            // [`Pool::page`] copies it again as the new baseline).
            h.unlogged = false;
            if !pool.touched.is_empty() {
                pool.touched.remove(&tag);
            }
        }
        Ok(lsn)
    }

    /// Log the pages changed under the guard being dropped that no record
    /// covered, as `XLOG_FPI` images (`log_newpages`), and put back the
    /// pages held. New blocks that stayed all zeros need nothing (replay
    /// extends the file).
    fn log_touched(&self, pool: &mut Pool) -> Result<()> {
        self.log_touched_where(pool, &|_| true)?;
        pool.std_pages.clear();
        Ok(())
    }

    /// [`Self::log_touched`] of the blocks `pick` picks.
    fn log_touched_where(&self, pool: &mut Pool, pick: &dyn Fn(&Tag) -> bool) -> Result<()> {
        self.log_changed_where(pool, pick)?;
        pool.touched.retain(|t, _| !pick(t));
        pool.return_held_where(pick);
        Ok(())
    }

    /// Log the changes no record covered of blocks `blks` of `rel`'s
    /// `fork` that `pool` holds, as `XLOG_FPI` images (one record for up
    /// to 31 blocks: a split's pages go together), keeping them held.
    pub fn log_changed(
        &self,
        pool: &mut Pool,
        rel: RelFileLocator,
        fork: Fork,
        blks: &[u32],
    ) -> Result<()> {
        self.log_changed_where(pool, &|t: &Tag| {
            t.0 == rel && t.1 == fork && blks.contains(&t.2)
        })
    }

    fn log_changed_where(&self, pool: &mut Pool, pick: &dyn Fn(&Tag) -> bool) -> Result<()> {
        let in_place = pool.held.iter().any(|(t, h)| h.unlogged && pick(t));
        if pool.touched.is_empty() && !in_place {
            return Ok(());
        }
        let touched: Vec<(Tag, Option<Page>)> = pool.touched.extract_if(|t, _| pick(t)).collect();
        let mut tags: Vec<Tag> = Vec::new();
        if in_place {
            // changed in place with no record since: no copy to compare
            let held: Vec<Tag> = (pool.held.iter())
                .filter(|(t, h)| h.unlogged && pick(t))
                .map(|(t, _)| *t)
                .collect();
            for t in held {
                if pool.needs_wal(&self.smgr, t.0, t.1) {
                    tags.push(t);
                }
            }
        }
        for (tag, before) in touched {
            if tags.contains(&tag) {
                continue;
            }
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
                    let p = pool.frame_of(t).expect("logged pages are held");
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
        Ok(())
    }

    /// Copy a block into `buf` for reading: returns whether it was in the
    /// pool (a hit; else it was read in, checked as read ([`SessionIo`]'s
    /// `zero_damaged_pages` / `ignore_checksum_failure` apply), and stays
    /// if it passed). A temporary relation's block is read into a local
    /// buffer.
    pub fn read(
        &self,
        io: &Arc<SessionIo>,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<bool> {
        Ok(self.read_pinned(io, smgr, rel, fork, blk, buf, false)?.0)
    }

    /// [`Self::read`]; `pin`: a temporary relation's block stays pinned
    /// in its local buffer until [`Self::unpin`] (a scan's current page).
    #[allow(clippy::too_many_arguments)]
    pub fn read_pinned(
        &self,
        io: &Arc<SessionIo>,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        buf: &mut [u8; BLCKSZ],
        pin: bool,
    ) -> Result<(bool, Option<LocalPin>)> {
        let tag = (rel, fork, blk);
        if let Some(b) = rel.backend {
            let mut pool = self.share(io);
            let checksums = pool.sh.checksums;
            let (lb, lio, sio) = pool.local_mut(b);
            let (hit, slot) = lb.read(smgr, checksums, lio, sio, tag, buf, pin)?;
            return Ok((hit, slot.map(|slot| LocalPin { tag, slot })));
        }
        match self.shared().read(io, smgr, tag, buf)? {
            (hit, true) => Ok((hit, None)),
            (_, false) => Err(invalid_page(&rel, fork, blk)),
        }
    }

    /// [`Self::read`] without copying a shared block: `f` sees the page
    /// under the frame's share lock, so it must not touch the buffer pool
    /// (or take locks that wait for it).
    pub fn read_with<R>(
        &self,
        io: &Arc<SessionIo>,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Result<R> {
        if rel.backend.is_some() {
            let mut p = Box::new([0u8; BLCKSZ]);
            self.read(io, smgr, rel, fork, blk, &mut p)?;
            return Ok(f(&p[..]));
        }
        let (mut f, mut r) = (Some(f), None);
        let tag = (rel, fork, blk);
        let mut g = |p: &[u8; BLCKSZ]| r = f.take().map(|f| f(&p[..]));
        match self.shared().read_with(io, smgr, tag, &mut g)? {
            (_, true) => Ok(r.expect("read_with calls f")),
            (_, false) => Err(invalid_page(&rel, fork, blk)),
        }
    }

    /// Let go of a pin [`Self::read_pinned`] gave.
    pub fn unpin(&self, pin: LocalPin) {
        let mut pool = self.share(&Default::default());
        let (l, _, _) = pool.local_mut(pin.tag.0.backend.unwrap_or_default());
        l.unpin(pin.slot, pin.tag);
    }

    /// How many times heap TIDs were recycled ([`Pool::note_tids_recycled`]).
    /// Stock's index-only scans keep their btree leaf pinned, so VACUUM
    /// (its cleanup lock) can't remove an entry they hold and recycle its
    /// TID meanwhile; ours copy the leaf, so they read this before the
    /// copy and trust the visibility map for its entries only while it
    /// is unchanged (nbtree/README "Making concurrent TID recycling safe").
    pub fn tids_recycled(&self) -> u64 {
        self.shared().recycled.load(Ordering::SeqCst)
    }

    /// [`Pool::nblocks`], without a guard.
    pub fn nblocks(&self, smgr: &Smgr, rel: RelFileLocator, fork: Fork) -> Result<u32> {
        self.shared().nblocks(None, smgr, rel, fork)
    }

    /// [`Self::nblocks`] through session `io`'s cache: no shared lock
    /// for a fork it read the size of before.
    pub fn nblocks_in(
        &self,
        io: &SessionIo,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
    ) -> Result<u32> {
        self.shared().nblocks(Some(io), smgr, rel, fork)
    }

    /// [`Pool::is_cached`], without a guard.
    pub fn is_cached(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        match rel.backend {
            Some(_) => self.share(&Default::default()).is_cached(rel, fork, blk),
            None => self.shared().mapped(&(rel, fork, blk)).is_some(),
        }
    }

    /// Pin a shared block's frame (`IncrBufferRefCount`), reading it in if
    /// need be: until [`Self::unpin_frame`] it stays in the pool and
    /// [`Self::pinned`] says so. `None` if it can't be read.
    pub fn pin_frame(
        &self,
        io: &SessionIo,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Option<usize> {
        Some(self.pin_frame_hit(io, smgr, rel, fork, blk)?.0)
    }

    /// [`Self::pin_frame`], and whether the block was in the pool.
    pub(crate) fn pin_frame_hit(
        &self,
        io: &SessionIo,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Option<(usize, bool)> {
        let sh = self.shared();
        let tag = (rel, fork, blk);
        if let Some(i) = sh.lookup_pin(&tag, false) {
            sh.count_hit(io, None);
            return Some((i, true));
        }
        match sh.load(io, smgr, tag, false).ok()? {
            Loaded::Mapped(j) => {
                sh.count_hit(io, None);
                Some((j, true))
            }
            Loaded::Fresh {
                idx: Some(v),
                page,
                ok: true,
            } => {
                sh.pin_raw(v);
                sh.put_back(io, v, page, false);
                Some((v, false))
            }
            Loaded::Fresh {
                idx: Some(v), page, ..
            } => {
                sh.put_back_invalid(v, tag, page);
                None
            }
            Loaded::Fresh { idx: None, .. } => None,
        }
    }

    /// `GetAccessStrategy(BAS_BULKREAD)` for a heap scan of `nblocks`
    /// blocks, if it is big enough to want one (heapam.c `initscan`: over
    /// a quarter of the pool): its blocks then cycle through a ring of
    /// their own instead of pushing the rest out of the pool.
    // matches src/backend/storage/buffer/freelist.c GetAccessStrategy
    pub fn scan_strategy(&self, nblocks: u32) -> Option<Strategy> {
        let n = self.nbuffers();
        // 256kB plus room for io_combine_limit-sized reads in flight,
        // within the pins a backend gets (GetPinLimit) and an eighth of
        // the pool (GetAccessStrategyWithSize)
        let ring = (n / 128).clamp(32, 288).min(n / 8).max(1);
        (nblocks as usize > n / 4).then(|| Strategy {
            ring: Mutex::new(Some(Ring {
                ctx: 0,
                slots: vec![None; ring],
                cur: 0,
            })),
            has: AtomicBool::new(true),
        })
    }

    /// How many blocks after one a scan may read ahead into pinned
    /// frames ([`Self::pin_run`]): `io_combine_limit` (128kB) less the one,
    /// within a backend's share of the pool's pins (`GetPinLimit`).
    pub fn read_ahead_limit(&self) -> u32 {
        (self.nbuffers() / 128).min(15) as u32
    }

    /// Pin block `blk` of a shared relation's `fork` for a scan reading
    /// forward (a read stream): if it isn't in the pool, it comes in with
    /// up to `ahead` blocks after it that aren't either, in one vectored
    /// read. `frames` gets their frames, pinned, in block order (`blk`'s
    /// first; [`Self::read_frame`] reads them, [`Self::unpin_frame`] lets
    /// go). Returns whether `blk` was in the pool; `frames` stays empty if
    /// every frame is pinned.
    #[allow(clippy::too_many_arguments)]
    pub fn pin_run(
        &self,
        io: &SessionIo,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        ahead: u32,
        st: Option<&Strategy>,
        frames: &mut Vec<usize>,
    ) -> Result<bool> {
        let sh = self.shared();
        let tag = (rel, fork, blk);
        let st = st.unwrap_or(&io.ring);
        let ctx = st.ctx();
        let i = match sh.lookup_pin(&tag, ctx.is_some()) {
            Some(i) => i,
            None => match sh.load_run(io, smgr, tag, ahead, st)? {
                Ok(run) => {
                    frames.extend(run);
                    return Ok(false);
                }
                Err(None) => return Ok(false),
                Err(Some(j)) => j,
            },
        };
        sh.count_hit(io, ctx);
        frames.push(i);
        Ok(true)
    }

    /// `StartReadBuffers` without the wait: pin blocks `blk..blk + n` of
    /// a shared relation's `fork` for a read stream, into `frames` in
    /// block order with whether each was in the pool. Blocks that weren't
    /// get frames held for them (`BM_IO_IN_PROGRESS`), read by the I/O
    /// workers in combined runs of up to `io_combine_limit`
    /// ([`crate::aio`]); [`Self::read_frame`] waits for them. Stops early
    /// if every frame is pinned. Returns how many blocks need reading.
    #[allow(clippy::too_many_arguments)]
    pub fn start_reads(
        &self,
        io: &SessionIo,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        n: u32,
        st: Option<&Strategy>,
        frames: &mut Vec<(usize, bool)>,
    ) -> Result<u32> {
        let sh = self.shared();
        let st = st.unwrap_or(&io.ring);
        let ctx = st.ctx();
        let combine = self.read_ahead_limit() as usize + 1;
        let mut run: Vec<(usize, Page)> = Vec::new();
        let mut run_blk = blk;
        let mut misses = 0;
        let mut jobs: Vec<crate::aio::Job> = Vec::new();
        let mut submit = |run: &mut Vec<(usize, Page)>, at: u32| {
            if run.is_empty() {
                return;
            }
            let (sh, smgr, run) = (sh.clone(), smgr.clone(), std::mem::take(run));
            jobs.push(Box::new(move || {
                sh.complete_reads(&smgr, (rel, fork, at), run)
            }));
        };
        let mut r = Ok(());
        for b in blk..blk.saturating_add(n) {
            let t = (rel, fork, b);
            let hit = match sh.lookup_pin(&t, ctx.is_some()) {
                Some(i) => Some(i),
                // (a block held without a frame may wait for ours)
                None if sh.frameless_n.load(Ordering::SeqCst) != 0 => break,
                None => match sh.alloc(io, smgr, t, false, st) {
                    Err(e) => {
                        r = Err(e);
                        break;
                    }
                    Ok(Ok(None)) => break,
                    Ok(Err(j)) => Some(j),
                    Ok(Ok(Some((v, page)))) => {
                        if run.is_empty() {
                            run_blk = b;
                        }
                        sh.pin_raw(v); // the scan's; the read's goes with its put_back
                        frames.push((v, false));
                        run.push((v, page));
                        misses += 1;
                        if let Some(c) = ctx {
                            lk(&sh.counters).ctx[c].reads += 1;
                        }
                        io.count_usage(|u| u.reads += 1);
                        if run.len() == combine || (b + 1) % crate::RELSEG_SIZE == 0 {
                            submit(&mut run, run_blk);
                        }
                        None
                    }
                },
            };
            if let Some(i) = hit {
                submit(&mut run, run_blk);
                sh.count_hit(io, ctx);
                frames.push((i, true));
            }
        }
        submit(&mut run, run_blk);
        self.aio.submit(jobs);
        r.map(|()| misses)
    }

    /// How many blocks a read stream keeps pinned ahead at most: four
    /// combined reads, within `st`'s ring less one read and the block
    /// being read (`GetAccessStrategyPinLimit`).
    pub fn read_stream_max(&self, st: Option<&Strategy>) -> u32 {
        let combine = self.read_ahead_limit() + 1;
        let ring = st.and_then(|s| lk(&s.ring).as_ref().map(|r| r.slots.len() as u32));
        let cap = ring.map_or(u32::MAX, |r| r.saturating_sub(combine + 1));
        (4 * combine).min(cap).max(combine)
    }

    pub fn unpin_frame(&self, i: usize) {
        self.shared().unpin(i);
    }

    /// [`Self::read_with`] on frame `i`, which we hold pinned
    /// ([`Self::pin_frame`]) for block `blk`: no lookup, pin or size
    /// check (`heapam_index_fetch_tuple` on its `xs_cbuf`). `f` runs
    /// under the frame's share lock, as for `read_with`. `None` if the
    /// frame no longer holds the block.
    pub(crate) fn read_frame<R>(
        &self,
        i: usize,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        let sh = self.shared();
        let tag = (rel, fork, blk);
        loop {
            let s = rd(sh.slot(i));
            if s.tag != Some(tag) {
                return None;
            }
            if s.held {
                drop(s);
                sh.wait_io(i, &tag);
                continue;
            }
            let r = f(&s.page.as_ref().unwrap()[..]);
            drop(s);
            sh.jitter();
            return Some(r);
        }
    }

    /// `LockPage(rel, blk, ExclusiveLock)` (`wait`) or
    /// `ConditionalLockPage` (`None` if someone has it), held until the
    /// guard drops.
    // ponytail: not in pg_locks and no deadlock check: its only user
    // (GIN's pending-list cleanup) waits for it holding nothing else.
    pub(crate) fn page_lock(&self, rel: RelFileLocator, blk: u32, wait: bool) -> Option<PageLock> {
        let sh = self.shared();
        let mut g = lk(&sh.page_locks);
        while !g.insert((rel, blk)) {
            if !wait {
                return None;
            }
            g = sh.page_cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        Some(PageLock {
            sh: sh.clone(),
            key: (rel, blk),
        })
    }

    /// A pin on block `blk`'s buffer ([`Self::pin_frame`]) kept until the
    /// guard drops: while it lasts, a cleanup lock on the block
    /// ([`Pool::cleanup_ok`]) is refused. A temporary relation's block
    /// needs none (no one else sees it).
    pub(crate) fn pin_block(
        &self,
        io: &SessionIo,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Result<BlockPin<'_>> {
        if rel.backend.is_some() {
            return Ok(BlockPin { b: self, i: None });
        }
        for _ in 0..1000 {
            if let Some(i) = self.pin_frame(io, smgr, rel, fork, blk) {
                return Ok(BlockPin {
                    b: self,
                    i: Some(i),
                });
            }
            // the read's error, if that's why; else every frame is pinned
            self.read(&Default::default(), smgr, rel, fork, blk, &mut new_page())?;
            std::thread::yield_now();
        }
        Err(error!(
            sqlstate::INTERNAL_ERROR,
            "no unpinned buffers available"
        ))
    }

    /// `LockBufferForCleanup`'s wait, holding no lock on the block: until
    /// at most `pins` pins (ours: [`Self::pin_block`]s) are left on block
    /// `blk`'s frame. Then lock it and check [`Pool::cleanup_ok`] again
    /// (someone may have pinned it since). A temporary relation's block
    /// has no one else's pins.
    pub(crate) fn wait_for_pins(&self, rel: RelFileLocator, fork: Fork, blk: u32, pins: u32) {
        if rel.backend.is_none() {
            self.shared().wait_pins(&(rel, fork, blk), pins, None);
        }
    }

    /// [`Self::wait_for_pins`] in redo (`LockBufferForCleanup`'s sleep):
    /// for no pins at all on a shared block, at most until `until`.
    pub(crate) fn wait_unpinned(&self, rel: RelFileLocator, fork: Fork, blk: u32, until: Instant) {
        self.shared().wait_pins(&(rel, fork, blk), 0, Some(until));
    }

    /// Whether a shared block's frame is pinned by anyone
    /// (`ConditionalLockBufferForCleanup` failing).
    pub fn pinned(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> bool {
        self.pins(rel, fork, blk) > 0
    }

    /// The pins on a shared block's frame (0 if it isn't in the pool).
    pub(crate) fn pins(&self, rel: RelFileLocator, fork: Fork, blk: u32) -> u32 {
        let sh = self.shared();
        sh.mapped(&(rel, fork, blk))
            .map_or(0, |i| refcount(sh.state(i).load(Ordering::Acquire)))
    }

    /// `NBuffers`.
    pub fn nbuffers(&self) -> usize {
        self.shared().nbuffers()
    }

    /// A snapshot of every frame's descriptor (pg_buffercache): the block
    /// it holds if any, dirty flag, usage count, pins.
    pub fn buffer_infos(&self) -> Vec<BufInfo> {
        let sh = self.shared();
        (0..sh.nbuffers())
            .map(|i| {
                let s = sh.state(i).load(Ordering::Acquire);
                BufInfo {
                    tag: rd(sh.slot(i)).tag,
                    dirty: s & BM_DIRTY != 0,
                    usage: usage(s),
                    pins: refcount(s),
                }
            })
            .collect()
    }

    /// `EvictUnpinnedBufferInternal` of frame `i` (0-based): `None` if it
    /// holds no block, else (evicted, flushed).
    // matches src/backend/storage/buffer/bufmgr.c EvictUnpinnedBufferInternal
    pub fn evict_buffer(&self, smgr: &Smgr, i: usize) -> Result<Option<(bool, bool)>> {
        let sh = self.shared();
        if rd(sh.slot(i)).tag.is_none() {
            return Ok(None);
        }
        if refcount(sh.state(i).load(Ordering::Acquire)) > 0 {
            return Ok(Some((false, false)));
        }
        sh.pin_raw(i);
        Ok(Some(match sh.evict(smgr, i)? {
            None => (false, false),
            Some(r) => {
                if r.is_some() {
                    sh.state(i).fetch_and(!USAGE_MASK, Ordering::Release);
                }
                sh.unpin(i);
                (r.is_some(), r == Some(true))
            }
        }))
    }

    /// Write block `blk` out if dirty and drop it from the pool
    /// (`EvictUnpinnedBuffer`; `InvalidateLocalBuffer` for a temporary
    /// relation): whether it was there, unpinned, and is gone now.
    pub fn evict_block(
        &self,
        io: &Arc<SessionIo>,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Result<bool> {
        let tag = (rel, fork, blk);
        if let Some(b) = rel.backend {
            let mut pool = self.share(io);
            let checksums = pool.sh.checksums;
            let smgr = self.smgr.clone();
            let (lb, lio, _) = pool.local_mut(b);
            return lb.evict(&smgr, checksums, lio, &tag);
        }
        let Some(i) = self.shared().mapped(&tag) else {
            return Ok(false);
        };
        Ok(self.evict_buffer(&self.smgr, i)?.is_some_and(|(e, _)| e))
    }

    /// A reader's hint (`BufferSetHintBits16` + `MarkBufferDirtyHint`):
    /// `f` changes block `blk`'s page in its frame by hints only (whether
    /// it changed anything). Skipped if a writer has the page out (stock's
    /// share-exclusive lock isn't to be had: a later reader sets it), if
    /// it left the pool, and for temporary relations (ponytail: their
    /// hints wait for a writer's [`Self::hint_held`]; local buffers would
    /// need the session's pool). Whether it logged the page.
    // matches src/backend/storage/buffer/bufmgr.c MarkSharedBufferDirtyHint
    pub fn set_hint(
        &self,
        io: &SessionIo,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        std: bool,
        f: impl FnOnce(&mut [u8; BLCKSZ]) -> bool,
    ) -> Result<bool> {
        if rel.backend.is_some() {
            return Ok(false);
        }
        let sh = self.shared();
        let tag = (rel, fork, blk);
        let Some(i) = sh.mapped(&tag) else {
            return Ok(false);
        };
        let mut s = wr(sh.slot(i));
        if s.tag != Some(tag) || s.held {
            return Ok(false);
        }
        let p = s
            .page
            .as_mut()
            .expect("a frame holding a block has its page");
        if !f(p)
            || self.no_hint_wal(sh, tag)
            || sh.state(i).fetch_or(BM_DIRTY, Ordering::AcqRel) & BM_DIRTY != 0
        {
            return Ok(false);
        }
        io.count_usage(|u| u.dirtied += 1);
        self.save_for_hint(io, sh, tag, std, p)
    }

    /// [`Self::set_hint`] on a page `pool` holds for change (stock's
    /// hints under an exclusive lock): `f` changes it by hints (whether to
    /// mark it dirty), which no record covers, so the guard doesn't log
    /// them either.
    pub fn hint_held(
        &self,
        pool: &mut Pool,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        std: bool,
        f: impl FnOnce(&mut [u8; BLCKSZ]) -> bool,
    ) -> Result<bool> {
        let tag = (rel, fork, blk);
        if let Some(b) = rel.backend {
            let checksums = pool.sh.checksums;
            let (lb, io, sio) = pool.local_mut(b);
            f(lb.page(&self.smgr, checksums, io, sio, tag)?);
            return Ok(false);
        }
        pool.need_writer();
        pool.hold(&self.smgr, tag, false)?;
        let sh = pool.sh.clone();
        let io = pool.io.clone();
        let h = pool.held.get_mut(&tag).unwrap();
        let old = matches!(pool.touched.get(&tag), Some(Some(_))).then(|| copy_page(&h.page));
        let dirty = f(&mut h.page);
        // the page as of the guard's start or last record gets the hints
        // too: they aren't changes to log
        if let (Some(old), Some(Some(before))) = (old, pool.touched.get_mut(&tag)) {
            for (i, (&a, &b)) in old.iter().zip(h.page.iter()).enumerate() {
                if a != b {
                    before[i] = b;
                }
            }
        }
        // (`h.dirty` also says the page was handed out for change, maybe
        // unchanged: a change logged since the checkpoint shows in the
        // LSN [`Self::save_for_hint`] checks)
        if !dirty || h.idx.is_some_and(|i| sh.dirty(i)) || self.no_hint_wal(&sh, tag) {
            return Ok(false);
        }
        if !std::mem::replace(&mut h.dirty, true) {
            io.count_usage(|u| u.dirtied += 1);
        }
        self.save_for_hint(&io, &sh, tag, std, &mut h.page)
    }

    /// `MarkBufferDirtyHint`'s `RecoveryInProgress()`: a hint that would
    /// need WAL in a folder not shut down cleanly and not recovered yet
    /// (no WAL to write: [`Self::with_wal`]) leaves the page clean.
    fn no_hint_wal(&self, sh: &Shared, tag: Tag) -> bool {
        self.log_hints()
            && (!self.shut_down || self.recovery.load(Ordering::SeqCst))
            && !self.wal_open()
            && sh.needs_wal(&self.smgr, tag.0, tag.1)
    }

    /// `MarkBufferDirtyHint`'s WAL for a page just dirtied by a hint: with
    /// checksums or `wal_log_hints`, a logged relation's first change since the checkpoint
    /// logs its image (`XLogSaveBufferForHint`, `FPI_FOR_HINT`) and stamps
    /// its LSN. Whether it logged.
    // matches src/backend/access/transam/xloginsert.c XLogSaveBufferForHint
    fn save_for_hint(
        &self,
        io: &SessionIo,
        sh: &Shared,
        tag: Tag,
        std: bool,
        p: &mut [u8; BLCKSZ],
    ) -> Result<bool> {
        if !self.log_hints() || !sh.needs_wal(&self.smgr, tag.0, tag.1) {
            return Ok(false);
        }
        let mut r = Record::new(xlog::RM_XLOG_ID, xlog::XLOG_FPI_FOR_HINT, 0);
        let flags = if std { xlog::REGBUF_STANDARD } else { 0 };
        r.block(0, tag.0, tag.1, tag.2, flags);
        let mut a = xlog::assemble_for(&r, &[&p[..]], io, Vec::new());
        let lsn = self.with_wal(true, |w, smgr| {
            if xlog::page_lsn(&p[..]) > w.redo {
                return Ok(0);
            }
            xlog::insert_counted(w, smgr, &mut a, &r, &[&p[..]], io)
        })?;
        if lsn != 0 {
            xlog::set_page_lsn(&mut p[..], lsn);
        }
        Ok(lsn != 0)
    }

    /// `MarkDirtyUnpinnedBufferInternal` of frame `i` (0-based): `None` if
    /// it holds no block, else (dirtied, already dirty); neither: skipped
    /// (pinned or out for change). No WAL: the page is unchanged.
    pub fn mark_dirty_buffer(&self, i: usize) -> Option<(bool, bool)> {
        let sh = self.shared();
        let s = rd(sh.slot(i));
        s.tag?;
        let st = sh.state(i).load(Ordering::Acquire);
        if refcount(st) > 0 || s.held {
            return Some((false, false));
        }
        if st & BM_DIRTY != 0 {
            return Some((false, true));
        }
        sh.state(i).fetch_or(BM_DIRTY, Ordering::Release);
        Some((true, false))
    }

    /// Write every dirty page (checksum set first), WAL flushed first, and
    /// fsync every file written since the last checkpoint
    /// (`CheckPointBuffers`: `BufferSync` + `ProcessSyncRequests`). Local
    /// buffers (temporary relations) are left alone.
    pub fn flush(&self, smgr: &Smgr, _checksums: bool) -> Result<u64> {
        self.flush_paced(smgr, &mut |_| ()).map(|s| s.bufs_written)
    }

    /// [`Self::flush`] with `delay(progress)` after each frame of the
    /// write pass (a spread checkpoint's pacing). No pool-wide lock is
    /// held: each frame is written under its own content lock, as
    /// writers go on.
    pub(crate) fn flush_paced(
        &self,
        smgr: &Smgr,
        delay: &mut dyn FnMut(f64),
    ) -> Result<CheckpointStats> {
        let mut pool = self.write(&Default::default());
        // WAL before data.
        if self.wal_open() {
            self.flush_wal_to(false, Lsn::MAX)?;
        }
        pool.write_dirty(smgr, delay)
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

    fn scratch(name: &str) -> (std::path::PathBuf, Smgr) {
        let dir = std::env::temp_dir().join(format!("bufmgr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("base/5")).unwrap();
        let smgr = Smgr::new(&dir);
        smgr.create(&rel(1), Fork::Main).unwrap();
        (dir, smgr)
    }

    /// Blocks go through a 16-frame pool: dirty victims are written
    /// before their frame is reused and read back as written; with every
    /// frame held, a page is held without one and written when let go.
    #[test]
    fn sweep_evicts_and_writes_back() {
        let (dir, smgr) = scratch("sweep");
        let mut pool = Pool::for_redo(&smgr, 16, false);
        for b in 0..40u32 {
            let (blk, p) = (pool.extend(&smgr, rel(1), Fork::Main, |p| {
                page::init(p, 0);
                p[200] = b as u8 + 1;
            }))
            .unwrap();
            assert_eq!(blk, b);
            p[201] = 7;
            pool.touched.clear();
            pool.return_held();
        }
        let w = lk(&pool.sh.counters).evict_writes;
        assert!(w + pool.sh.sweep_evictions[1].load(Ordering::Relaxed) >= 24);
        let mut buf = [0u8; BLCKSZ];
        for b in 0..40u32 {
            pool.get(&smgr, false, rel(1), Fork::Main, b, &mut buf)
                .unwrap();
            assert_eq!((buf[200], buf[201]), (b as u8 + 1, 7), "block {b}");
        }
        for b in 0..16u32 {
            pool.page(&smgr, false, rel(1), Fork::Main, b).unwrap();
        }
        // All 16 held: the 17th has no frame, and is written when let go.
        pool.page(&smgr, false, rel(1), Fork::Main, 20).unwrap()[202] = 9;
        assert!(pool.held[&(rel(1), Fork::Main, 20)].idx.is_none());
        pool.touched.clear();
        pool.return_held();
        pool.get(&smgr, false, rel(1), Fork::Main, 20, &mut buf)
            .unwrap();
        assert_eq!(buf[202], 9);
        drop(pool);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `forget` leaves no block of the relation mapped, by block lookups
    /// (under `NBuffers / 32` blocks) and by the full scan, and none of
    /// another relation's goes.
    #[test]
    fn forget_drops_every_block() {
        let (dir, smgr) = scratch("forget");
        for r in [2, 3] {
            smgr.create(&rel(r), Fork::Main).unwrap();
        }
        let mut pool = Pool::for_redo(&smgr, 128, false);
        // threshold 128 / 32 = 4 blocks: rel 1 is 3 (lookups), rel 2 is 20 (scan)
        for (r, n) in [(1, 3), (2, 20), (3, 3)] {
            for _ in 0..n {
                pool.extend(&smgr, rel(r), Fork::Main, |p| page::init(p, 0))
                    .unwrap();
                pool.touched.clear();
                pool.return_held();
            }
        }
        for (r, n) in [(1, 3), (2, 20)] {
            assert!((0..n).all(|b| pool.is_cached(rel(r), Fork::Main, b)));
            pool.forget(&smgr, rel(r));
            assert!((0..n + 2).all(|b| !pool.is_cached(rel(r), Fork::Main, b)));
        }
        assert!((0..3).all(|b| pool.is_cached(rel(3), Fork::Main, b)));
        drop(pool);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reader and a writer that wait for a block someone else has out
    /// (its lock, or its read in progress) count one hit each, not one
    /// per wait: stock's waiter counts a hit once (WaitReadBuffers), and
    /// a lock wait none.
    #[test]
    fn waiters_count_one_hit() {
        let (dir, smgr) = scratch("waithit");
        let sh = Arc::new(Shared::new(16, SharedWal::default(), false, smgr.clone()));
        let tag = (rel(1), Fork::Main, 0);
        let mut w = Pool::new(sh.clone(), Default::default(), false, false);
        w.extend(&smgr, rel(1), Fork::Main, |p| page::init(p, 0))
            .unwrap();
        w.touched.clear();
        w.return_held();
        w.page(&smgr, false, rel(1), Fork::Main, 0).unwrap();
        let reader = {
            let (sh, smgr) = (sh.clone(), smgr.clone());
            std::thread::spawn(move || {
                let io = SessionIo::default();
                sh.read(&io, &smgr, tag, &mut new_page()).unwrap();
                io.buffer_usage()
            })
        };
        let writer = {
            let (sh, smgr) = (sh.clone(), smgr.clone());
            std::thread::spawn(move || {
                let io = Arc::new(SessionIo::default());
                let mut w2 = Pool::new(sh, io.clone(), false, false);
                w2.page(&smgr, false, rel(1), Fork::Main, 0).unwrap();
                w2.return_held();
                drop(w2);
                io.buffer_usage()
            })
        };
        // both pinned the frame and wait for it
        std::thread::sleep(Duration::from_millis(100));
        w.return_held();
        for u in [reader.join().unwrap(), writer.join().unwrap()] {
            assert_eq!((u.hits, u.reads), (1, 0));
        }
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Readers on four threads copy pages while a writer changes them
    /// through a pool too small to hold them all: no read sees a page
    /// half changed or another block's page.
    #[test]
    fn readers_see_whole_pages() {
        let (dir, smgr) = scratch("concurrent");
        let sh = Arc::new(Shared::new(16, SharedWal::default(), false, smgr.clone()));
        const N: u32 = 64;
        {
            let mut w = Pool::new(sh.clone(), Default::default(), true, false);
            for b in 0..N {
                w.extend(&smgr, rel(1), Fork::Main, |p| {
                    page::init(p, 0);
                    p[100..104].copy_from_slice(&b.to_le_bytes());
                })
                .unwrap();
                w.touched.clear();
                w.return_held();
            }
        }
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let readers: Vec<_> = (0..4)
            .map(|k| {
                let (sh, smgr, stop) = (sh.clone(), smgr.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut buf = Box::new([0u8; BLCKSZ]);
                    let mut n = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        let b = (n as u32 * 7 + k) % N;
                        let (_, ok) = sh
                            .read(
                                &Default::default(),
                                &smgr,
                                (rel(1), Fork::Main, b),
                                &mut buf,
                            )
                            .unwrap();
                        assert!(ok);
                        assert_eq!(buf[100..104], b.to_le_bytes(), "block {b}");
                        assert_eq!(buf[300..308], buf[1000..1008], "torn page {b}");
                        n += 1;
                    }
                    n
                })
            })
            .collect();
        let mut w = Pool::new(sh.clone(), Default::default(), true, false);
        for round in 1..=300u64 {
            for b in (round as u32 % 5..N).step_by(5) {
                let p = w.page(&smgr, false, rel(1), Fork::Main, b).unwrap();
                p[300..308].copy_from_slice(&round.to_le_bytes());
                std::thread::yield_now();
                p[1000..1008].copy_from_slice(&round.to_le_bytes());
            }
            w.touched.clear();
            w.return_held();
        }
        drop(w);
        stop.store(true, Ordering::Relaxed);
        for r in readers {
            assert!(r.join().unwrap() > 0);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
