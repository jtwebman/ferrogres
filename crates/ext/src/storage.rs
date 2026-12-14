//! Storage access: relations and their forks, page images read through
//! the buffer pool, the pool's buffer descriptors, heap tuple visibility,
//! and the few writes inspection tools make (pg_surgery's kill/freeze,
//! pg_visibility's map truncation, pg_buffercache's evict and mark-dirty).
//! Page layouts are upstream's (bufpage.h and each access method's
//! headers), little-endian; parsing them is the extension's job. For
//! checking indexes against their ordering and their table (amcheck): a
//! btree or GIN index's key ordering ([`KeyOrder`]), index tuples deformed
//! into server values, the index build scan and heap TID visibility.
//!
//! Reach it through [`Cx::storage`](crate::Cx::storage) (an error without
//! a session).

use crate::{Datum, Oid, Result};
use std::sync::Arc;

/// The page size (`BLCKSZ`).
pub const BLCKSZ: usize = 8192;

/// A copy of one block.
pub type Page = Box<[u8; BLCKSZ]>;

/// `SizeOfPageHeaderData`.
pub const PAGE_HEADER_SIZE: usize = 24;

/// `PageInit`: an empty page with `special` bytes (MAXALIGNed) of special
/// space at its end.
pub fn page_init(p: &mut [u8], special: usize) {
    let upper = (BLCKSZ - special.next_multiple_of(8)) as u16;
    p[..BLCKSZ].fill(0);
    p[12..14].copy_from_slice(&(PAGE_HEADER_SIZE as u16).to_le_bytes());
    p[14..16].copy_from_slice(&upper.to_le_bytes());
    p[16..18].copy_from_slice(&upper.to_le_bytes());
    // PageSetPageSizeAndVersion(BLCKSZ, PG_PAGE_LAYOUT_VERSION)
    p[18..20].copy_from_slice(&(BLCKSZ as u16 | 4).to_le_bytes());
}

/// `PageIsNew`: never initialized (`pd_upper` 0).
pub fn page_is_new(p: &[u8]) -> bool {
    p[14..16] == [0, 0]
}

/// `pd_lower`.
pub fn page_lower(p: &[u8]) -> u16 {
    u16::from_le_bytes([p[12], p[13]])
}

/// Set `pd_lower`.
pub fn set_page_lower(p: &mut [u8], lower: u16) {
    p[12..14].copy_from_slice(&lower.to_le_bytes());
}

/// A relation fork (`ForkNumber`; `as u8` is upstream's number).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fork {
    Main = 0,
    Fsm = 1,
    Vm = 2,
    Init = 3,
}

impl Fork {
    /// `forkname_to_number` (`main`, `fsm`, `vm`, `init`).
    pub fn from_name(s: &str) -> Option<Fork> {
        Some(match s {
            "main" => Fork::Main,
            "fsm" => Fork::Fsm,
            "vm" => Fork::Vm,
            "init" => Fork::Init,
            _ => return None,
        })
    }
}

/// Where a relation's files live (`RelFileLocator`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Locator {
    pub spc: Oid,
    pub db: Oid,
    pub rel: Oid,
    /// The owning session of a temporary relation (local buffers).
    pub backend: Option<u32>,
}

/// A relation, opened by OID (no lock is taken).
#[derive(Clone, Debug)]
pub struct Relation {
    pub oid: Oid,
    pub name: String,
    /// `pg_class.relkind`.
    pub relkind: u8,
    /// `pg_class.relam` (heap is 2).
    pub relam: Oid,
    /// `relfrozenxid`, `relminmxid`.
    pub frozenxid: u32,
    pub minmxid: u32,
    /// `reltoastrelid` (0: none).
    pub toastrelid: Oid,
    /// For an index, its `pg_index` facts.
    pub index: Option<Index>,
    /// `None` for a relation without storage.
    pub locator: Option<Locator>,
}

/// An index's `pg_index` facts.
#[derive(Clone, Copy, Debug)]
pub struct Index {
    /// `indrelid`: the table.
    pub heap: Oid,
    /// `indisvalid`.
    pub valid: bool,
    /// `indnkeyatts`: the key columns (the rest are INCLUDE columns).
    pub nkeyatts: usize,
    /// `indisunique`.
    pub unique: bool,
    /// `indnullsnotdistinct`.
    pub nulls_not_distinct: bool,
}

/// An operator class's comparison support function (btree's
/// `BTORDER_PROC`, GIN's support function 1) bound to the column's
/// collation: `< 0`, `0` or `> 0` as `a` sorts before, with or after `b`.
#[derive(Clone)]
pub struct Comparator(Arc<CompareFn>);

type CompareFn = dyn Fn(&Datum, &Datum) -> Result<i32> + Send + Sync;

impl Comparator {
    pub fn new(f: impl Fn(&Datum, &Datum) -> Result<i32> + Send + Sync + 'static) -> Comparator {
        Comparator(Arc::new(f))
    }
    pub fn compare(&self, a: &Datum, b: &Datum) -> Result<i32> {
        (self.0)(a, b)
    }
}

impl std::fmt::Debug for Comparator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Comparator")
    }
}

/// How one key column of an index sorts (`rd_support` and `rd_indoption`).
#[derive(Clone, Debug)]
pub struct KeyOrder {
    pub cmp: Comparator,
    /// `INDOPTION_DESC`.
    pub desc: bool,
    /// `INDOPTION_NULLS_FIRST`.
    pub nulls_first: bool,
}

/// One column of a tuple descriptor (`pg_attribute`): what decoding a
/// stored value needs.
#[derive(Clone, Debug)]
pub struct Attribute {
    pub name: String,
    pub typid: Oid,
    /// `attlen`: > 0 fixed, -1 varlena, -2 cstring.
    pub len: i16,
    pub byval: bool,
    /// `attalign`: `c`, `s`, `i` or `d`.
    pub align: u8,
}

/// A row of [`Storage::index_build_scan`]: the heap TID (block, offset) and
/// the index's column values.
pub type IndexRow = ((u32, u16), Vec<Option<Datum>>);

/// One shared buffer's descriptor (`BufferDesc`).
#[derive(Clone, Copy, Debug)]
pub struct BufferInfo {
    /// The block it holds, `None` when unused.
    pub tag: Option<(Locator, Fork, u32)>,
    pub dirty: bool,
    pub usage: u32,
    pub pins: u32,
}

/// `HTSV_Result` of `HeapTupleSatisfiesVacuum`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VacStatus {
    Dead,
    Live,
    RecentlyDead,
    InsertInProgress,
    DeleteInProgress,
}

/// The transaction ID counters (`ReadNextFullTransactionId`,
/// `TransamVariables->oldestXid`, `ReadMultiXactIdRange`).
#[derive(Clone, Copy, Debug)]
pub struct XidRange {
    pub next_full_xid: u64,
    pub oldest_xid: u32,
    pub oldest_mxid: u32,
    pub next_mxid: u32,
}

/// What became of a transaction (`TransactionIdIsCurrentTransactionId`,
/// `TransactionIdIsInProgress`, `TransactionIdDidCommit`, in that order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XidStatus {
    Current,
    InProgress,
    Committed,
    Aborted,
}

/// A block image in a WAL record (`bimg_*`).
#[derive(Clone, Debug)]
pub struct WalImage {
    /// `bimg_len`: the stored (maybe compressed) length.
    pub len: u32,
    /// `bimg_info` (`BKPIMAGE_*` bits).
    pub info: u8,
    /// `BKPIMAGE_APPLY`.
    pub apply: bool,
    /// `hole_offset`, `hole_length`.
    pub hole_offset: u32,
    pub hole_length: u32,
    /// The restored page, if [`Storage::wal_records`] was asked for data
    /// (`RestoreBlockImage`).
    pub page: Option<Vec<u8>>,
}

/// A block reference of a WAL record (`DecodedBkpBlock`).
#[derive(Clone, Debug)]
pub struct WalBlock {
    pub id: u8,
    pub locator: Locator,
    pub fork: Fork,
    pub blk: u32,
    /// The block's data, if [`Storage::wal_records`] was asked for it and
    /// the block has any.
    pub data: Option<Vec<u8>>,
    /// `data_len`.
    pub data_len: u32,
    pub image: Option<WalImage>,
}

/// A decoded WAL record (`XLogReaderState` after `XLogReadRecord`).
#[derive(Clone, Debug)]
pub struct WalRecord {
    /// `ReadRecPtr`, `EndRecPtr` and `xl_prev`.
    pub start: u64,
    pub end: u64,
    pub prev: u64,
    pub xid: u32,
    pub rmid: u8,
    /// `xl_info`.
    pub info: u8,
    /// `xl_tot_len` and `main_data_len`.
    pub total_len: u32,
    pub main_len: u32,
    /// The resource manager's description (`rm_desc`; empty: none).
    pub desc: String,
    pub blocks: Vec<WalBlock>,
}

/// A serialized logical decoding snapshot (`SnapBuildOnDisk`).
#[derive(Clone, Debug, Default)]
pub struct LogicalSnapshot {
    pub magic: u32,
    pub checksum: u32,
    pub version: u32,
    /// `SnapBuildState`: 0 start, 1 building, 2 full, 3 consistent.
    pub state: u32,
    pub xmin: u32,
    pub xmax: u32,
    pub start_decoding_at: u64,
    pub two_phase_at: u64,
    pub initial_xmin_horizon: u32,
    pub building_full_snapshot: bool,
    pub in_slot_creation: bool,
    pub last_serialized_snapshot: u64,
    pub next_phase_at: u32,
    pub committed: Vec<u32>,
    pub catchange: Vec<u32>,
}

/// The server's storage. Methods taking a
/// [`Relation`] fail for one without storage.
pub trait Storage {
    /// `relation_open(oid)`: `could not open relation with OID %u` if none.
    fn relation(&self, oid: Oid) -> Result<Relation>;
    /// `smgrexists`.
    fn fork_exists(&self, rel: &Relation, fork: Fork) -> Result<bool>;
    /// The relation's tuple descriptor (`RelationGetDescr`: every column,
    /// dropped ones included, in `attnum` order).
    fn attributes(&self, rel: &Relation) -> Result<Vec<Attribute>>;
    /// A BRIN index's stored value types per key column (`brin_build_desc`'s
    /// `oi_typcache`: minmax stores two of the column's type, inclusion the
    /// union and two booleans).
    fn brin_stored(&self, rel: &Relation) -> Result<Vec<Vec<Attribute>>>;
    /// `detoast_attr` of a varlena found in `rel` (header included:
    /// compressed inline, or an on-disk TOAST pointer): the plain value.
    fn detoast(&self, rel: &Relation, value: &[u8]) -> Result<Vec<u8>>;
    /// `RelationGetNumberOfBlocksInFork` (0 for a missing fork).
    fn nblocks(&self, rel: &Relation, fork: Fork) -> Result<u32>;
    /// A copy of block `blk` as the buffer pool has it (read in if needed,
    /// which is also what prewarming is).
    fn read_page(&self, rel: &Relation, fork: Fork, blk: u32) -> Result<Page>;
    /// [`Storage::read_page`] with `RBM_ZERO_ON_ERROR`: a damaged page
    /// comes in (and stays in the pool) as zeros, silently.
    fn read_page_zero_on_error(&self, rel: &Relation, fork: Fork, blk: u32) -> Result<Page>;

    /// `pg_checksum_page` of a page image as block `blk`.
    fn page_checksum(&self, page: &[u8], blk: u32) -> u16;
    /// `DataChecksumsEnabled()`.
    fn data_checksums(&self) -> bool;
    /// `relpath`: the fork's file, relative to the data directory
    /// (`base/5/16384`, `base/5/t3_16384` for a temporary relation).
    fn rel_path(&self, rel: &Relation, fork: Fork) -> Result<String>;

    /// Whether block `blk` is in the buffer pool (a temporary relation's:
    /// in the session's local buffers).
    fn is_cached(&self, rel: &Relation, fork: Fork, blk: u32) -> Result<bool>;
    /// Write block `blk` out if dirty and drop it from the buffer pool
    /// (`EvictUnpinnedBuffer`, `InvalidateLocalBuffer`): whether it was
    /// there, unpinned, and is gone now.
    fn evict_block(&self, rel: &Relation, fork: Fork, blk: u32) -> Result<bool>;
    /// `smgrread`: block `blk` as the file has it, unchecked, past the
    /// buffer pool.
    fn read_raw(&self, rel: &Relation, fork: Fork, blk: u32) -> Result<Page>;
    /// `smgrwrite`: put a page image (checksum as given) in the file as
    /// block `blk`, past the buffer pool (evict the block first).
    fn write_raw(&self, rel: &Relation, fork: Fork, blk: u32, page: &[u8; BLCKSZ]) -> Result<()>;
    /// `ExtendBufferedRelBy`: add `n` new (zeroed) blocks.
    fn extend(&self, rel: &Relation, fork: Fork, n: u32) -> Result<()>;
    /// `pgstat_report_checksum_failures_in_db` (`db` 0: shared relations).
    fn report_checksum_failures(&self, db: Oid, n: u32) -> Result<()>;

    /// `GetAccessStrategy(BAS_BULKREAD)`: while the returned guard lives,
    /// [`Storage::read_page`] reads through a 256 kB ring of buffers instead
    /// of filling the pool.
    fn bulk_read(&self) -> Box<dyn std::any::Any>;

    /// Every shared buffer's descriptor, in buffer order (`NBuffers` of them).
    fn buffers(&self) -> Result<Vec<BufferInfo>>;
    /// `EvictUnpinnedBuffer` of buffer `i` (0-based): (evicted, flushed),
    /// `None` when it held nothing.
    fn evict_buffer(&self, i: usize) -> Result<Option<(bool, bool)>>;
    /// `MarkDirtyUnpinnedBuffer` of buffer `i`: (dirtied, already dirty),
    /// `None` when it held nothing.
    fn mark_buffer_dirty(&self, i: usize) -> Result<Option<(bool, bool)>>;

    /// `GetOldestNonRemovableTransactionId(rel)`; `strict`:
    /// `GetStrictOldestNonRemovableTransactionId` (running xids only).
    fn oldest_nonremovable(&self, rel: &Relation, strict: bool) -> Result<u32>;
    /// `HeapTupleSatisfiesDirty` of the tuple at line pointer `off` of heap
    /// page `page` (block `blk`): visible to the calling transaction.
    fn heap_tuple_dirty(&self, page: &[u8], blk: u32, off: u16) -> Result<bool>;
    /// `HeapTupleSatisfiesVacuum` of that tuple against `oldest_xmin`.
    fn heap_tuple_vacuum(
        &self,
        page: &[u8],
        blk: u32,
        off: u16,
        oldest_xmin: u32,
    ) -> Result<VacStatus>;

    /// `GetRecordedFreeSpace`: the free space map's entry for heap block `blk`.
    fn recorded_free_space(&self, rel: &Relation, blk: u32) -> Result<u16>;
    /// `visibilitymap_count`: (all-visible, all-frozen) pages.
    fn vm_count(&self, rel: &Relation) -> Result<(u64, u64)>;
    /// `visibilitymap_prepare_truncate(rel, 0)`, WAL-logged
    /// (`pg_truncate_visibility_map`).
    fn truncate_vm(&self, rel: &Relation) -> Result<()>;
    /// pg_surgery's `heap_force_kill` (`kill`) / `heap_force_freeze` of the
    /// tuples at `tids` (block, offset), with its notices and errors.
    fn heap_force(&self, rel: &Relation, kill: bool, tids: Vec<(u32, u16)>) -> Result<()>;

    // Transactions (amcheck's verify_heapam).

    /// The `xmin` of the statement's snapshot.
    fn snapshot_xmin(&self) -> Result<u32>;
    fn xid_range(&self) -> Result<XidRange>;
    /// The status of a normal transaction ID (past the clog horizon:
    /// whatever the clog says).
    fn xid_status(&self, xid: u32) -> Result<XidStatus>;
    /// `MultiXactIdGetUpdateXid`: the updating member of `multi` (0: none).
    fn multixact_update_xid(&self, multi: u32) -> Result<u32>;
    /// The TOAST chunks of value `valueid` in `rel`'s TOAST table, in its
    /// index's order, those `SnapshotToast` sees: each tuple as stored
    /// (header and data).
    fn toast_chunks(&self, rel: &Relation, valueid: Oid) -> Result<Vec<Vec<u8>>>;

    // Indexes (amcheck's btree and GIN checks).

    /// The ordering of each key column of btree or GIN index `rel` (GIN:
    /// of its stored keys, ascending); other access methods are an error.
    fn index_key_order(&self, rel: &Relation) -> Result<Vec<KeyOrder>>;
    /// `_bt_allequalimage` of btree index `rel`: every key column's opclass
    /// says equal values are image-equal (deduplication is safe).
    fn btree_allequalimage(&self, rel: &Relation) -> Result<bool>;
    /// `index_deform_tuple` of index tuple `t` (itup.h layout: header, null
    /// bitmap, values) of `rel` over `atts`, the first columns of
    /// [`Storage::attributes`] of `rel`: server values, decompressed, with
    /// text converted from the database encoding the relation stores it in.
    fn index_deform(
        &self,
        rel: &Relation,
        t: &[u8],
        atts: &[Attribute],
    ) -> Result<Vec<Option<Datum>>>;
    /// `table_index_build_scan` of index `rel`'s table with the statement's
    /// snapshot: per row it sees, in heap order, its TID and
    /// the index's column values (`FormIndexDatum`; a partial index skips
    /// rows failing its predicate). Expressions and predicates run as the
    /// table's owner with `search_path = pg_catalog, pg_temp`, a
    /// security-restricted operation (amcheck's
    /// `amcheck_lock_relation_and_check`).
    fn index_build_scan(&self, rel: &Relation) -> Result<Vec<IndexRow>>;
    /// `heap_entry_is_visible`: the tuple at `tid` (block, offset) of heap
    /// `rel` exists and the statement's snapshot sees it.
    fn heap_tid_visible(&self, rel: &Relation, tid: (u32, u16)) -> Result<bool>;

    // Row locks (pgrowlocks).

    /// Whether the statement's snapshot sees the heap tuple at `off` of
    /// `page` (block `blk`) and a running transaction updated, deleted or
    /// locked it (`HeapTupleSatisfiesUpdate` is `TM_BeingModified`).
    fn heap_tuple_locked(&self, page: &[u8], blk: u32, off: u16) -> Result<bool>;
    /// `GetMultiXactIdMembers`: each member's xid and status
    /// (`MultiXactStatus`: 0 key share, 1 share, 2 no key update lock,
    /// 3 update lock, 4 no key update, 5 update).
    fn multixact_members(&self, multi: u32) -> Result<Vec<(u32, u8)>>;
    /// `BackendXidGetPid`: the pid of the backend running `xid` (0: none).
    fn backend_xid_pid(&self, xid: u32) -> i32;

    // WAL (pg_walinspect).

    /// `GetFlushRecPtr` (`GetXLogReplayRecPtr` in recovery): the WAL's end.
    fn wal_flush_lsn(&self) -> Result<u64>;
    /// The records from the first one at or after `start` whose end is at
    /// most `end` (and below the WAL's end), like `XLogFindNextRecord` and
    /// `XLogReadRecord` in a loop; with the read errors (`could not read
    /// WAL at %X/%08X`, `could not find a valid record after %X/%08X`).
    /// `with_data`: fill in the blocks' data and restored images.
    fn wal_records(&self, start: u64, end: u64, with_data: bool) -> Result<Vec<WalRecord>>;
    /// `GetRmgr(rmid).rm_name`: `None` for a custom resource manager.
    fn wal_rm_name(&self, rmid: u8) -> Option<&'static str>;
    /// `rm_identify(info)`: `None` for an unknown record type.
    fn wal_identify(&self, rmid: u8, info: u8) -> Option<&'static str>;

    // Logical decoding (pg_logicalinspect).

    /// `SnapBuildRestoreSnapshot`: the snapshot file for `lsn` under
    /// `pg_logical/snapshots`, validated (open, magic, version, checksum
    /// errors).
    fn logical_snapshot(&self, lsn: u64) -> Result<LogicalSnapshot>;
}
