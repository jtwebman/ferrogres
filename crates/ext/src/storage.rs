//! Storage access: relations and their forks, page images read through
//! the buffer pool, the pool's buffer descriptors, heap tuple visibility,
//! and the few writes inspection tools make (pg_surgery's kill/freeze,
//! pg_visibility's map truncation, pg_buffercache's evict and mark-dirty).
//! Page layouts are upstream's (bufpage.h and each access method's
//! headers), little-endian; parsing them is the extension's job.
//!
//! Reach it through [`Cx::storage`](crate::Cx::storage) (an error without
//! a session).

use crate::{Oid, Result};

/// The page size (`BLCKSZ`).
pub const BLCKSZ: usize = 8192;

/// A copy of one block.
pub type Page = Box<[u8; BLCKSZ]>;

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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

    /// `pg_checksum_page` of a page image as block `blk`.
    fn page_checksum(&self, page: &[u8], blk: u32) -> u16;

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
}
