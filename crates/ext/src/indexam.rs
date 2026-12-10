//! Index access methods: upstream's `IndexAmRoutine` (amapi.h) as a trait.
//! An extension registers its handler symbol (`blhandler`) as
//! [`Function::IndexAm`](crate::Function::IndexAm); `CREATE ACCESS METHOD
//! ... TYPE INDEX HANDLER` then makes the server call it for builds,
//! inserts, bitmap scans, VACUUM, cost estimates, reloptions and
//! `amvalidate`.
//!
//! The access method sees its index through an [`IndexRelation`] the
//! server makes per call: the relation, its reloptions and opclass support
//! functions, and its buffers (read a page, lock it, extend the relation,
//! the free space map). Page changes go through [`GenericXLog`], which is
//! upstream's generic WAL (generic_xlog.c): stock replays the records, so
//! a data folder stays stock-compatible as long as the page layout is the
//! one the original extension uses.
//!
//! What the server does with an extension AM: bitmap scans only (there is
//! no `amgettuple` here), with `col op value` conditions of the opclass's
//! operators (no `amsearcharray`/`amsearchnulls` keys), no index-only or
//! ordered scans, no parallel builds or scans.

use crate::storage::{BLCKSZ, Fork, Page, Relation};
use crate::{Cx, Datum, Oid, Result, error, sqlstate};
use std::sync::Arc;

/// A heap TID: (block, offset).
pub type Tid = (u32, u16);

/// `IndexAmRoutine`'s counts and capability flags (the ones the server
/// reads: `CREATE INDEX` checks, `pg_index*_has_property`, `CREATE
/// OPERATOR CLASS`, SSI).
#[derive(Clone, Copy, Debug, Default)]
pub struct Flags {
    /// `amstrategies`, `amsupport`, `amoptsprocnum`.
    pub strategies: u16,
    pub support: u16,
    pub optsprocnum: u16,
    pub canorder: bool,
    pub canorderbyop: bool,
    pub canhash: bool,
    pub canbackward: bool,
    pub canunique: bool,
    pub canmulticol: bool,
    pub optionalkey: bool,
    pub searcharray: bool,
    pub searchnulls: bool,
    /// `amstorage`: the opclass may have a STORAGE type.
    pub storage: bool,
    pub clusterable: bool,
    /// `ampredlocks`: the AM takes SSI page locks itself (otherwise the
    /// server locks the whole index for scans and checks it on inserts).
    pub predlocks: bool,
    pub caninclude: bool,
}

/// An integer reloption of the access method (`add_int_reloption`).
#[derive(Clone, Debug)]
pub struct IntOption {
    pub name: String,
    pub default: i32,
    pub min: i32,
    pub max: i32,
}

/// A scan condition (`ScanKeyData`): `column op arg` with the operator of
/// strategy `strategy` of the column's opfamily (`subtype`: its right-hand
/// type). `arg` `None` is a NULL comparison value (`SK_ISNULL`).
#[derive(Clone, Debug)]
pub struct ScanKey {
    /// 1-based index column.
    pub attno: usize,
    pub strategy: u16,
    pub subtype: Oid,
    pub arg: Option<Datum>,
}

/// `IndexBulkDeleteResult`.
#[derive(Clone, Copy, Debug, Default)]
pub struct VacuumStats {
    pub num_pages: u32,
    /// The index's tuple count (with `estimated_count`: an estimate).
    pub num_index_tuples: f64,
    pub estimated_count: bool,
    pub tuples_removed: f64,
    pub pages_free: u32,
}

/// What `amcostestimate` returns.
#[derive(Clone, Copy, Debug, Default)]
pub struct Costs {
    pub startup: f64,
    pub total: f64,
    pub selectivity: f64,
}

/// The planner, for `amcostestimate`.
pub trait CostCx {
    /// `IndexOptInfo.pages` and `.tuples`.
    fn index_pages(&self) -> f64;
    fn index_tuples(&self) -> f64;
    /// `genericcostestimate` with `GenericCosts.numIndexTuples` preset
    /// (the index tuples the scan visits; not yet: 0 for the estimate from
    /// the conditions' selectivity).
    fn generic_cost_estimate(&self, num_index_tuples: f64) -> Costs;
}

/// A support function of an index column's opclass (`index_getprocinfo`).
#[derive(Clone)]
pub struct Procedure(Arc<ProcFn>);

type ProcFn = dyn Fn(&[Datum]) -> Result<Datum> + Send + Sync;

impl Procedure {
    pub fn new(f: impl Fn(&[Datum]) -> Result<Datum> + Send + Sync + 'static) -> Procedure {
        Procedure(Arc::new(f))
    }
    pub fn call(&self, args: &[Datum]) -> Result<Datum> {
        (self.0)(args)
    }
}

impl std::fmt::Debug for Procedure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Procedure")
    }
}

/// The index an access method call works on (`Relation` and its buffers).
/// Locks taken through it are let go when it is dropped, at the latest.
pub trait IndexRelation {
    /// The index, with its `pg_index` facts.
    fn relation(&self) -> &Relation;
    /// `pg_class.reloptions` as `name=value` (validated against
    /// [`IndexAm::options`]).
    fn reloptions(&self) -> &[String];
    /// `index_getprocinfo(index, col, procnum)` (`col` 1-based).
    fn support(&self, col: usize, procnum: u16) -> Result<Procedure>;
    /// `RelationGetNumberOfBlocksInFork`.
    fn nblocks(&self, fork: Fork) -> Result<u32>;
    /// `ReadBuffer` + share lock: a copy of block `blk` (this relation's own
    /// version if it holds the block locked).
    fn read(&self, fork: Fork, blk: u32) -> Result<Page>;
    /// `LockBuffer(BUFFER_LOCK_EXCLUSIVE)` of block `blk`, until
    /// [`IndexRelation::unlock`].
    fn lock(&self, fork: Fork, blk: u32) -> Result<()>;
    fn unlock(&self, fork: Fork, blk: u32) -> Result<()>;
    /// `ExtendBufferedRel(EB_LOCK_FIRST)`: a new all-zeros block, locked.
    fn extend(&self, fork: Fork) -> Result<u32>;
    /// `GetFreeIndexPage`: a block the free space map has (now marked used).
    fn free_page(&self) -> Result<Option<u32>>;
    /// `RecordFreeIndexPage`.
    fn record_free_page(&self, blk: u32) -> Result<()>;
    /// `IndexFreeSpaceMapVacuum`.
    fn vacuum_fsm(&self) -> Result<()>;
    /// Put the images of locked blocks in place as one generic WAL record
    /// (what [`GenericXLog::finish`] does: use that).
    fn write_pages(&self, pages: &[PageImage]) -> Result<()>;
    /// `GetAccessStrategy(BAS_BULKREAD)` while the guard lives.
    fn bulk_read(&self) -> Box<dyn std::any::Any>;
    /// `CHECK_FOR_INTERRUPTS` (in VACUUM, also `vacuum_delay_point`).
    fn check_interrupts(&self) -> Result<()>;
}

/// A block's new image for [`IndexRelation::write_pages`].
pub struct PageImage<'a> {
    pub fork: Fork,
    pub blk: u32,
    pub page: &'a [u8; BLCKSZ],
    /// `GENERIC_XLOG_FULL_IMAGE`: log the whole page, not a delta.
    pub full_image: bool,
}

/// `MAX_GENERIC_XLOG_PAGES`.
pub const MAX_GENERIC_XLOG_PAGES: usize = 4;

/// One generic WAL record in the making (`GenericXLogStart`): registered
/// pages are copies to change, put in place by [`GenericXLog::finish`].
/// Dropping it is `GenericXLogAbort` (the blocks stay locked).
#[derive(Default)]
pub struct GenericXLog {
    pages: Vec<(Fork, u32, Page, bool)>,
}

impl GenericXLog {
    pub fn start() -> GenericXLog {
        GenericXLog::default()
    }

    /// `GenericXLogRegisterBuffer` of block `blk`, which the caller holds
    /// locked: its image to change (the same one if registered already).
    pub fn register(
        &mut self,
        ix: &dyn IndexRelation,
        fork: Fork,
        blk: u32,
        full_image: bool,
    ) -> Result<&mut [u8; BLCKSZ]> {
        if let Some(i) = (self.pages.iter()).position(|p| p.0 == fork && p.1 == blk) {
            return Ok(&mut *self.pages[i].2);
        }
        if self.pages.len() == MAX_GENERIC_XLOG_PAGES {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "maximum number %d of generic xlog buffers is exceeded",
                MAX_GENERIC_XLOG_PAGES as i32
            ));
        }
        let page = ix.read(fork, blk)?;
        self.pages.push((fork, blk, page, full_image));
        Ok(&mut *self.pages.last_mut().unwrap().2)
    }

    /// `GenericXLogFinish`: the images go in place, WAL-logged (deltas, or
    /// whole pages for `full_image`) unless the index is unlogged.
    pub fn finish(self, ix: &dyn IndexRelation) -> Result<()> {
        let pages: Vec<PageImage> = (self.pages.iter())
            .map(|(fork, blk, page, full_image)| PageImage {
                fork: *fork,
                blk: *blk,
                page,
                full_image: *full_image,
            })
            .collect();
        ix.write_pages(&pages)
    }
}

/// A scan in progress (`IndexScanDesc` with the AM's opaque state):
/// `ambeginscan` made it, `amrescan` sets its conditions, `amgetbitmap`
/// runs it; dropping it is `amendscan`.
pub trait IndexScan {
    /// `amrescan` with new conditions (the scan's `nkeys` of them).
    fn rescan(&mut self, keys: &[ScanKey]) -> Result<()>;
    /// `amgetbitmap`: add the matching heap TIDs (rechecked by the
    /// executor) to `out`; the number added.
    fn get_bitmap(&mut self, ix: &dyn IndexRelation, out: &mut Vec<Tid>) -> Result<u64>;
}

/// An index access method (the `IndexAmRoutine` its handler returns).
pub trait IndexAm: Sync {
    fn flags(&self) -> Flags;
    /// `amoptions`' reloptions (the server parses and checks the values).
    fn options(&self) -> Vec<IntOption>;
    /// `ambuild`: fill the new, empty index from its table's rows (TID and
    /// index column values, in heap order: `table_index_build_scan`).
    /// Returns the number of index tuples.
    fn build(
        &self,
        ix: &dyn IndexRelation,
        rows: &mut dyn Iterator<Item = (Tid, Vec<Option<Datum>>)>,
    ) -> Result<f64>;
    /// `ambuildempty`: the empty index in the init fork (unlogged indexes).
    fn build_empty(&self, ix: &dyn IndexRelation) -> Result<()>;
    /// `aminsert` of one row's index column values.
    fn insert(&self, ix: &dyn IndexRelation, values: &[Option<Datum>], tid: Tid) -> Result<()>;
    /// `ambulkdelete`: remove the entries whose heap TID `dead` picks.
    fn bulk_delete(
        &self,
        ix: &dyn IndexRelation,
        stats: Option<VacuumStats>,
        dead: &mut dyn FnMut(Tid) -> bool,
    ) -> Result<VacuumStats>;
    /// `amvacuumcleanup` after VACUUM (`stats`: from `bulk_delete`, if it
    /// ran). `None`: nothing to report (pg_class is left alone).
    fn vacuum_cleanup(
        &self,
        ix: &dyn IndexRelation,
        stats: Option<VacuumStats>,
    ) -> Result<Option<VacuumStats>>;
    /// `amcostestimate` of a bitmap scan.
    fn cost_estimate(&self, cx: &dyn CostCx) -> Costs;
    /// `amvalidate` of operator class `opclass` (problems are INFO
    /// notices; [`Cx::query`] reads the catalogs).
    fn validate(&self, cx: &dyn Cx, opclass: Oid) -> Result<bool>;
    /// `ambeginscan` for `nkeys` conditions.
    fn begin_scan(&self, ix: &dyn IndexRelation, nkeys: usize) -> Result<Box<dyn IndexScan>>;
}
