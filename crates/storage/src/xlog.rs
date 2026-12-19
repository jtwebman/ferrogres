//! The write-ahead log in stock's format: records (src/include/access/
//! xlogrecord.h, assembled like xloginsert.c `XLogRecordAssemble`, full-page
//! images with the hole left out, `wal_compression` off), pages and segments
//! (xlog_internal.h, xlog.c `CopyXLogRecordToWAL` / `AdvanceXLInsertBuffer`),
//! `XLogFlush`, and checkpoint records with their `pg_control` update
//! (xlog.c `CreateCheckPoint`, layouts in pg_control.h).
//!
//! WAL continues stock's: [`Wal::open`] finds the end of WAL after stock's
//! (or our) clean shutdown, the last record being that shutdown checkpoint.
//! Records are appended to an in-memory tail under the WAL lock; complete
//! pages go to the segment files (`pg_wal/<tli><log><seg>`,
//! `wal_segment_size` from `pg_control`) when the tail grows, everything
//! at a flush, written under a separate write lock ([`WalIo`]) so inserts
//! go on during a commit's write and fsync. File
//! I/O goes through [`Smgr`]'s path-based calls, like `pg_control`.
//!
//! Reading it back and replaying it is [`crate::xlogreader`] and
//! [`crate::xlogrecovery`].

use crate::control::{self, CONTROL_DATA_SIZE, CRC_OFFSET};
use crate::xlogarchive;
use crate::{BLCKSZ, Fork, Oid, RelFileLocator, Smgr, crc32c_parts, u16_at, u32_at, u64_at};
use errors::{PgError, Result, Severity, error, report, sqlstate};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};

pub type Lsn = u64;

pub(crate) const XLOG_BLCKSZ: u64 = 8192;
const SHORT_PHD: u64 = 24;
const LONG_PHD: u64 = 40;
const XLP_FIRST_IS_CONTRECORD: u16 = 0x0001;
const XLP_LONG_HEADER: u16 = 0x0002;
/// `SizeOfXLogRecord`.
pub(crate) const RECORD_HEADER: usize = 24;
/// Write complete pages out once the in-memory tail is this big.
const TAIL_LIMIT: usize = 1 << 20;

// rmgrlist.h
pub const RM_XLOG_ID: u8 = 0;
const XLOG_SWITCH: u8 = 0x40;
const XLOG_PARAMETER_CHANGE: u8 = 0x60;
pub const RM_XACT_ID: u8 = 1;
pub const RM_SMGR_ID: u8 = 2;
pub const RM_CLOG_ID: u8 = 3;
pub const RM_COMMIT_TS_ID: u8 = 18;
pub const RM_DBASE_ID: u8 = 4;
pub const RM_TBLSPC_ID: u8 = 5;
pub const RM_MULTIXACT_ID: u8 = 6;
pub const RM_RELMAP_ID: u8 = 7;
pub const RM_STANDBY_ID: u8 = 8;
pub const RM_HEAP2_ID: u8 = 9;
pub const RM_HEAP_ID: u8 = 10;
pub const RM_BTREE_ID: u8 = 11;
pub const RM_HASH_ID: u8 = 12;
pub const RM_GIN_ID: u8 = 13;
pub const RM_GIST_ID: u8 = 14;
pub const RM_SEQ_ID: u8 = 15;
pub const RM_SPGIST_ID: u8 = 16;
pub const RM_BRIN_ID: u8 = 17;
pub const RM_MAX_BUILTIN_ID: u8 = 21;

/// `RmgrTable[].rm_name` for the built-in resource managers.
pub const RMGR_NAMES: [&str; 22] = [
    "XLOG",
    "Transaction",
    "Storage",
    "CLOG",
    "Database",
    "Tablespace",
    "MultiXact",
    "RelMap",
    "Standby",
    "Heap2",
    "Heap",
    "Btree",
    "Hash",
    "Gin",
    "Gist",
    "Sequence",
    "SPGist",
    "BRIN",
    "CommitTs",
    "ReplicationOrigin",
    "Generic",
    "LogicalMessage",
];

// pg_control.h
pub const XLOG_CHECKPOINT_SHUTDOWN: u8 = 0x00;
pub const XLOG_CHECKPOINT_ONLINE: u8 = 0x10;
pub const XLOG_NEXTOID: u8 = 0x30;
pub const XLOG_FPI: u8 = 0xB0;
pub const XLOG_FPI_FOR_HINT: u8 = 0xA0;
pub const XLOG_CHECKPOINT_REDO: u8 = 0xE0;
pub const XLOG_LOGICAL_DECODING_STATUS_CHANGE: u8 = 0xF0;
/// `XLR_SPECIAL_REL_UPDATE`.
pub const XLR_SPECIAL_REL_UPDATE: u8 = 0x01;

// xloginsert.h
pub const REGBUF_FORCE_IMAGE: u8 = 0x01;
pub const REGBUF_NO_IMAGE: u8 = 0x02;
pub const REGBUF_WILL_INIT: u8 = 0x04 | 0x02;
pub const REGBUF_STANDARD: u8 = 0x08;
pub const REGBUF_KEEP_DATA: u8 = 0x10;
/// Registered only to hold a lock; the page is not changed (nor stamped).
pub const REGBUF_NO_CHANGE: u8 = 0x20;

// xlogrecord.h
const BKPBLOCK_HAS_IMAGE: u8 = 0x10;
const BKPBLOCK_HAS_DATA: u8 = 0x20;
const BKPBLOCK_WILL_INIT: u8 = 0x40;
const BKPBLOCK_SAME_REL: u8 = 0x80;
const BKPIMAGE_HAS_HOLE: u8 = 0x01;
const BKPIMAGE_APPLY: u8 = 0x02;
const BKPIMAGE_COMPRESS_PGLZ: u8 = 0x04;
const BKPIMAGE_COMPRESS_LZ4: u8 = 0x08;
const BKPIMAGE_COMPRESS_ZSTD: u8 = 0x10;

/// `wal_sync_method` (`WalSyncMethod`): how a WAL flush makes it durable
/// ([`Smgr::sync_by`]).
pub const SYNC_METHOD_FSYNC: u8 = 0;
pub const SYNC_METHOD_FDATASYNC: u8 = 1;
pub const SYNC_METHOD_OPEN: u8 = 2;
pub const SYNC_METHOD_WRITETHROUGH: u8 = 3;
pub const SYNC_METHOD_OPEN_DSYNC: u8 = 4;

/// The `wal_sync_method` setting's value as a method.
pub fn wal_sync_method(name: &str) -> u8 {
    match name {
        "fdatasync" => SYNC_METHOD_FDATASYNC,
        "open_sync" => SYNC_METHOD_OPEN,
        "fsync_writethrough" => SYNC_METHOD_WRITETHROUGH,
        "open_datasync" => SYNC_METHOD_OPEN_DSYNC,
        _ => SYNC_METHOD_FSYNC,
    }
}

/// `wal_compression` (`WalCompression`): how full-page images are
/// compressed.
pub const WAL_COMPRESSION_NONE: u8 = 0;
pub const WAL_COMPRESSION_PGLZ: u8 = 1;
pub const WAL_COMPRESSION_LZ4: u8 = 2;
pub const WAL_COMPRESSION_ZSTD: u8 = 3;

/// The `wal_compression` setting's (canonical) value as a method.
pub fn wal_compression(name: &str) -> u8 {
    match name {
        "pglz" => WAL_COMPRESSION_PGLZ,
        "lz4" => WAL_COMPRESSION_LZ4,
        "zstd" => WAL_COMPRESSION_ZSTD,
        _ => WAL_COMPRESSION_NONE,
    }
}

/// `XLogCompressBackupBlock`: `src` (the page without its hole) compressed
/// by `method`, with its `BKPIMAGE_COMPRESS_*` flag, if that saves more
/// than the 2 bytes a compressed image with a hole adds.
// matches src/backend/access/transam/xloginsert.c XLogCompressBackupBlock
fn compress_image(src: &[u8], method: u8, hole: bool) -> Option<(Vec<u8>, u8)> {
    let (out, flag) = match method {
        WAL_COMPRESSION_PGLZ => (types::pglz::compress(src)?, BKPIMAGE_COMPRESS_PGLZ),
        WAL_COMPRESSION_LZ4 => (types::lz4::compress_default(src)?, BKPIMAGE_COMPRESS_LZ4),
        // ponytail: ruzstd's fastest level (about zstd's 1) where stock
        // uses ZSTD_CLEVEL_DEFAULT (3); any zstd frame decodes the same
        WAL_COMPRESSION_ZSTD => (
            ruzstd::encoding::compress_to_vec(src, ruzstd::encoding::CompressionLevel::Fastest),
            BKPIMAGE_COMPRESS_ZSTD,
        ),
        _ => return None,
    };
    (out.len() + if hole { 2 } else { 0 } < src.len()).then_some((out, flag))
}
const XLR_BLOCK_ID_DATA_SHORT: u8 = 255;
const XLR_BLOCK_ID_DATA_LONG: u8 = 254;
/// `XLR_MAX_BLOCK_ID` + 1: block references per record.
pub const MAX_BLOCKS: usize = 33;

/// `sizeof(CheckPoint)`.
const SIZEOF_CHECKPOINT: usize = 96;
/// `offsetof(ControlFileData, checkPointCopy)`.
pub(crate) const CONTROL_CHECKPOINT_COPY: usize = 40;
/// `minRecoveryPoint`, then `minRecoveryPointTLI`.
pub(crate) const CONTROL_MIN_RECOVERY: usize = 144;
/// `ControlFileData.track_commit_timestamp`.
pub(crate) const CONTROL_TRACK_COMMIT_TS: usize = 208;
pub const PG_CONTROL_FILE_SIZE: usize = 8192;

pub const DB_SHUTDOWNED: u32 = 1;
pub const DB_IN_CRASH_RECOVERY: u32 = 4;
pub const DB_IN_PRODUCTION: u32 = 6;

/// A block reference (`XLogRegisterBuffer` + `XLogRegisterBufData`).
#[derive(Clone, Debug)]
pub struct BlockRef {
    pub id: u8,
    pub rel: RelFileLocator,
    pub fork: Fork,
    pub blk: u32,
    /// `REGBUF_*`.
    pub flags: u8,
    pub data: Vec<u8>,
}

/// A record to insert (`XLogBeginInsert` ... `XLogInsert`).
#[derive(Clone, Debug, Default)]
pub struct Record {
    pub rmid: u8,
    /// rmgr bits plus maybe `XLR_SPECIAL_REL_UPDATE`.
    pub info: u8,
    /// `xl_xid`: `GetCurrentTransactionIdIfAny`.
    pub xid: u32,
    pub blocks: Vec<BlockRef>,
    pub main: Vec<u8>,
    /// `XLOG_INCLUDE_ORIGIN`: the session's replication origin (0: none).
    pub origin: u16,
}

impl Record {
    pub fn new(rmid: u8, info: u8, xid: u32) -> Record {
        Record {
            rmid,
            info,
            xid,
            ..Default::default()
        }
    }

    /// `XLogRegisterBuffer`; returns the block's data to append to.
    pub fn block(
        &mut self,
        id: u8,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        flags: u8,
    ) -> &mut Vec<u8> {
        self.blocks.push(BlockRef {
            id,
            rel,
            fork,
            blk,
            flags,
            data: Vec::new(),
        });
        &mut self.blocks.last_mut().unwrap().data
    }
}

/// Little-endian appends for building record data.
pub trait Put {
    fn u8(&mut self, v: u8) -> &mut Self;
    fn u16(&mut self, v: u16) -> &mut Self;
    fn u32(&mut self, v: u32) -> &mut Self;
    fn u64(&mut self, v: u64) -> &mut Self;
    fn locator(&mut self, r: &RelFileLocator) -> &mut Self;
}

impl Put for Vec<u8> {
    fn u8(&mut self, v: u8) -> &mut Self {
        self.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.extend_from_slice(&v.to_le_bytes());
        self
    }
    /// `RelFileLocator`: spcOid, dbOid, relNumber.
    fn locator(&mut self, r: &RelFileLocator) -> &mut Self {
        self.u32(r.spc).u32(r.db).u32(r.rel)
    }
}

/// `PageGetLSN`.
pub fn page_lsn(p: &[u8]) -> Lsn {
    (u32_at(p, 0) as u64) << 32 | u32_at(p, 4) as u64
}

/// `PageSetLSN`.
pub fn set_page_lsn(p: &mut [u8], lsn: Lsn) {
    p[0..4].copy_from_slice(&((lsn >> 32) as u32).to_le_bytes());
    p[4..8].copy_from_slice(&(lsn as u32).to_le_bytes());
}

/// The hole of a standard page (`pd_lower`..`pd_upper`), if it has one.
pub fn page_hole(p: &[u8]) -> Option<(usize, usize)> {
    let (lower, upper) = (u16_at(p, 12) as usize, u16_at(p, 14) as usize);
    (lower >= crate::page::HEADER_SIZE && upper > lower && upper <= BLCKSZ)
        .then_some((lower, upper))
}

/// `XLogRecordAssemble`: the record's bytes, header first (`xl_prev` and
/// the CRC still unset: see [`Wal::insert`]), given each block's page and
/// `RedoRecPtr`.
pub fn assemble(rec: &Record, pages: &[&[u8]], redo: Lsn) -> Vec<u8> {
    assemble_counted(
        rec,
        pages,
        redo,
        WAL_COMPRESSION_NONE,
        &mut WalUsage::default(),
    )
}

/// [`assemble`] with full page images compressed by `compression`
/// (`wal_compression`), adding the images it took to `usage`.
pub fn assemble_counted(
    rec: &Record,
    pages: &[&[u8]],
    redo: Lsn,
    compression: u8,
    usage: &mut WalUsage,
) -> Vec<u8> {
    let mut out = Vec::new();
    assemble_into(rec, pages, redo, compression, usage, &mut out);
    out
}

/// What block `b` (on `page`) puts in its record: whether its image and
/// its data go in, and the hole (offset, length) its image leaves out.
fn block_plan(b: &BlockRef, page: &[u8], redo: Lsn) -> (bool, bool, usize, usize) {
    let needs_backup = if b.flags & REGBUF_FORCE_IMAGE != 0 {
        true
    } else if b.flags & REGBUF_NO_IMAGE != 0 {
        false
    } else {
        page_lsn(page) <= redo
    };
    let needs_data = !b.data.is_empty() && (b.flags & REGBUF_KEEP_DATA != 0 || !needs_backup);
    let hole = match (needs_backup && b.flags & REGBUF_STANDARD != 0)
        .then(|| page_hole(page))
        .flatten()
    {
        Some((lo, up)) => (lo, up - lo),
        None => (0, 0),
    };
    (needs_backup, needs_data, hole.0, hole.1)
}

/// [`assemble_counted`] into `out` (cleared first, its room reused): the
/// headers, then the images, block data and main data in the same order.
pub(crate) fn assemble_into(
    rec: &Record,
    pages: &[&[u8]],
    redo: Lsn,
    compression: u8,
    usage: &mut WalUsage,
    out: &mut Vec<u8>,
) {
    // Room for the headers (at most 27 bytes a block, 8 for origin and
    // main data's) and the data: no regrowth unless an image is taken.
    let cap = RECORD_HEADER
        + rec.blocks.iter().map(|b| 27 + b.data.len()).sum::<usize>()
        + 8
        + rec.main.len();
    out.clear();
    out.reserve(cap);
    out.resize(RECORD_HEADER, 0);
    // compressed images, by block index (none without wal_compression)
    let mut images: Vec<(usize, Vec<u8>)> = Vec::new();
    let mut prev_rel: Option<RelFileLocator> = None;
    for (i, (b, page)) in rec.blocks.iter().zip(pages).enumerate() {
        let (needs_backup, needs_data, hole_off, hole_len) = block_plan(b, page, redo);
        let mut fork_flags = b.fork as u8;
        if b.flags & REGBUF_WILL_INIT == REGBUF_WILL_INIT {
            fork_flags |= BKPBLOCK_WILL_INIT;
        }
        let mut image = None;
        if needs_backup {
            fork_flags |= BKPBLOCK_HAS_IMAGE;
            let (lo, hi) = (&page[..hole_off], &page[hole_off + hole_len..]);
            let mut info = BKPIMAGE_APPLY;
            if hole_len != 0 {
                info |= BKPIMAGE_HAS_HOLE;
            }
            // a compressed image with a hole has its hole length after
            // the image header (XLogRecordBlockCompressHeader)
            let mut cbimg = None;
            let mut len = lo.len() + hi.len();
            let compressed = (compression != 0)
                .then(|| compress_image(&[lo, hi].concat(), compression, hole_len != 0))
                .flatten();
            if let Some((c, flag)) = compressed {
                info |= flag;
                len = c.len();
                cbimg = (hole_len != 0).then_some(hole_len as u16);
                images.push((i, c));
            }
            image = Some((len as u16, hole_off as u16, info, cbimg));
            usage.fpi += 1;
            usage.fpi_bytes += len as u64;
        }
        if needs_data {
            fork_flags |= BKPBLOCK_HAS_DATA;
        }
        let samerel = prev_rel == Some(b.rel);
        if samerel {
            fork_flags |= BKPBLOCK_SAME_REL;
        }
        prev_rel = Some(b.rel);
        out.u8(b.id)
            .u8(fork_flags)
            .u16(if needs_data { b.data.len() as u16 } else { 0 });
        if let Some((len, off, info, cbimg)) = image {
            out.u16(len).u16(off).u8(info);
            if let Some(hole_len) = cbimg {
                out.u16(hole_len);
            }
        }
        if !samerel {
            out.locator(&b.rel);
        }
        out.u32(b.blk);
    }
    if rec.origin != 0 {
        out.u8(253).u16(rec.origin); // XLR_BLOCK_ID_ORIGIN
    }
    if !rec.main.is_empty() {
        if rec.main.len() > 255 {
            out.u8(XLR_BLOCK_ID_DATA_LONG).u32(rec.main.len() as u32);
        } else {
            out.u8(XLR_BLOCK_ID_DATA_SHORT).u8(rec.main.len() as u8);
        }
    }
    // the data after the headers: each block's image and data, as planned
    // above (the plan is the same the second time), then the main data
    let mut images = images.into_iter().peekable();
    for (i, (b, page)) in rec.blocks.iter().zip(pages).enumerate() {
        let (needs_backup, needs_data, hole_off, hole_len) = block_plan(b, page, redo);
        if needs_backup {
            match images.next_if(|(j, _)| *j == i) {
                Some((_, c)) => out.extend_from_slice(&c),
                None => {
                    out.extend_from_slice(&page[..hole_off]);
                    out.extend_from_slice(&page[hole_off + hole_len..]);
                }
            }
        }
        if needs_data {
            out.extend_from_slice(&b.data);
        }
    }
    out.extend_from_slice(&rec.main);
    let total = out.len();
    out[0..4].copy_from_slice(&(total as u32).to_le_bytes());
    out[4..8].copy_from_slice(&rec.xid.to_le_bytes());
    out[16] = rec.info;
    out[17] = rec.rmid;
}

fn bad_wal(lsn: u64) -> PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "invalid checkpoint record at %X/%08X",
        (lsn >> 32) as u32,
        lsn as u32
    )
}

/// The WAL insert position, its unwritten tail, and `pg_control`.
#[derive(Debug)]
pub struct Wal {
    seg_size: u64,
    tli: u32,
    sysid: u64,
    magic: u16,
    /// The `CheckPoint` last written (`ControlFile->checkPointCopy`).
    checkpoint: Vec<u8>,
    /// Start of the last record (`xl_prev` of the next one).
    prev: Lsn,
    /// `RedoRecPtr`: blocks whose LSN is at most this get a full-page image.
    pub redo: Lsn,
    /// WAL bytes from `tail_start` (a page start) to the insert position,
    /// page headers included; pages before the one `io.written` is in
    /// go at the next [`Wal::take_chunk`].
    tail: Vec<u8>,
    tail_start: u64,
    /// Writing and fsyncing, done outside the lock this `Wal` is under.
    io: Arc<WalIo>,
    /// `pg_control` as last written.
    pub control: Vec<u8>,
    /// `pg_control` says "in production" (we wrote since the last shutdown).
    pub writing: bool,
    /// What `pg_stat_wal` counts, since this WAL was opened.
    pub stats: WalStats,
    /// What the last [`Self::insert`] added to `pgWalUsage` (no images).
    pub last: WalUsage,
    /// The GUCs segment recycling and WAL-volume checkpoints follow.
    pub settings: WalSettings,
    /// `CheckPointDistanceEstimate`: WAL bytes per checkpoint cycle.
    distance_estimate: f64,
    /// `PrevCheckPointDistance`, and the WAL segments the last checkpoint
    /// added, removed and recycled (`CheckpointStats`).
    pub(crate) prev_distance: u64,
    pub(crate) ckpt_segs: [u32; 3],
    /// Called after each flush (`WalSndWakeupProcessRequests`).
    pub(crate) wakeup: std::sync::Arc<crate::slot::WalSndWakeup>,
    /// `XLogGetReplicationSlotMinimumLSN` as of the running checkpoint:
    /// segments from its on are kept (0: no slot holds WAL).
    pub(crate) slot_min_lsn: Lsn,
}

/// xlog.h `WALAvailability`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalAvailability {
    InvalidLsn,
    Reserved,
    Extended,
    Unreserved,
    Removed,
}

/// `max_wal_size`, `min_wal_size`, `wal_keep_size` (MB),
/// `checkpoint_completion_target` and `wal_recycle`.
#[derive(Clone, Copy, Debug)]
pub struct WalSettings {
    pub max_wal_size_mb: u64,
    pub min_wal_size_mb: u64,
    pub wal_keep_size_mb: u64,
    /// `max_slot_wal_keep_size` (MB; -1: no limit).
    pub max_slot_wal_keep_size_mb: i64,
    /// `idle_replication_slot_timeout` (seconds; 0: off).
    pub idle_slot_timeout_secs: u32,
    pub completion_target: f64,
    pub recycle: bool,
    /// `archive_mode` ([`crate::xlogarchive::ARCHIVE_MODE_OFF`] ...).
    pub archive_mode: u8,
    /// `wal_sync_method` ([`SYNC_METHOD_FSYNC`] ...).
    pub sync_method: u8,
}

impl Default for WalSettings {
    fn default() -> Self {
        WalSettings {
            max_wal_size_mb: 1024,
            min_wal_size_mb: 80,
            wal_keep_size_mb: 0,
            max_slot_wal_keep_size_mb: -1,
            idle_slot_timeout_secs: 0,
            completion_target: 0.9,
            recycle: true,
            archive_mode: 0,
            sync_method: SYNC_METHOD_FSYNC,
        }
    }
}

/// This thread's `pgWalUsage`: records, full page images, bytes, full
/// page image bytes (for vacuum's log report).
#[derive(Clone, Copy, Default, Debug)]
pub struct WalUsage {
    pub records: u64,
    pub fpi: u64,
    pub bytes: u64,
    pub fpi_bytes: u64,
}

/// A record assembled outside the WAL lock ([`assemble_for`]).
pub(crate) struct Assembled {
    /// (the caller's buffer: given back after [`insert_counted`])
    pub bytes: Vec<u8>,
    /// CRC (unfinished) of the bytes after the header.
    crc: u32,
    /// The `RedoRecPtr` its full-page images were decided by.
    redo: Lsn,
    usage: WalUsage,
}

/// `XLogRecordAssemble` (with the data CRC) outside the WAL lock, by the
/// redo pointer this session last saw; [`insert_counted`] inserts it.
/// The bytes go in `bytes` (its room reused).
pub(crate) fn assemble_for(
    rec: &Record,
    pages: &[&[u8]],
    io: &crate::bufmgr::SessionIo,
    mut bytes: Vec<u8>,
) -> Assembled {
    let mut usage = WalUsage::default();
    let redo = io.redo.load(Ordering::Relaxed);
    let method = io.wal_compression.load(Ordering::Relaxed);
    assemble_into(rec, pages, redo, method, &mut usage, &mut bytes);
    let crc = crate::crc32c_update(!0, &bytes[RECORD_HEADER..]);
    Assembled {
        bytes,
        crc,
        redo,
        usage,
    }
}

/// Insert `a` (the assembly of `rec` with `pages`), adding what it took
/// to `io`; assembled again first if a checkpoint moved the redo pointer
/// since (`XLogInsertRecord` returning `InvalidXLogRecPtr` when
/// `RedoRecPtr` changed).
pub(crate) fn insert_counted(
    w: &mut Wal,
    smgr: &Smgr,
    a: &mut Assembled,
    rec: &Record,
    pages: &[&[u8]],
    io: &crate::bufmgr::SessionIo,
) -> Result<Lsn> {
    // XLogInsertRecord: `RedoRecPtr = Insert->RedoRecPtr`
    io.redo.store(w.redo, Ordering::Relaxed);
    if a.redo != w.redo {
        *a = assemble_for(rec, pages, io, std::mem::take(&mut a.bytes));
    }
    let lsn = w.insert_crc(smgr, &mut a.bytes, a.crc)?;
    // xlog.c XLogInsertRecord: `pgWalUsage.wal_fpi += num_fpi`
    w.stats.fpi += a.usage.fpi;
    w.stats.fpi_bytes += a.usage.fpi_bytes;
    let mut u = a.usage;
    u.records = w.last.records;
    u.bytes = w.last.bytes;
    io.add_wal(u);
    Ok(lsn)
}

/// `WalUsage` and the WAL I/O counts.
#[derive(Clone, Copy, Default, Debug)]
pub struct WalStats {
    pub records: u64,
    pub bytes: u64,
    pub fpi: u64,
    pub fpi_bytes: u64,
    pub writes: u64,
    pub fsyncs: u64,
}

/// `WALWriteLock` and `LogwrtResult` (xlog.c `XLogCtlData`): WAL is
/// written and fsynced under `lock`, while inserts go on under the WAL's
/// own lock. The write lock is only ever taken holding the WAL lock
/// (checkpoints, segment switch, a full tail wait for it there; the
/// commit path only takes it if free, see [`Wal::chunk_unless_flushed`]),
/// so its holder has the WAL up to the insert position as of then, and
/// writes and fsyncs it after letting go of the WAL lock: see
/// [`flush_upto`].
#[derive(Debug, Default)]
pub(crate) struct WalIo {
    /// Whether the lock is held, [`Writer`] while it isn't, and how many
    /// times it was let go, and how many wait on `free`. The mutex is
    /// only held briefly: a pthread mutex held across the I/O hands itself
    /// to waiters one by one (a convoy that idles the disk).
    state: Mutex<(bool, Writer, u64, u32)>,
    free: Condvar,
    /// `LogwrtResult.Write`, `.Flush`: written, durable up to here.
    written: AtomicU64,
    flushed: AtomicU64,
    /// A failed write: WAL is unusable from then on (stock PANICs).
    failed: OnceLock<PgError>,
    writes: AtomicU64,
    fsyncs: AtomicU64,
    /// A checkpoint is due by WAL volume (`RequestCheckpoint(CHECKPOINT_CAUSE_XLOG)`).
    checkpoint_wanted: AtomicBool,
}

/// [`WalIo`]'s write lock held; let go (and the waiters woken) on drop.
pub(crate) struct WriteLock {
    io: Arc<WalIo>,
    w: Writer,
}

impl Drop for WriteLock {
    fn drop(&mut self) {
        let mut g = self.io.state();
        g.1 = std::mem::take(&mut self.w);
        g.0 = false;
        g.2 += 1;
        // (no futex wake per commit when nobody waits)
        let waiters = g.3 > 0;
        drop(g);
        if waiters {
            self.io.free.notify_all();
        }
    }
}

impl std::ops::Deref for WriteLock {
    type Target = Writer;
    fn deref(&self) -> &Writer {
        &self.w
    }
}

impl std::ops::DerefMut for WriteLock {
    fn deref_mut(&mut self) -> &mut Writer {
        &mut self.w
    }
}

/// What only the holder of [`WalIo`]'s lock touches.
#[derive(Debug, Default)]
pub(crate) struct Writer {
    /// Segments written since the last fsync, and the one last made full size.
    unsynced: Vec<String>,
    ready_seg: Option<u64>,
    /// [`Chunk::data`]'s buffer between writes: a fresh one each time
    /// would be mapped and unmapped when large (every thread's TLB
    /// flushed).
    buf: Vec<u8>,
}

/// WAL inserted but not yet written, copied out under the WAL lock
/// (complete: copying a record into the tail happens under that lock, so
/// no insertion is in progress up to `end`; stock's
/// `WaitXLogInsertionsToFinish`), with what writing it needs.
pub(crate) struct Chunk {
    io: Arc<WalIo>,
    /// `data` starts at this page start; whole pages, the last zero-padded.
    start: u64,
    data: Vec<u8>,
    /// The WAL position it covers (`XLogwrtRqst.Write`).
    end: u64,
    seg_size: u64,
    tli: u32,
    sync_method: u8,
    archive_mode: u8,
    /// A segment finished from this one on calls for a checkpoint.
    ckpt_seg: u64,
    wakeup: std::sync::Arc<crate::slot::WalSndWakeup>,
}

/// What [`Wal::chunk_unless_flushed`] found.
pub(crate) enum Take {
    /// Durable up to the LSN already (or no WAL).
    Done,
    /// The write lock is held by another flush, let go `released` times
    /// so far: wait for the next release, then look again unless durable
    /// up to `lsn` by then.
    Busy {
        io: Arc<WalIo>,
        released: u64,
        lsn: Lsn,
    },
    /// The write lock, and the WAL inserted so far to write under it.
    Mine(WriteLock, Chunk),
}

/// `XLogFlush`'s loop: `take` looks under the WAL lock whether WAL is
/// durable up to some LSN; if not, it takes the write lock if free, with
/// a copy of everything inserted so far (stock writes up to `insertpos`),
/// which is written and fsynced without the WAL lock. If another flush
/// holds the write lock, wait until it lets go and look again
/// (`LWLockAcquireOrWait`): that flush most likely covered ours too (group
/// commit). Only the holder copies the WAL, so waiters cost nothing more
/// as more sessions commit at once.
// matches src/backend/access/transam/xlog.c XLogFlush
pub(crate) fn flush_upto(smgr: &Smgr, mut take: impl FnMut() -> Result<Take>) -> Result<()> {
    loop {
        match take()? {
            Take::Done => return Ok(()),
            Take::Busy { io, released, lsn } => {
                io.wait_release(released);
                if io.flushed() >= lsn {
                    return Ok(());
                }
            }
            Take::Mine(mut st, mut c) => {
                let io = c.io.clone();
                io.write(&mut st, smgr, &mut c)?;
                io.sync(&mut st, smgr, c.sync_method, &c.wakeup)?;
                drop(st);
                c.wakeup.wake();
                return Ok(());
            }
        }
    }
}

impl WalIo {
    fn at(pos: u64) -> WalIo {
        WalIo {
            written: AtomicU64::new(pos),
            flushed: AtomicU64::new(pos),
            ..Default::default()
        }
    }

    fn state(&self) -> MutexGuard<'_, (bool, Writer, u64, u32)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take the write lock, waiting for it if held.
    fn lock(self: &Arc<Self>) -> WriteLock {
        let mut g = self.state();
        while g.0 {
            g.3 += 1;
            g = self.free.wait(g).unwrap_or_else(|e| e.into_inner());
            g.3 -= 1;
        }
        g.0 = true;
        let w = std::mem::take(&mut g.1);
        WriteLock {
            io: self.clone(),
            w,
        }
    }

    /// The write lock if free, else how many times it was let go so far.
    fn try_lock(self: &Arc<Self>) -> std::result::Result<WriteLock, u64> {
        let mut g = self.state();
        if g.0 {
            return Err(g.2);
        }
        g.0 = true;
        let w = std::mem::take(&mut g.1);
        Ok(WriteLock {
            io: self.clone(),
            w,
        })
    }

    /// `LWLockAcquireOrWait`'s wait: until the write lock is let go for
    /// the time after `released`. Not until it is free: under load the
    /// next writer has it again before a woken waiter looks, and a waiter
    /// whose WAL that release made durable would sit through one more
    /// flush.
    fn wait_release(&self, released: u64) {
        let mut g = self.state();
        while g.0 && g.2 == released {
            g.3 += 1;
            g = self.free.wait(g).unwrap_or_else(|e| e.into_inner());
            g.3 -= 1;
        }
    }

    fn flushed(&self) -> Lsn {
        self.flushed.load(Ordering::Acquire)
    }

    fn check(&self) -> Result<()> {
        self.failed.get().map_or(Ok(()), |e| Err(e.clone()))
    }

    /// `XLogWrite`'s write part: `c` to its segments unless WAL past it
    /// was written already (a newer chunk got the lock first); pages
    /// before the one `written` is in are skipped, they are on disk.
    fn write(&self, st: &mut Writer, smgr: &Smgr, c: &mut Chunk) -> Result<()> {
        let r = self.check().and_then(|()| self.write_inner(st, smgr, c));
        st.buf = std::mem::take(&mut c.data);
        if let Err(e) = &r {
            let _ = self.failed.set(e.clone());
        }
        r
    }

    fn write_inner(&self, st: &mut Writer, smgr: &Smgr, c: &Chunk) -> Result<()> {
        let written = self.written.load(Ordering::Acquire);
        if c.end <= written {
            return Ok(());
        }
        // matches xlog.c get_sync_bit: open_datasync/open_sync write
        // through an O_DSYNC/O_SYNC descriptor, durable on return
        let bit = Smgr::sync_bit(c.sync_method);
        let stop = c.start + c.data.len() as u64;
        let mut pos = c.start.max(written - written % XLOG_BLCKSZ);
        while pos < stop {
            let seg = pos / c.seg_size;
            let n = (c.seg_size - pos % c.seg_size).min(stop - pos);
            let name = seg_file_name(c.tli, seg, c.seg_size);
            let path = format!("pg_wal/{name}");
            // matches xlog.c XLogWrite: failing to make or write a
            // segment is a PANIC (in a critical section)
            if st.ready_seg != Some(seg) {
                // XLogFileInit: zero-filled, then the file and pg_wal
                // fsynced, so the segment survives a crash as a whole
                (smgr.extend_file(&path, c.seg_size))
                    .and_then(|()| smgr.sync(&path))
                    .and_then(|()| smgr.sync("pg_wal"))
                    .map_err(|mut e| {
                        e.severity = Severity::Panic;
                        e
                    })?;
                st.ready_seg = Some(seg);
            }
            let at = pos % c.seg_size;
            let off = (pos - c.start) as usize;
            let bytes = &c.data[off..off + n as usize];
            (smgr.try_write_at_with(&path, at, bytes, bit)).map_err(|e| {
                let (code, m) = crate::smgr::file_error(&e);
                report!(
                    Panic,
                    code,
                    "could not write to log file \"%s\" at offset %u, length %zu: %m",
                    &name,
                    at as u32,
                    n as usize,
                    m
                )
            })?;
            if bit == 0 && !st.unsynced.contains(&path) {
                st.unsynced.push(path.clone());
            }
            pos += n;
            // (a zero-padded last page doesn't finish its segment)
            if !pos.is_multiple_of(c.seg_size) || c.end < pos {
                continue;
            }
            // matches xlog.c XLogWrite: a finished segment is fsynced at
            // once, marked for the archiver (XLogArchiveNotifySeg) and may
            // call for a checkpoint (XLogCheckpointNeeded).
            if c.archive_mode != xlogarchive::ARCHIVE_MODE_OFF {
                smgr.sync(&path)?;
                st.unsynced.retain(|p| *p != path);
                xlogarchive::notify(smgr, &name);
            }
            if seg + 1 >= c.ckpt_seg {
                self.checkpoint_wanted.store(true, Ordering::Relaxed);
            }
        }
        self.writes.fetch_add(1, Ordering::Relaxed);
        self.written.store(c.end, Ordering::Release);
        Ok(())
    }

    /// `XLogWrite`'s flush part: fsync what was written (nothing to do
    /// for `open_datasync`/`open_sync`), then it's durable; published for
    /// lock-free readers in `wakeup` (whose walsenders the caller wakes
    /// once it let go of the lock).
    fn sync(
        &self,
        st: &mut Writer,
        smgr: &Smgr,
        method: u8,
        wakeup: &crate::slot::WalSndWakeup,
    ) -> Result<()> {
        self.check()?;
        let upto = self.written.load(Ordering::Acquire);
        self.fsyncs
            .fetch_add(st.unsynced.len() as u64, Ordering::Relaxed);
        for p in std::mem::take(&mut st.unsynced) {
            if let Err(e) = smgr.sync_by(&p, method) {
                let _ = self.failed.set(e.clone());
                return Err(e);
            }
        }
        self.flushed.fetch_max(upto, Ordering::AcqRel);
        (wakeup.flushed).fetch_max(upto, Ordering::AcqRel);
        Ok(())
    }
}

impl Wal {
    /// Read the last checkpoint and check it is the end of WAL. `control`
    /// is `ControlFile.raw`.
    pub fn open(smgr: &Smgr, control: &[u8]) -> Result<Wal> {
        let ckpt = u64_at(control, 32);
        let cp = &control[CONTROL_CHECKPOINT_COPY..CONTROL_CHECKPOINT_COPY + SIZEOF_CHECKPOINT];
        let w = Wal::new(smgr, control)?;
        let head = w.read_bytes(smgr, ckpt, RECORD_HEADER)?.0;
        let len = u32_at(&head, 0) as usize;
        if len != RECORD_HEADER + 2 + SIZEOF_CHECKPOINT {
            return Err(bad_wal(ckpt));
        }
        let (rec, end) = w.read_bytes(smgr, ckpt, len)?;
        let ok = rec[17] == RM_XLOG_ID
            && rec[16] & 0xF0 == XLOG_CHECKPOINT_SHUTDOWN
            && rec[24] == XLR_BLOCK_ID_DATA_SHORT
            && rec[25] as usize == SIZEOF_CHECKPOINT
            && record_crc(&rec) == u32_at(&rec, 20)
            && rec[RECORD_HEADER + 2..] == *cp;
        if !ok {
            return Err(bad_wal(ckpt));
        }
        let insert = end.next_multiple_of(8);
        // Nothing may follow the checkpoint: zeros, or a stale page.
        let after = if insert.is_multiple_of(XLOG_BLCKSZ) {
            w.read_page(smgr, insert)
                .map(|p| u16_at(&p, 0) == w.magic && u64_at(&p, 8) == insert)
                .unwrap_or(false)
        } else {
            w.read_bytes(smgr, insert, 4)
                .map(|b| u32_at(&b.0, 0) != 0)?
        };
        if after {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "WAL continues after the last checkpoint at %X/%08X",
                (ckpt >> 32) as u32,
                ckpt as u32
            ));
        }
        w.at(smgr, insert, ckpt)
    }

    /// The WAL of the folder whose `pg_control` is `control`, not yet
    /// positioned (see [`Wal::at`]): enough to update `pg_control`.
    pub(crate) fn new(smgr: &Smgr, control: &[u8]) -> Result<Wal> {
        let ckpt = u64_at(control, 32);
        let cp = &control[CONTROL_CHECKPOINT_COPY..CONTROL_CHECKPOINT_COPY + SIZEOF_CHECKPOINT];
        let mut w = Wal {
            seg_size: u32_at(control, 240) as u64,
            tli: u32_at(cp, 8),
            sysid: u64_at(control, 0),
            magic: 0,
            checkpoint: cp.to_vec(),
            prev: ckpt,
            redo: u64_at(cp, 0),
            tail: Vec::new(),
            tail_start: 0,
            io: Default::default(),
            control: control[..CONTROL_DATA_SIZE].to_vec(),
            writing: false,
            stats: WalStats::default(),
            last: WalUsage::default(),
            settings: WalSettings::default(),
            distance_estimate: 0.0,
            prev_distance: 0,
            ckpt_segs: [0; 3],
            wakeup: Default::default(),
            slot_min_lsn: 0,
        };
        w.magic = match w.read_page(smgr, ckpt - ckpt % XLOG_BLCKSZ) {
            Ok(page) => u16_at(&page, 0),
            // no WAL yet (a backup restored without it, which recovery
            // fetches): the magic this version writes
            Err(_) if !smgr.file_exists(&w.seg_path(ckpt)) => crate::xlogreader::XLOG_PAGE_MAGIC,
            Err(e) => return Err(e),
        };
        Ok(w)
    }

    /// Continue the WAL at byte `insert` (the end of the last record, whose
    /// start is `prev`). Whatever follows `insert` on its page is zeroed
    /// when the page is next written.
    pub(crate) fn at(mut self, smgr: &Smgr, insert: u64, prev: Lsn) -> Result<Wal> {
        self.prev = prev;
        self.tail_start = insert - insert % XLOG_BLCKSZ;
        self.tail.clear();
        if !insert.is_multiple_of(XLOG_BLCKSZ) {
            let p = self.read_page(smgr, self.tail_start)?;
            self.tail = p[..(insert - self.tail_start) as usize].to_vec();
        }
        self.io = Arc::new(WalIo::at(insert));
        Ok(self)
    }

    /// The byte position the next record's bytes go to.
    fn insert_pos(&self) -> u64 {
        self.tail_start + self.tail.len() as u64
    }

    /// `GetXLogInsertRecPtr`: the LSN the next record will get.
    pub fn insert_lsn(&self) -> Lsn {
        let pos = self.insert_pos();
        if pos.is_multiple_of(XLOG_BLCKSZ) {
            pos + self.page_header_len(pos)
        } else {
            pos
        }
    }

    /// The end of the last record (`XactLastRecEnd`).
    pub fn end_lsn(&self) -> Lsn {
        self.insert_pos()
    }

    /// `GetFlushRecPtr`: durable up to here.
    pub fn flushed(&self) -> Lsn {
        self.io.flushed()
    }

    /// `wal_segment_size` in bytes.
    pub fn seg_size(&self) -> u64 {
        self.seg_size
    }

    /// `ThisTimeLineID`.
    pub fn timeline(&self) -> u32 {
        self.tli
    }

    /// Write on timeline `tli` from now on, branched off `prev`
    /// (`ThisTimeLineID`, `PrevTimeLineID` of the next checkpoint).
    pub(crate) fn set_timeline(&mut self, tli: u32, prev: u32) {
        self.tli = tli;
        self.checkpoint[8..12].copy_from_slice(&tli.to_le_bytes());
        self.checkpoint[12..16].copy_from_slice(&prev.to_le_bytes());
    }

    pub fn wal_level(&self) -> u32 {
        u32_at(&self.checkpoint, 20)
    }

    /// `CheckPoint.logicalDecodingEnabled` of the next checkpoint.
    pub(crate) fn set_logical_decoding(&mut self, on: bool) {
        self.checkpoint[24] = on as u8;
    }

    fn page_header_len(&self, page: u64) -> u64 {
        if page.is_multiple_of(self.seg_size) {
            LONG_PHD
        } else {
            SHORT_PHD
        }
    }

    /// `XLogFilePath` of the segment holding byte `pos`.
    fn seg_path(&self, pos: u64) -> String {
        format!("pg_wal/{}", self.seg_name(self.tli, pos / self.seg_size))
    }

    /// `XLogFileName`.
    fn seg_name(&self, tli: u32, segno: u64) -> String {
        let per_id = 0x1_0000_0000 / self.seg_size;
        format!("{:08X}{:08X}{:08X}", tli, segno / per_id, segno % per_id)
    }

    /// `XLogMBVarToSegs`.
    fn mb_to_segs(&self, mb: u64) -> u64 {
        mb / (self.seg_size >> 20).max(1)
    }

    /// `CheckPointSegments` (xlog.c `CalculateCheckpointSegments`).
    pub(crate) fn checkpoint_segments(&self) -> u64 {
        let s = &self.settings;
        let target = self.mb_to_segs(s.max_wal_size_mb) as f64 / (1.0 + s.completion_target);
        (target as u64).max(1)
    }

    fn read_page(&self, smgr: &Smgr, page: u64) -> Result<Vec<u8>> {
        let path = self.seg_path(page);
        let mut buf = vec![0u8; XLOG_BLCKSZ as usize];
        let n = smgr
            .read_at(&path, page % self.seg_size, &mut buf)
            .map_err(|e| {
                let (code, m) = crate::smgr::file_error(&e);
                error!(code, "could not open file \"%s\": %m", &path, m)
            })?;
        // a segment the walreceiver wrote sparse ends early: the rest
        // reads as zeros, as in a zero-filled one
        if n == 0 {
            return Err(bad_wal(page));
        }
        Ok(buf)
    }

    /// `n` record bytes from `pos`, skipping page headers; and the end.
    fn read_bytes(&self, smgr: &Smgr, mut pos: u64, n: usize) -> Result<(Vec<u8>, u64)> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            if pos.is_multiple_of(XLOG_BLCKSZ) {
                pos += self.page_header_len(pos);
            }
            let page = self.read_page(smgr, pos - pos % XLOG_BLCKSZ)?;
            let at = (pos % XLOG_BLCKSZ) as usize;
            let take = (n - out.len()).min(page.len() - at);
            out.extend_from_slice(&page[at..at + take]);
            pos += take as u64;
        }
        Ok((out, pos))
    }

    /// `XLogInsertRecord`: append an assembled record (see [`assemble`]),
    /// setting `xl_prev` and the CRC. Returns the end LSN (what `PageSetLSN`
    /// gets); [`Wal::prev`] is its start.
    pub fn insert(&mut self, smgr: &Smgr, mut rec: Vec<u8>) -> Result<Lsn> {
        let crc = crate::crc32c_update(!0, &rec[RECORD_HEADER..]);
        self.insert_crc(smgr, &mut rec, crc)
    }

    /// [`Self::insert`] with the CRC of the bytes after the header done
    /// already (`crc`, unfinished), outside the lock.
    pub(crate) fn insert_crc(&mut self, smgr: &Smgr, rec: &mut [u8], crc: u32) -> Result<Lsn> {
        self.io.check()?;
        let start = self.insert_lsn();
        self.stats.records += 1;
        self.stats.bytes += rec.len() as u64;
        self.last = WalUsage {
            records: 1,
            bytes: rec.len() as u64,
            ..Default::default()
        };
        rec[8..16].copy_from_slice(&self.prev.to_le_bytes());
        let crc = !crate::crc32c_update(crc, &rec[..20]);
        rec[20..24].copy_from_slice(&crc.to_le_bytes());
        let mut done = 0;
        while done < rec.len() {
            let pos = self.insert_pos();
            if pos.is_multiple_of(XLOG_BLCKSZ) {
                let long = pos.is_multiple_of(self.seg_size);
                let mut info = if done > 0 { XLP_FIRST_IS_CONTRECORD } else { 0 };
                if long {
                    info |= XLP_LONG_HEADER;
                }
                let rem = if done > 0 { rec.len() - done } else { 0 };
                let t = &mut self.tail;
                t.u16(self.magic)
                    .u16(info)
                    .u32(self.tli)
                    .u64(pos)
                    .u32(rem as u32)
                    .u32(0);
                if long {
                    t.u64(self.sysid)
                        .u32(self.seg_size as u32)
                        .u32(XLOG_BLCKSZ as u32);
                }
            }
            let room = (XLOG_BLCKSZ - self.insert_pos() % XLOG_BLCKSZ) as usize;
            let take = room.min(rec.len() - done);
            self.tail.extend_from_slice(&rec[done..done + take]);
            done += take;
        }
        let end = self.insert_pos().next_multiple_of(8);
        self.tail.resize((end - self.tail_start) as usize, 0);
        self.prev = start;
        if end - self.io.written.load(Ordering::Acquire) > TAIL_LIMIT as u64 {
            // AdvanceXLInsertBuffer: write complete pages (stock does so
            // holding its insertion lock too)
            let io = self.io.clone();
            let mut st = io.lock();
            let mut c = self.take_chunk(false, &mut st)?;
            io.write(&mut st, smgr, &mut c)?;
        }
        Ok(end)
    }

    /// A PANIC (stock restarts into crash recovery): no WAL from here on,
    /// so no checkpoint (shutdown's included) passes data that may not be
    /// on disk, and the next start replays it from the last redo point.
    pub(crate) fn fail(&mut self, e: PgError) {
        let _ = self.io.failed.set(e);
    }

    /// Stopped by a PANIC or a failed WAL write ([`Wal::fail`]).
    pub fn failed(&self) -> bool {
        self.io.failed.get().is_some()
    }

    /// `pg_stat_wal`'s counts.
    pub fn stats(&self) -> WalStats {
        WalStats {
            writes: self.io.writes.load(Ordering::Relaxed),
            fsyncs: self.io.fsyncs.load(Ordering::Relaxed),
            ..self.stats
        }
    }

    /// Whether WAL volume called for a checkpoint since last asked.
    pub fn take_checkpoint_wanted(&self) -> bool {
        self.io.checkpoint_wanted.swap(false, Ordering::Relaxed)
    }

    /// Start of the last record inserted (`ProcLastRecPtr`).
    pub fn prev(&self) -> Lsn {
        self.prev
    }

    /// The unwritten tail, copied out for [`WalIo::write`]: up to the
    /// insert position (the last page zero-padded) with `partial`, else
    /// complete pages only. Pages written already are dropped first.
    pub(crate) fn take_chunk(&mut self, partial: bool, st: &mut Writer) -> Result<Chunk> {
        self.io.check()?;
        let written = self.io.written.load(Ordering::Acquire);
        let floor = written - written % XLOG_BLCKSZ;
        if floor > self.tail_start {
            self.tail.drain(..(floor - self.tail_start) as usize);
            self.tail_start = floor;
        }
        let end = self.insert_pos();
        let upto = if partial {
            end
        } else {
            end - end % XLOG_BLCKSZ
        };
        let n = upto.saturating_sub(self.tail_start) as usize;
        let mut data = std::mem::take(&mut st.buf);
        data.clear();
        data.extend_from_slice(&self.tail[..n]);
        data.resize(n.next_multiple_of(XLOG_BLCKSZ as usize), 0);
        Ok(Chunk {
            io: self.io.clone(),
            start: self.tail_start,
            data,
            end: upto,
            seg_size: self.seg_size,
            tli: self.tli,
            sync_method: self.settings.sync_method,
            archive_mode: self.settings.archive_mode,
            ckpt_seg: self.redo / self.seg_size + self.checkpoint_segments(),
            wakeup: self.wakeup.clone(),
        })
    }

    /// [`flush_upto`]'s look: durable up to `lsn` already, or the write
    /// lock (only if free: no waiting under the WAL lock) with a copy of
    /// all WAL inserted so far (past `lsn` too, and all of it if `lsn` is
    /// past the end: an unlogged page's fake LSN).
    pub(crate) fn chunk_unless_flushed(&mut self, lsn: Lsn) -> Result<Take> {
        if !self.failed() && self.flushed() >= lsn {
            return Ok(Take::Done);
        }
        let st = match self.io.try_lock() {
            Ok(st) => st,
            Err(released) => {
                // (`Lsn::MAX`, everything: what was inserted by now)
                let lsn = lsn.min(self.insert_pos());
                let io = self.io.clone();
                return Ok(Take::Busy { io, released, lsn });
            }
        };
        let mut st = st;
        let c = self.take_chunk(true, &mut st)?;
        Ok(Take::Mine(st, c))
    }

    /// `XLogFlush`: make everything inserted so far durable, holding the
    /// WAL lock throughout (checkpoints, segment switch); commits use
    /// [`crate::bufmgr::Buffers::flush_wal_to`].
    pub fn flush(&mut self, smgr: &Smgr) -> Result<()> {
        self.io.check()?;
        if self.flushed() >= self.insert_pos() {
            return Ok(());
        }
        let io = self.io.clone();
        let mut st = io.lock();
        let mut c = self.take_chunk(true, &mut st)?;
        io.write(&mut st, smgr, &mut c)?;
        io.sync(&mut st, smgr, c.sync_method, &self.wakeup)?;
        drop(st);
        self.wakeup.wake();
        Ok(())
    }

    /// Let lock-free readers ([`crate::slot::WalSndWakeup::flushed`]) see
    /// how far WAL is durable.
    pub(crate) fn publish_flushed(&self) {
        (self.wakeup.flushed).fetch_max(self.flushed(), Ordering::AcqRel);
    }

    /// `XLogFlush(lsn)`: make WAL durable at least up to `lsn` (all of it
    /// if that's past the end: an unlogged page's fake LSN never fails).
    pub fn flush_to(&mut self, smgr: &Smgr, lsn: Lsn) -> Result<()> {
        if !self.failed() && self.flushed() >= lsn {
            return Ok(());
        }
        self.flush(smgr)
    }

    /// Insert a record with no block references.
    pub fn insert_simple(&mut self, smgr: &Smgr, rec: &Record) -> Result<Lsn> {
        let bytes = assemble(rec, &[], self.redo);
        self.insert(smgr, bytes)
    }

    /// `RequestXLogSwitch`: an `XLOG_SWITCH` record, then the rest of the
    /// segment is padding. Returns the end of the record, or the current
    /// position when already at a segment start (nothing written).
    pub fn switch(&mut self, smgr: &Smgr) -> Result<Lsn> {
        let pos = self.insert_pos();
        if pos.is_multiple_of(self.seg_size) {
            return Ok(pos);
        }
        let start = self.insert_lsn();
        self.insert_simple(smgr, &Record::new(RM_XLOG_ID, XLOG_SWITCH, 0))?;
        let end = self.insert_pos();
        if !end.is_multiple_of(self.seg_size) {
            let pad = self.seg_size - end % self.seg_size;
            self.tail.resize(self.tail.len() + pad as usize, 0);
        }
        self.flush(smgr)?;
        let mut ret = start + 24;
        if start / XLOG_BLCKSZ != ret / XLOG_BLCKSZ {
            ret += if ret % self.seg_size == ret % XLOG_BLCKSZ {
                40
            } else {
                24
            };
        }
        Ok(ret)
    }

    /// `XLogPutNextOid`.
    pub fn put_next_oid(&mut self, smgr: &Smgr, next_oid: Oid) -> Result<()> {
        let mut r = Record::new(RM_XLOG_ID, XLOG_NEXTOID, 0);
        r.main.u32(next_oid);
        self.insert_simple(smgr, &r).map(drop)
    }

    /// The first half of an online checkpoint: the `XLOG_CHECKPOINT_REDO`
    /// record, whose start becomes `RedoRecPtr`.
    pub fn checkpoint_redo(&mut self, smgr: &Smgr) -> Result<Lsn> {
        let mut r = Record::new(RM_XLOG_ID, XLOG_CHECKPOINT_REDO, 0);
        r.main.u32(self.wal_level());
        self.insert_simple(smgr, &r)?;
        self.redo = self.prev;
        // this checkpoint serves the WAL-volume requests made so far (the
        // checkpointer absorbs pending requests into the one it starts)
        (self.io.checkpoint_wanted).store(false, Ordering::Relaxed);
        Ok(self.redo)
    }

    /// The `oldestXid` and `oldestXidDB` the next checkpoint carries.
    pub(crate) fn set_oldest_xid(&mut self, xid: u32, db: u32) {
        let cp = &mut self.checkpoint;
        cp[56..60].copy_from_slice(&xid.to_le_bytes());
        cp[60..64].copy_from_slice(&db.to_le_bytes());
    }

    /// xlog.c `XLogReportParameters`: the settings archive recovery and
    /// hot standby depend on, `[wal_level, wal_log_hints, MaxConnections,
    /// max_worker_processes, max_wal_senders, max_prepared_xacts,
    /// max_locks_per_xact, track_commit_timestamp]`; a change from what
    /// `pg_control` says is WAL-logged (`XLOG_PARAMETER_CHANGE`; not just
    /// the counts at wal_level minimal) and recorded.
    pub(crate) fn report_parameters(&mut self, smgr: &Smgr, p: [u32; 8]) -> Result<()> {
        let c = &self.control;
        let now = [
            u32_at(c, 180),
            c[184] as u32,
            u32_at(c, 188),
            u32_at(c, 192),
            u32_at(c, 196),
            u32_at(c, 200),
            u32_at(c, 204),
            c[CONTROL_TRACK_COMMIT_TS] as u32,
        ];
        if p == now {
            return Ok(());
        }
        if p[0] != now[0] || p[0] >= 1 {
            // xl_parameter_change {MaxConnections, max_worker_processes,
            // max_wal_senders, max_prepared_xacts, max_locks_per_xact,
            // wal_level, wal_log_hints, track_commit_timestamp}
            let mut r = Record::new(RM_XLOG_ID, XLOG_PARAMETER_CHANGE, 0);
            for v in [p[2], p[3], p[4], p[5], p[6], p[0]] {
                r.main.u32(v);
            }
            // (sizeof: padded to the int alignment)
            r.main.u8(p[1] as u8).u8(p[7] as u8).u8(0).u8(0);
            self.insert_simple(smgr, &r)?;
            self.flush(smgr)?;
        }
        for (k, at) in [180, 184, 188, 192, 196, 200, 204, CONTROL_TRACK_COMMIT_TS]
            .into_iter()
            .enumerate()
        {
            if k == 1 || k == 7 {
                self.control[at] = p[k] as u8;
            } else {
                self.control[at..at + 4].copy_from_slice(&p[k].to_le_bytes());
            }
        }
        // the next checkpoint's CheckPoint.wal_level
        self.checkpoint[20..24].copy_from_slice(&p[0].to_le_bytes());
        let state = u32_at(&self.control, 16);
        self.set_state(smgr, state)
    }

    /// `oldestCommitTsXid` / `newestCommitTsXid` the next checkpoint carries.
    pub(crate) fn set_commit_ts(&mut self, (oldest, newest): (u32, u32)) {
        let cp = &mut self.checkpoint;
        cp[80..84].copy_from_slice(&oldest.to_le_bytes());
        cp[84..88].copy_from_slice(&newest.to_le_bytes());
    }

    /// The multixact counters the next checkpoint carries (replayed ones).
    pub(crate) fn set_multi(&mut self, c: crate::multixact::Counters) {
        let cp = &mut self.checkpoint;
        cp[44..48].copy_from_slice(&c.next.to_le_bytes());
        cp[48..56].copy_from_slice(&c.next_offset.to_le_bytes());
        cp[64..68].copy_from_slice(&c.oldest.to_le_bytes());
        cp[68..72].copy_from_slice(&c.oldest_db.to_le_bytes());
    }

    /// The checkpoint record and `pg_control` (`CreateCheckPoint` after
    /// `CheckPointGuts`): `redo` is this record (shutdown) or the redo
    /// record's start (online). Data pages and `pg_xact` must be flushed
    /// first.
    pub fn checkpoint(
        &mut self,
        smgr: &Smgr,
        shutdown: bool,
        next_xid: u64,
        next_oid: Oid,
        oldest_active: u32,
    ) -> Result<()> {
        let redo = if shutdown {
            self.insert_lsn()
        } else {
            self.redo
        };
        let mut cp = self.checkpoint.clone();
        cp[0..8].copy_from_slice(&redo.to_le_bytes());
        cp[32..40].copy_from_slice(&next_xid.to_le_bytes());
        cp[40..44].copy_from_slice(&next_oid.to_le_bytes());
        cp[72..80].copy_from_slice(&unix_now().to_le_bytes());
        cp[88..92].copy_from_slice(&oldest_active.to_le_bytes());
        let info = if shutdown {
            XLOG_CHECKPOINT_SHUTDOWN
        } else {
            XLOG_CHECKPOINT_ONLINE
        };
        let mut r = Record::new(RM_XLOG_ID, info, 0);
        r.main = cp.clone();
        let recptr = self.insert_simple(smgr, &r)?;
        self.flush(smgr)?;
        let prior_redo = u64_at(&self.checkpoint, 0);
        self.redo = redo;
        self.checkpoint = cp;
        let lsn = self.prev;
        let c = &mut self.control;
        c[32..40].copy_from_slice(&lsn.to_le_bytes());
        c[CONTROL_CHECKPOINT_COPY..CONTROL_CHECKPOINT_COPY + SIZEOF_CHECKPOINT]
            .copy_from_slice(&self.checkpoint);
        let state = if shutdown {
            DB_SHUTDOWNED
        } else {
            DB_IN_PRODUCTION
        };
        self.set_state(smgr, state)?;
        // UpdateCheckPointDistanceEstimate
        if prior_redo != 0 && redo > prior_redo {
            self.prev_distance = redo - prior_redo;
            let n = self.prev_distance as f64;
            self.distance_estimate = if self.distance_estimate < n {
                n
            } else {
                0.90 * self.distance_estimate + 0.10 * n
            };
        }
        let (removed, recycled) = self.remove_before(smgr, redo, recptr);
        let added = !shutdown && self.prealloc_segment(smgr, recptr);
        self.ckpt_segs = [added as u32, removed, recycled];
        Ok(())
    }

    /// `CheckPointDistanceEstimate`, bytes.
    pub(crate) fn distance_estimate(&self) -> u64 {
        self.distance_estimate as u64
    }

    /// Old segments go: those before the redo point `redo`, less
    /// wal_keep_size and what (valid) replication slots need (KeepLogSeg
    /// without max_slot_wal_keep_size: the slots past it were invalidated
    /// before, [`crate::Cluster::invalidate_obsolete_slots`]; no WAL
    /// summarizer here); `recptr`: the checkpoint (or restartpoint) record.
    /// Returns the segments removed and recycled.
    pub(crate) fn remove_before(&self, smgr: &Smgr, redo: Lsn, recptr: Lsn) -> (u32, u32) {
        let keep = self.keep_log_seg(recptr, redo / self.seg_size, self.slot_min_lsn, -1);
        match keep.checked_sub(1) {
            Some(last) => self.remove_old_segments(smgr, last, recptr),
            None => (0, 0),
        }
    }

    /// xlog.c `KeepLogSeg`: `segno` moved back to the oldest segment that
    /// replication slots (oldest `restart_lsn` `slot_min`, 0: none; at most
    /// `max_slot_mb` back from `recptr` unless -1) or wal_keep_size keep.
    pub(crate) fn keep_log_seg(
        &self,
        recptr: Lsn,
        segno: u64,
        slot_min: Lsn,
        max_slot_mb: i64,
    ) -> u64 {
        let curr = recptr / self.seg_size;
        let mut seg = curr;
        if slot_min != 0 && slot_min < recptr {
            seg = slot_min / self.seg_size;
            if max_slot_mb >= 0 {
                let slot_keep = self.mb_to_segs(max_slot_mb as u64);
                if curr - seg > slot_keep {
                    seg = curr - slot_keep;
                }
            }
        }
        let keep_segs = self.mb_to_segs(self.settings.wal_keep_size_mb);
        if keep_segs > 0 && curr - seg < keep_segs {
            seg = if curr <= keep_segs {
                1
            } else {
                curr - keep_segs
            };
        }
        seg.min(segno)
    }

    /// `pg_get_replication_slots`'s safe_wal_size of a slot at `target`:
    /// bytes of WAL left before it loses its segment (None without
    /// max_slot_wal_keep_size).
    pub fn safe_wal_size(&self, target: Lsn) -> Option<i64> {
        let s = &self.settings;
        if s.max_slot_wal_keep_size_mb < 0 {
            return None;
        }
        let slot_keep = self.mb_to_segs(s.max_slot_wal_keep_size_mb as u64);
        let keep = self.mb_to_segs(s.wal_keep_size_mb);
        let fail = (target / self.seg_size + slot_keep.max(keep) + 1) * self.seg_size;
        Some(fail as i64 - self.end_lsn() as i64)
    }

    /// What CreateCheckPoint's `InvalidateObsoleteReplicationSlots` gets:
    /// the start of the oldest segment kept (KeepLogSeg from the redo point
    /// `redo`, as of `recptr`, with max_slot_wal_keep_size; 0 when no slot
    /// needs more) and `idle_replication_slot_timeout`.
    pub(crate) fn slot_limits(&self, redo: Lsn, recptr: Lsn, slot_min: Lsn) -> (Lsn, u32) {
        let s = &self.settings;
        let seg = self.keep_log_seg(
            recptr,
            redo / self.seg_size,
            slot_min,
            s.max_slot_wal_keep_size_mb,
        );
        (seg * self.seg_size, s.idle_slot_timeout_secs)
    }

    /// xlog.c `GetWALAvailability` of a slot's `restart_lsn` `target`, with
    /// the valid slots' oldest `restart_lsn` `slot_min` (0: none).
    // ponytail: the oldest segment left is taken as 1 (stock's value until
    // its first removal since start): removal never passes a valid slot's
    // restart_lsn here, so a valid slot is never "lost" (REMOVED).
    pub fn wal_availability(&self, target: Lsn, slot_min: Lsn) -> WalAvailability {
        if target == 0 {
            return WalAvailability::InvalidLsn;
        }
        let currpos = self.end_lsn();
        let curr = currpos / self.seg_size;
        let max_slot = self.settings.max_slot_wal_keep_size_mb;
        let oldest_slot_seg = self.keep_log_seg(currpos, curr, slot_min, max_slot);
        let keep = self.mb_to_segs(self.settings.max_wal_size_mb) + 1;
        let oldest_max_wal = if curr > keep { curr - keep } else { 1 };
        let target_seg = target / self.seg_size;
        if target_seg >= oldest_slot_seg {
            if target_seg >= oldest_max_wal {
                return WalAvailability::Reserved;
            }
            return WalAvailability::Extended;
        }
        if target_seg >= 1 {
            return WalAvailability::Unreserved;
        }
        WalAvailability::Removed
    }

    /// `XLOGfileslop`: the last segment number worth recycling into.
    fn recycle_limit(&self) -> u64 {
        let s = &self.settings;
        let redo_seg = self.redo / self.seg_size;
        let min = redo_seg + self.mb_to_segs(s.min_wal_size_mb).saturating_sub(1);
        let max = redo_seg + self.mb_to_segs(s.max_wal_size_mb).saturating_sub(1);
        let distance = (1.0 + s.completion_target) * self.distance_estimate * 1.10;
        let r = ((self.redo as f64 + distance) / self.seg_size as f64).ceil() as u64;
        let r = if r < min { min } else { r };
        if r > max { max } else { r }
    }

    /// xlog.c `RemoveOldXlogFiles` and `RemoveXlogFile`: segments up to
    /// `last` (any timeline) are recycled into future segment names from
    /// the one holding `endptr` on (`InstallXLogFileSegment`, find_free) up
    /// to [`Self::recycle_limit`], or removed. Failures are left for the
    /// next checkpoint (upstream LOGs them). Returns how many were
    /// removed and recycled.
    fn remove_old_segments(&self, smgr: &Smgr, last: u64, endptr: Lsn) -> (u32, u32) {
        let lastoff = self.seg_name(0, last);
        let Ok(mut names) = smgr.list_dir("pg_wal") else {
            return (0, 0);
        };
        let (mut removed, mut recycled) = (0, 0);
        names.sort();
        let mut endlog = endptr / self.seg_size;
        let recycle = self.recycle_limit();
        let mut changed = false;
        let hex =
            |n: &str| n.len() == 24 && n.bytes().all(|c| matches!(c, b'0'..=b'9' | b'A'..=b'F'));
        for (name, regular) in names {
            let is_seg = hex(&name) || name.strip_suffix(".partial").is_some_and(hex);
            if !is_seg || name[8..] > lastoff[8..] {
                continue;
            }
            if !xlogarchive::check_done(smgr, &name, self.settings.archive_mode) {
                continue;
            }
            let path = format!("pg_wal/{name}");
            changed = true;
            if self.settings.recycle
                && endlog <= recycle
                && regular
                && self.install_segment(smgr, &path, &mut endlog, recycle)
            {
                endlog += 1;
                recycled += 1;
            } else if smgr.remove_file(&path).is_ok() {
                removed += 1;
            }
            xlogarchive::cleanup(smgr, &name);
        }
        if changed {
            let _ = smgr.sync("pg_wal");
        }
        (removed, recycled)
    }

    /// xlog.c `InstallXLogFileSegment` with find_free: rename `from` to
    /// the first missing segment from `*segno` up to `max`.
    fn install_segment(&self, smgr: &Smgr, from: &str, segno: &mut u64, max: u64) -> bool {
        loop {
            let to = format!("pg_wal/{}", self.seg_name(self.tli, *segno));
            if !smgr.file_exists(&to) {
                return smgr.rename_file(from, &to).is_ok();
            }
            if *segno >= max {
                return false;
            }
            *segno += 1;
        }
    }

    /// xlog.c `PreallocXlogFiles`: the next segment exists once the
    /// current one is 75% full. Whether it made one.
    fn prealloc_segment(&self, smgr: &Smgr, endptr: Lsn) -> bool {
        let off = (endptr - 1) % self.seg_size;
        if off as f64 >= 0.75 * self.seg_size as f64 {
            let next = ((endptr - 1) / self.seg_size + 1) * self.seg_size;
            let path = self.seg_path(next);
            if !smgr.file_exists(&path) && smgr.extend_file(&path, self.seg_size).is_ok() {
                let _ = smgr.sync(&path);
                return true;
            }
        }
        false
    }

    /// Rewrite `pg_control` with a new `state` (`UpdateControlFile`).
    pub fn set_state(&mut self, smgr: &Smgr, state: u32) -> Result<()> {
        write_control(smgr, &mut self.control, state)
    }
}

/// Write `pg_control` (`ControlFileData` bytes `c`) with `state`, the
/// time and its CRC set (`UpdateControlFile`).
pub(crate) fn write_control(smgr: &Smgr, c: &mut [u8], state: u32) -> Result<()> {
    c[16..20].copy_from_slice(&state.to_le_bytes());
    c[24..32].copy_from_slice(&unix_now().to_le_bytes());
    let crc = crate::crc32c(&c[..CRC_OFFSET]);
    c[CRC_OFFSET..CRC_OFFSET + 4].copy_from_slice(&crc.to_le_bytes());
    let mut file = vec![0u8; PG_CONTROL_FILE_SIZE];
    file[..CONTROL_DATA_SIZE].copy_from_slice(c);
    smgr.write_at(control::PATH, 0, &file)?;
    smgr.sync(control::PATH)
}

/// `xl_crc`: CRC-32C of the data after the header, then the header up to
/// `xl_crc` (xloginsert.c `XLogRecordAssemble`).
pub(crate) fn record_crc(rec: &[u8]) -> u32 {
    crc32c_parts(&[&rec[RECORD_HEADER..], &rec[..20]])
}

pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `GetCurrentTimestamp`: microseconds since 2000-01-01.
pub(crate) fn timestamp_now() -> i64 {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs() as i64 - 946_684_800) * 1_000_000 + d.subsec_micros() as i64
}

/// `XLogFileName`: the segment `segno` of timeline `tli`.
pub fn seg_file_name(tli: u32, segno: u64, seg_size: u64) -> String {
    let per_id = 0x1_0000_0000 / seg_size;
    format!("{:08X}{:08X}{:08X}", tli, segno / per_id, segno % per_id)
}

/// `WALRead` from the segment files in `pg_wal` (walsender.c
/// `XLogSendPhysical`): `buf.len()` bytes of timeline `tli` from `pos`.
pub fn read_wal(smgr: &Smgr, seg_size: u64, tli: u32, mut pos: u64, buf: &mut [u8]) -> Result<()> {
    let mut done = 0;
    while done < buf.len() {
        let name = seg_file_name(tli, pos / seg_size, seg_size);
        let off = pos % seg_size;
        let n = ((seg_size - off) as usize).min(buf.len() - done);
        let got = match smgr.read_at(&format!("pg_wal/{name}"), off, &mut buf[done..done + n]) {
            Ok(g) => g,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let (code, _) = crate::smgr::file_error(&e);
                return Err(error!(
                    code,
                    "requested WAL segment %s has already been removed", name
                ));
            }
            Err(e) => {
                let (code, m) = crate::smgr::file_error(&e);
                return Err(error!(
                    code,
                    "could not read from WAL segment %s, offset %d: %m", name, off as i32, m
                ));
            }
        };
        if got != n {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "could not read from WAL segment %s, offset %d: read %d of %d",
                name,
                off as i32,
                got as i32,
                n as i32
            ));
        }
        done += n;
        pos += n as u64;
    }
    Ok(())
}

/// What `BootStrapXLOG` writes into `pg_control` besides the checkpoint:
/// the settings WAL replay needs (`InitControlFile`), as `[wal_level,
/// wal_log_hints, max_connections, max_worker_processes, max_wal_senders,
/// max_prepared_transactions, max_locks_per_transaction,
/// track_commit_timestamp]` (the order of `report_parameters`).
pub type BootParams = [u32; 8];

/// `BootStrapXLOG` for a folder initdb laid out: the first WAL segment
/// holding the initial shutdown checkpoint, `pg_control` pointing at it,
/// and the first, zeroed pages of `pg_xact`, `pg_subtrans` and
/// `pg_multixact` (`BootStrapCLOG`, `BootStrapSUBTRANS`,
/// `BootStrapMultiXact`). Returns the system identifier.
// matches src/backend/access/transam/xlog.c BootStrapXLOG, InitControlFile, WriteControlFile
pub fn bootstrap(smgr: &Smgr, seg_size: u64, checksum_version: u32, p: BootParams) -> Result<u64> {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let now = since.as_secs();
    let sysid =
        now << 32 | (since.subsec_micros() as u64) << 12 | (std::process::id() & 0xFFF) as u64;
    let redo = seg_size + LONG_PHD;
    // CheckPoint (pg_control.h): redo, ThisTimeLineID, PrevTimeLineID,
    // fullPageWrites, wal_level, logicalDecodingEnabled
    let mut cp = Vec::with_capacity(SIZEOF_CHECKPOINT);
    cp.u64(redo).u32(1).u32(1).u8(1);
    cp.resize(20, 0);
    cp.u32(p[0]).u8((p[0] == 2) as u8);
    cp.resize(32, 0);
    // nextXid = FirstNormalTransactionId, nextOid = FirstGenbkiObjectId,
    // nextMulti, nextMultiOffset, oldestXid(DB), oldestMulti(DB): template1
    cp.u64(3)
        .u32(10000)
        .u32(1)
        .u64(1)
        .u32(3)
        .u32(1)
        .u32(1)
        .u32(1);
    // time, oldestCommitTsXid, newestCommitTsXid, oldestActiveXid
    cp.u64(now).u32(0).u32(0).u32(0);
    cp.resize(SIZEOF_CHECKPOINT, 0);
    // XLogRecord, XLogRecordDataHeaderShort, the checkpoint
    let mut rec = Vec::new();
    rec.u32((RECORD_HEADER + 2 + SIZEOF_CHECKPOINT) as u32)
        .u32(0)
        .u64(0)
        .u8(XLOG_CHECKPOINT_SHUTDOWN)
        .u8(RM_XLOG_ID)
        .u16(0)
        .u32(0)
        .u8(XLR_BLOCK_ID_DATA_SHORT)
        .u8(SIZEOF_CHECKPOINT as u8);
    rec.extend_from_slice(&cp);
    let crc = record_crc(&rec);
    rec[20..24].copy_from_slice(&crc.to_le_bytes());
    // XLogLongPageHeaderData, then the record
    let mut page = Vec::with_capacity(XLOG_BLCKSZ as usize);
    page.u16(crate::xlogreader::XLOG_PAGE_MAGIC)
        .u16(XLP_LONG_HEADER)
        .u32(1)
        .u64(seg_size)
        .u32(0)
        .u32(0)
        .u64(sysid)
        .u32(seg_size as u32)
        .u32(XLOG_BLCKSZ as u32);
    page.extend_from_slice(&rec);
    page.resize(XLOG_BLCKSZ as usize, 0);
    let seg = "pg_wal/000000010000000000000001";
    smgr.extend_file(seg, seg_size)?;
    smgr.write_at(seg, 0, &page)?;
    smgr.sync(seg)?;
    // ControlFileData (pg_control.h)
    let mut c = Vec::with_capacity(CONTROL_DATA_SIZE);
    c.u64(sysid)
        .u32(control::PG_CONTROL_VERSION)
        .u32(control::CATALOG_VERSION_NO)
        .u32(DB_SHUTDOWNED)
        .u32(0)
        .u64(now)
        .u64(redo);
    c.extend_from_slice(&cp);
    // unloggedLSN = FirstNormalUnloggedLSN, minRecoveryPoint(TLI),
    // backupStartPoint, backupEndPoint, backupEndRequired
    c.u64(1000).u64(0).u64(0).u64(0).u64(0).u32(0);
    for v in p {
        c.u32(v);
    }
    c.u32(8).u64(1234567.0f64.to_bits()); // maxAlign, floatFormat
    c.u32(BLCKSZ as u32)
        .u32(crate::RELSEG_SIZE)
        .u32(crate::clog::SLRU_PAGES_PER_SEGMENT)
        .u32(XLOG_BLCKSZ as u32)
        .u32(seg_size as u32)
        .u32(64) // nameDataLen
        .u32(32) // indexMaxKeys
        .u32(1996) // toast_max_chunk_size
        .u32(2048) // loblksize
        .u32(1) // float8ByVal
        .u32(checksum_version) // data_checksum_version_init
        .u32(checksum_version)
        .u8((std::ffi::c_char::MIN != 0) as u8); // default_char_signedness
    let mut nonce = [0u8; 32];
    types::uuid::strong_random(&mut nonce)?;
    c.extend_from_slice(&nonce);
    c.resize(CRC_OFFSET, 0);
    let crc = crate::crc32c(&c);
    c.u32(crc);
    let mut file = vec![0u8; PG_CONTROL_FILE_SIZE];
    file[..CONTROL_DATA_SIZE].copy_from_slice(&c);
    smgr.write_at(control::PATH, 0, &file)?;
    smgr.sync(control::PATH)?;
    let zero = vec![0u8; BLCKSZ];
    for f in [
        "pg_xact/0000",
        "pg_subtrans/0000",
        "pg_multixact/offsets/0000",
        "pg_multixact/members/000000000000000",
    ] {
        smgr.write_at(f, 0, &zero)?;
        smgr.sync(f)?;
    }
    Ok(sysid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc() -> RelFileLocator {
        RelFileLocator {
            spc: 1663,
            db: 5,
            rel: 16384,
            backend: None,
        }
    }

    /// wal_compression: each method's image decodes back to the page
    /// without its hole (as xlogreader.c RestoreBlockImage reads it).
    #[test]
    fn compressed_images() {
        let mut page = vec![0u8; BLCKSZ];
        crate::page::init(&mut page, 0);
        page[BLCKSZ - 2000..]
            .iter_mut()
            .enumerate()
            .for_each(|(i, b)| *b = (i % 7) as u8);
        page[14..16].copy_from_slice(&((BLCKSZ - 2000) as u16).to_le_bytes()); // pd_upper
        let (lo, up) = page_hole(&page).unwrap();
        let raw: Vec<u8> = [&page[..lo], &page[up..]].concat();
        for (method, flag, std) in [
            (WAL_COMPRESSION_PGLZ, BKPIMAGE_COMPRESS_PGLZ, true),
            (WAL_COMPRESSION_LZ4, BKPIMAGE_COMPRESS_LZ4, true),
            (WAL_COMPRESSION_ZSTD, BKPIMAGE_COMPRESS_ZSTD, true),
            (WAL_COMPRESSION_ZSTD, BKPIMAGE_COMPRESS_ZSTD, false),
        ] {
            let mut r = Record::new(RM_XLOG_ID, XLOG_FPI, 0);
            r.block(
                0,
                loc(),
                Fork::Main,
                7,
                REGBUF_FORCE_IMAGE | if std { REGBUF_STANDARD } else { 0 },
            );
            let b = assemble_counted(&r, &[&page], 0, method, &mut WalUsage::default());
            let d = crate::xlogreader::decode(&b, 100, 200).unwrap();
            let img = d.blocks[0].image.as_ref().unwrap();
            assert_eq!(img.info & 0x1C, flag);
            let want = if std { &raw } else { &page };
            assert_eq!(img.hole_len, BLCKSZ - want.len());
            assert!(img.bytes.len() < want.len() / 2);
            let got = match method {
                WAL_COMPRESSION_PGLZ => types::pglz::decompress(&img.bytes, want.len(), true),
                WAL_COMPRESSION_LZ4 => types::lz4::decompress_safe(&img.bytes, want.len()),
                _ => {
                    use std::io::Read;
                    let mut v = Vec::new();
                    ruzstd::decoding::StreamingDecoder::new(&img.bytes[..])
                        .unwrap()
                        .read_to_end(&mut v)
                        .unwrap();
                    Some(v)
                }
            };
            assert_eq!(got.as_ref(), Some(want), "method {method}");
        }
    }

    #[test]
    fn assemble_insert_shape() {
        // A heap insert without image: header, one block header with data,
        // short main data.
        let mut r = Record::new(RM_HEAP_ID, 0, 750);
        r.main.u16(1).u8(0);
        r.block(0, loc(), Fork::Main, 0, REGBUF_STANDARD)
            .extend_from_slice(&[1, 2, 3]);
        let mut page = vec![0u8; BLCKSZ];
        crate::page::init(&mut page, 0);
        set_page_lsn(&mut page, 100);
        let b = assemble(&r, &[&page], 50);
        // 24 + (4 + 12 + 4) + 2 + 3 + 3
        assert_eq!(b.len(), 52);
        assert_eq!(u32_at(&b, 0), 52);
        assert_eq!(b[24], 0);
        assert_eq!(b[25], BKPBLOCK_HAS_DATA);
        assert_eq!(u16_at(&b, 26), 3);
        assert_eq!(b[44], XLR_BLOCK_ID_DATA_SHORT);
        assert_eq!(b[45], 3);
        // With RedoRecPtr past the page LSN: an image with the hole cut,
        // no data.
        let b = assemble(&r, &[&page], 100);
        assert_eq!(b[25], BKPBLOCK_HAS_IMAGE);
        assert_eq!(u16_at(&b, 28), 24); // image length: header only
        assert_eq!(u16_at(&b, 30), 24); // hole offset
        assert_eq!(b[32], BKPIMAGE_HAS_HOLE | BKPIMAGE_APPLY);
    }

    #[test]
    fn old_segments_recycled_or_removed() {
        let dir = std::env::temp_dir().join(format!("xlog-recycle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("pg_wal/archive_status")).unwrap();
        let seg: u64 = 16 << 20;
        let name = |n: u64| format!("0000000100000000{n:08X}");
        for n in 1..=4 {
            std::fs::write(dir.join("pg_wal").join(name(n)), [n as u8]).unwrap();
        }
        std::fs::write(dir.join("pg_wal").join(name(4) + ".partial"), []).unwrap();
        let smgr = Smgr::new(&dir);
        let mut control = vec![0u8; CONTROL_DATA_SIZE];
        control[240..244].copy_from_slice(&(seg as u32).to_le_bytes());
        let mut w = Wal {
            seg_size: seg,
            tli: 1,
            sysid: 0,
            magic: 0,
            checkpoint: vec![0; SIZEOF_CHECKPOINT],
            prev: 0,
            redo: 4 * seg + 100,
            tail: Vec::new(),
            tail_start: 0,
            io: Default::default(),
            control,
            writing: false,
            stats: WalStats::default(),
            last: WalUsage::default(),
            settings: WalSettings {
                max_wal_size_mb: 32,
                min_wal_size_mb: 32,
                ..Default::default()
            },
            distance_estimate: 0.0,
            prev_distance: 0,
            ckpt_segs: [0; 3],
            wakeup: Default::default(),
            slot_min_lsn: 0,
        };
        // Redo in segment 4: 1..3 go; the first is recycled as 5 (the
        // only future segment two segments of max_wal_size allow).
        assert_eq!(w.recycle_limit(), 5);
        w.remove_old_segments(&smgr, 3, 4 * seg + 200);
        let mut left: Vec<_> = std::fs::read_dir(dir.join("pg_wal"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                name(4),
                name(4) + ".partial",
                name(5),
                "archive_status".into()
            ]
        );
        assert_eq!(
            std::fs::read(dir.join("pg_wal").join(name(5))).unwrap(),
            [1]
        );
        // Without recycling, everything before the kept segment goes.
        w.settings.recycle = false;
        w.redo = 6 * seg;
        w.remove_old_segments(&smgr, 5, 6 * seg + 100);
        let n = std::fs::read_dir(dir.join("pg_wal")).unwrap().count();
        assert_eq!(n, 1);
        let _ = std::fs::remove_dir_all(&dir);

        // KeepLogSeg / GetWALAvailability: at segment 20, max_wal_size 2
        // segments, max_slot_wal_keep_size 6 segments (96 MB).
        use WalAvailability::*;
        w.tail_start = 20 * seg;
        w.settings.max_wal_size_mb = 32;
        w.settings.max_slot_wal_keep_size_mb = 96;
        let at = |s: u64| s * seg + 8;
        assert_eq!(w.keep_log_seg(at(20), 20, at(10), -1), 10);
        assert_eq!(w.keep_log_seg(at(20), 20, at(10), 96), 14);
        assert_eq!(w.wal_availability(0, at(18)), InvalidLsn);
        assert_eq!(w.wal_availability(at(18), at(18)), Reserved);
        assert_eq!(w.wal_availability(at(15), at(15)), Extended);
        assert_eq!(w.wal_availability(at(10), at(10)), Unreserved);
        assert_eq!(
            w.safe_wal_size(at(15)),
            Some(22 * seg as i64 - 20 * seg as i64)
        );
        // wal_keep_size keeps more than the slot limit allows
        w.settings.wal_keep_size_mb = 160;
        assert_eq!(w.wal_availability(at(10), at(10)), Extended);
        // a checkpoint at segment 20, redo in 19: slots before 14 go
        w.settings.wal_keep_size_mb = 0;
        assert_eq!(w.slot_limits(at(19), at(20), at(10)), (14 * seg, 0));
    }
}
