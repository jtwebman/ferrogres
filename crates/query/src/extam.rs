//! The server side of extensions' index access methods
//! ([`ext::indexam`]): the [`IndexRelation`] an access method works on,
//! and the calls of the index build, inserts, bitmap scans, VACUUM, the
//! planner's cost estimate and reloptions.

use crate::exec::ExecCx;
use crate::gistutil::ScanQuals;
use crate::nodes::IndexScanSpec;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use ext::indexam::{IndexAm, IndexRelation, PageImage, Procedure};
use std::cell::RefCell;
use storage::bufmgr::PoolGuard;
use storage::xact::Transaction;
use storage::{BLCKSZ, Oid, RelFileLocator, Tid};
use types::Datum;

/// The extension access method of index `index`, if it has one.
pub(crate) fn am_of(cat: &CatalogSnapshot, index: Oid) -> Option<&'static dyn IndexAm> {
    cat.rel(index).and_then(|r| cat.index_am(r.relam))
}

fn ext_err(e: ext::Error) -> errors::PgError {
    ext::host::host_error(e)
}

/// An index of an extension access method, opened for one call: the
/// pages it locks are let go when it is dropped.
pub(crate) struct Index<'a> {
    cat: &'a CatalogSnapshot,
    x: &'a Transaction,
    rel: ext::storage::Relation,
    loc: RelFileLocator,
    reloptions: Vec<String>,
    pool: RefCell<PoolGuard<'a>>,
}

impl<'a> Index<'a> {
    pub fn open(cat: &'a CatalogSnapshot, x: &'a Transaction, index: Oid) -> Result<Index<'a>> {
        let c = x.cluster();
        Ok(Index {
            cat,
            x,
            rel: crate::funccmds::relation(cat, c, index)?,
            loc: cat.locator(c, index)?,
            reloptions: (cat.rel(index).and_then(|r| r.reloptions.clone())).unwrap_or_default(),
            pool: RefCell::new(c.buffers().write(&c.io)),
        })
    }

    fn io<T>(
        &self,
        f: impl FnOnce(&mut PoolGuard<'a>, &storage::Cluster) -> Result<T>,
    ) -> ext::Result<T> {
        ext::host::result(f(&mut self.pool.borrow_mut(), self.x.cluster()))
    }
}

impl IndexRelation for Index<'_> {
    fn relation(&self) -> &ext::storage::Relation {
        &self.rel
    }

    fn reloptions(&self) -> &[String] {
        &self.reloptions
    }

    // matches src/backend/access/index/indexam.c index_getprocinfo
    fn support(&self, col: usize, procnum: u16) -> ext::Result<Procedure> {
        ext::host::result((|| {
            let cat = self.cat;
            let missing = || {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "missing support function %d for attribute %d of index \"%s\"",
                    procnum as i32,
                    col as i32,
                    self.rel.name.as_str()
                )
            };
            let opc = (cat.index(self.rel.oid))
                .and_then(|i| i.indclass.get(col.wrapping_sub(1)).copied())
                .and_then(|o| cat.opclass(o))
                .ok_or_else(missing)?;
            let t = opc.opcintype;
            let p = (cat.amproc(opc.opcfamily, t, t, procnum as i16)).ok_or_else(missing)?;
            let (f, _) = crate::exec::expr::function_support(cat, p.amproc)?;
            Ok(Procedure::new(move |args| {
                let a: Vec<Datum> = args.iter().cloned().map(ext::host::host_datum).collect();
                ext::host::result(f.call(&a)).map(|d| ext::host::datum(&d))
            }))
        })())
    }

    fn nblocks(&self, f: ext::storage::Fork) -> ext::Result<u32> {
        self.io(|p, c| p.nblocks(&c.smgr, self.loc, crate::funccmds::fork(f)))
    }

    fn read(&self, f: ext::storage::Fork, blk: u32) -> ext::Result<ext::storage::Page> {
        self.io(|p, c| {
            let mut page = Box::new([0u8; BLCKSZ]);
            let f = crate::funccmds::fork(f);
            p.get(&c.smgr, c.checksums(), self.loc, f, blk, &mut page)?;
            Ok(page)
        })
    }

    fn lock(&self, f: ext::storage::Fork, blk: u32) -> ext::Result<()> {
        self.io(|p, c| {
            let f = crate::funccmds::fork(f);
            p.lock_page(&c.smgr, self.loc, f, blk).map(drop)
        })
    }

    fn unlock(&self, f: ext::storage::Fork, blk: u32) -> ext::Result<()> {
        self.io(|p, c| (c.buffers()).unlock(p, self.loc, crate::funccmds::fork(f), blk))
    }

    fn extend(&self, f: ext::storage::Fork) -> ext::Result<u32> {
        self.io(|p, c| {
            let f = crate::funccmds::fork(f);
            Ok(p.extend(&c.smgr, self.loc, f, |_| {})?.0)
        })
    }

    // matches src/backend/storage/freespace/indexfsm.c GetFreeIndexPage
    fn free_page(&self) -> ext::Result<Option<u32>> {
        self.io(|p, c| {
            let blk = storage::freespace::get_page_with_free_space(p, c, self.loc, BLCKSZ / 2)?;
            if let Some(b) = blk {
                // RecordUsedIndexPage
                storage::freespace::record(p, c, self.loc, b, 0)?;
            }
            Ok(blk)
        })
    }

    fn record_free_page(&self, blk: u32) -> ext::Result<()> {
        self.io(|p, c| storage::freespace::record(p, c, self.loc, blk, BLCKSZ - 1))
    }

    fn vacuum_fsm(&self) -> ext::Result<()> {
        self.io(|p, c| storage::freespace::vacuum_range(p, c, self.loc, 0, u32::MAX))
    }

    fn write_pages(&self, pages: &[PageImage]) -> ext::Result<()> {
        let xid = self.x.xid_if_any().unwrap_or(0);
        let v: Vec<_> = (pages.iter())
            .map(|p| (crate::funccmds::fork(p.fork), p.blk, p.page, p.full_image))
            .collect();
        self.io(|p, c| storage::generic_xlog::finish(c, p, xid, self.loc, &v))
    }

    fn bulk_read(&self) -> Box<dyn std::any::Any> {
        Box::new(self.x.cluster().io.bulkread_ring())
    }

    fn check_interrupts(&self) -> ext::Result<()> {
        ext::host::result(self.x.vacuum_delay_point(true))
    }
}

/// `ambuild` of extension index `index` from its table's rows, then
/// `ambuildempty` of an unlogged one's init fork (`index_build`).
pub(crate) fn build(
    cat: &CatalogSnapshot,
    x: &Transaction,
    am: &dyn IndexAm,
    index: Oid,
    rows: Vec<(Tid, Vec<Option<Datum>>)>,
) -> Result<f64> {
    let ix = Index::open(cat, x, index)?;
    let mut rows = (rows.into_iter()).map(|(t, v)| (t, ext::host::opt_datums(&v)));
    let n = am.build(&ix, &mut rows).map_err(ext_err)?;
    build_empty(cat, &ix, am)?;
    Ok(n)
}

/// `ambuildempty` if the index is unlogged and its init fork still empty.
fn build_empty(cat: &CatalogSnapshot, ix: &Index, am: &dyn IndexAm) -> Result<()> {
    let unlogged = cat
        .rel(ix.rel.oid)
        .is_some_and(|r| r.relpersistence == b'u');
    if unlogged && ix.nblocks(ext::storage::Fork::Init).map_err(ext_err)? == 0 {
        am.build_empty(ix).map_err(ext_err)?;
    }
    Ok(())
}

/// TRUNCATE's new, empty files of `table`'s extension indexes: built
/// from no rows (`reindex_relation` of the emptied table).
pub(crate) fn truncate(cat: &CatalogSnapshot, x: &Transaction, table: Oid) -> Result<()> {
    for i in cat.indexes_of(table) {
        if let Some(am) = am_of(cat, i.indexrelid) {
            build(cat, x, am, i.indexrelid, Vec::new())?;
        }
    }
    Ok(())
}

/// `aminsert` of one row's index values (SSI: an AM without `ampredlocks`
/// conflicts on the whole index).
pub(crate) fn insert(
    cx: &ExecCx,
    am: &dyn IndexAm,
    index: Oid,
    values: &[Option<Datum>],
    tid: Tid,
) -> Result<()> {
    let ix = Index::open(cx.io.cat, cx.xact, index)?;
    if !am.flags().predlocks {
        storage::predicate::check_conflict_in(cx.xact, &ix.loc, None, None)?;
    }
    (am.insert(&ix, &ext::host::opt_datums(values), tid)).map_err(ext_err)
}

/// VACUUM's `ambulkdelete`.
pub(crate) fn bulk_delete(
    cat: &CatalogSnapshot,
    x: &Transaction,
    am: &dyn IndexAm,
    index: Oid,
    stats: Option<ext::indexam::VacuumStats>,
    dead: &mut dyn FnMut(Tid) -> bool,
) -> Result<ext::indexam::VacuumStats> {
    let ix = Index::open(cat, x, index)?;
    am.bulk_delete(&ix, stats, dead).map_err(ext_err)
}

/// VACUUM's `amvacuumcleanup`.
pub(crate) fn vacuum_cleanup(
    cat: &CatalogSnapshot,
    x: &Transaction,
    am: &dyn IndexAm,
    index: Oid,
    stats: Option<ext::indexam::VacuumStats>,
) -> Result<Option<ext::indexam::VacuumStats>> {
    let ix = Index::open(cat, x, index)?;
    am.vacuum_cleanup(&ix, stats).map_err(ext_err)
}

/// `amoptions`' reloptions in [`crate::utility::reloptions_for`]'s form.
pub(crate) fn option_kind(am: &dyn IndexAm) -> impl Fn(&str) -> Option<(u8, f64, f64)> {
    let opts = am.options();
    move |n| (opts.iter().find(|o| o.name == n)).map(|o| (b'i', o.min as f64, o.max as f64))
}

/// `amcostestimate` of extension index `index` (`pages`, `tuples`: its
/// `IndexOptInfo`'s); `generic` is the planner's `genericcostestimate`
/// for a preset `numIndexTuples`: (startup, total, selectivity).
pub(crate) fn cost_estimate(
    cat: &CatalogSnapshot,
    index: Oid,
    pages: f64,
    tuples: f64,
    generic: &dyn Fn(f64) -> (f64, f64, f64),
) -> (f64, f64, f64) {
    struct C<'a> {
        pages: f64,
        tuples: f64,
        generic: &'a dyn Fn(f64) -> (f64, f64, f64),
    }
    impl ext::indexam::CostCx for C<'_> {
        fn index_pages(&self) -> f64 {
            self.pages
        }
        fn index_tuples(&self) -> f64 {
            self.tuples
        }
        fn generic_cost_estimate(&self, n: f64) -> ext::indexam::Costs {
            let (startup, total, selectivity) = (self.generic)(n);
            ext::indexam::Costs {
                startup,
                total,
                selectivity,
            }
        }
    }
    let Some(am) = am_of(cat, index) else {
        return generic(0.0);
    };
    let c = am.cost_estimate(&C {
        pages,
        tuples,
        generic,
    });
    (c.startup, c.total, c.selectivity)
}

/// A bitmap scan of an extension index: its conditions, compiled, and the
/// access method's scan (`ambeginscan`).
pub(crate) struct ExtKeys {
    am: &'static dyn IndexAm,
    index: Oid,
    q: ScanQuals,
    scan: RefCell<Box<dyn ext::indexam::IndexScan>>,
}

impl ExtKeys {
    pub fn new(cx: &ExecCx, spec: &IndexScanSpec) -> Result<ExtKeys> {
        let am = am_of(cx.io.cat, spec.indexid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for relation %u", spec.indexid
            )
        })?;
        let ix = Index::open(cx.io.cat, cx.xact, spec.indexid)?;
        let scan = am.begin_scan(&ix, spec.quals.len()).map_err(ext_err)?;
        Ok(ExtKeys {
            am,
            index: spec.indexid,
            q: ScanQuals::new(cx, spec)?,
            scan: RefCell::new(scan),
        })
    }

    /// `amrescan` + `amgetbitmap`: the candidate heap TIDs (the executor
    /// rechecks every condition).
    pub fn tids(&self, cx: &ExecCx) -> Result<Vec<Tid>> {
        let keys = self.q.ext_keys(cx)?;
        let ix = Index::open(cx.io.cat, cx.xact, self.index)?;
        // index_beginscan_internal: without ampredlocks, the whole index
        if !self.am.flags().predlocks {
            storage::predicate::lock_relation(cx.xact, &ix.loc);
        }
        let mut scan = self.scan.borrow_mut();
        scan.rescan(&keys).map_err(ext_err)?;
        let mut out = Vec::new();
        scan.get_bitmap(&ix, &mut out).map_err(ext_err)?;
        Ok(out)
    }
}
