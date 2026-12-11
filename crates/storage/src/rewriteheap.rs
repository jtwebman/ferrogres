//! CLUSTER / VACUUM FULL's copy into the new heap
//! (src/backend/access/heap/rewriteheap.c). Each tuple keeps its xmin,
//! xmax, cmin and transaction infomask bits, is frozen by the rewrite's
//! cutoffs, and update chains get their `t_ctid` links rebuilt through
//! the unresolved-tuples and old-to-new maps. Pages are filled privately
//! and go to the file as full-page images (`smgr_bulk_write`), so the new
//! heap survives a crash.
// ponytail: no logical rewrite mappings (no logical decoding to need them).

use crate::heap::{
    HEAP_HOT_UPDATED, HEAP_KEYS_UPDATED, HEAP_ONLY_TUPLE, HEAP_UPDATED, HEAP_XMAX_INVALID,
    HEAP_XMIN_COMMITTED, HEAP_XMIN_FROZEN, HEAP_XMIN_INVALID, HeapTuple, Tid, VacStatus,
};
use crate::vacuumlazy::Cutoffs;
use crate::xact::{Transaction, xid_precedes};
use crate::{Attr, BLCKSZ, Fork, RelFileLocator, Result, TransactionId, page};
use errors::{error, sqlstate};
use std::collections::HashMap;
use types::Datum;

/// `HEAP_XACT_MASK`, `HEAP2_XACT_MASK`.
const HEAP_XACT_MASK: u16 = 0xFFF0;
const HEAP2_XACT_MASK: u16 = HEAP_KEYS_UPDATED | HEAP_HOT_UPDATED | HEAP_ONLY_TUPLE;

/// `TidHashKey`: an updater's xid and the tid of the version it made.
type Key = (TransactionId, Tid);

/// `RewriteStateData`.
pub struct Rewrite<'a> {
    x: &'a Transaction,
    rel: RelFileLocator,
    desc: &'a [Attr],
    /// `rs_oldest_xmin`; the freeze cutoffs (`rs_freeze_xid`,
    /// `rs_cutoff_multi`) and the old heap's relfrozenxid / relminmxid.
    k: Cutoffs,
    save: usize,
    page: Option<Box<[u8; BLCKSZ]>>,
    blockno: u32,
    /// `rs_unresolved_tups`: tuples waiting for their newer version's
    /// tid: their old tid and the new tuple.
    unresolved: HashMap<Key, (Tid, Vec<u8>)>,
    /// `rs_old_new_tid_map`: new versions written before the old ones
    /// pointing at them.
    old_new: HashMap<Key, Tid>,
}

/// `HeapTupleHeaderGetXmin` of a formed tuple (frozen: `FrozenTransactionId`).
fn xmin_of(t: &[u8]) -> TransactionId {
    if u16::from_le_bytes([t[20], t[21]]) & HEAP_XMIN_FROZEN == HEAP_XMIN_FROZEN {
        crate::clog::FROZEN_XID
    } else {
        u32::from_le_bytes(t[0..4].try_into().unwrap())
    }
}

/// `HeapTupleSatisfiesVacuum` of a tuple a rewrite read, by `x`'s
/// backend: its hint bits go on `t` too (the rewrite reads them). A tuple
/// `x` inserted is in progress, deleted if `x` (or a live subtransaction)
/// deleted it; a deleting subtransaction that aborted leaves its xmax
/// invalid.
// matches src/backend/access/heap/heapam_visibility.c HeapTupleSatisfiesVacuumHorizon
pub fn satisfies_vacuum(
    x: &Transaction,
    t: &mut HeapTuple,
    oldest_xmin: TransactionId,
) -> Result<VacStatus> {
    let c = x.cluster();
    if t.infomask & (HEAP_XMIN_COMMITTED | HEAP_XMIN_INVALID) == 0 && x.is_current(t.xmin) {
        if t.infomask & HEAP_XMAX_INVALID != 0 || crate::heapam::only_locked(x, t)? {
            return Ok(VacStatus::InsertInProgress);
        }
        if x.is_current(crate::heap::update_xid(t, c)?) {
            return Ok(VacStatus::DeleteInProgress);
        }
        t.infomask |= HEAP_XMAX_INVALID;
        return Ok(VacStatus::InsertInProgress);
    }
    let st = crate::heap::satisfies_vacuum(t, c, oldest_xmin)?;
    t.infomask |= crate::heap::vacuum_hints(t, c)?;
    Ok(st)
}

impl<'a> Rewrite<'a> {
    /// `begin_heap_rewrite` into the (new, empty) file `rel` with
    /// columns `desc`, by the cutoffs of `vacuum_get_cutoffs` (`k`).
    pub fn begin(
        x: &'a Transaction,
        rel: RelFileLocator,
        desc: &'a [Attr],
        k: Cutoffs,
    ) -> Result<Self> {
        Ok(Rewrite {
            x,
            rel,
            desc,
            k,
            save: x.target_page_free_space(rel),
            page: None,
            blockno: x.cluster().nblocks(rel)?,
            unresolved: HashMap::new(),
            old_new: HashMap::new(),
        })
    }

    /// `rewrite_heap_tuple`: copy `old` (as read, its hint bits set) with
    /// column values `values`.
    // matches src/backend/access/heap/rewriteheap.c rewrite_heap_tuple
    pub fn tuple(&mut self, old: &HeapTuple, values: &[Option<Datum>]) -> Result<()> {
        let c = self.x.cluster();
        // raw_heap_insert's heap_toast_insert_or_update comes first here:
        // the header doesn't change the TOASTing.
        let mut t =
            crate::heapam::prepare(self.x, self.rel, self.desc, values, (0, 0), 0, true, &[])?;
        t[0..4].copy_from_slice(&old.xmin.to_le_bytes());
        t[4..8].copy_from_slice(&old.xmax.to_le_bytes());
        t[8..12].copy_from_slice(&old.cid.to_le_bytes());
        let im2 = u16::from_le_bytes([t[18], t[19]]) & !HEAP2_XACT_MASK;
        let im =
            u16::from_le_bytes([t[20], t[21]]) & !HEAP_XACT_MASK | old.infomask & HEAP_XACT_MASK;
        t[18..20].copy_from_slice(&im2.to_le_bytes());
        t[20..22].copy_from_slice(&im.to_le_bytes());
        // heap_freeze_tuple
        let h = HeapTuple::parse(t.clone(), (0, 0), 0)?;
        if let Some((xmax, im2, im)) = crate::vacuumlazy::freeze_tuple(c, &h, &self.k)? {
            t[4..8].copy_from_slice(&xmax.to_le_bytes());
            t[18..20].copy_from_slice(&im2.to_le_bytes());
            t[20..22].copy_from_slice(&im.to_le_bytes());
        }
        // An old version: its ctid points at the newer one's new tid if
        // that's been written, else it waits for it.
        let mut ctid = None;
        if !crate::heapam::only_locked(self.x, old)?
            && old.ctid != crate::heapam::MOVED_PARTITIONS
            && old.ctid != old.tid
        {
            let key = (crate::heap::update_xid(old, c)?, old.ctid);
            match self.old_new.remove(&key) {
                Some(new_tid) => ctid = Some(new_tid),
                None => {
                    self.unresolved.insert(key, (old.tid, t));
                    return Ok(());
                }
            }
        }
        let mut old_tid = old.tid;
        loop {
            let new_tid = self.raw_insert(&mut t, ctid)?;
            // A newer version: an older one may be waiting for it.
            let im = u16::from_le_bytes([t[20], t[21]]);
            let xmin = xmin_of(&t);
            if im & HEAP_UPDATED == 0 || xid_precedes(xmin, self.k.oldest_xmin) {
                break;
            }
            let key = (xmin, old_tid);
            match self.unresolved.remove(&key) {
                Some((o, waiting)) => {
                    (old_tid, t, ctid) = (o, waiting, Some(new_tid));
                }
                None => {
                    self.old_new.insert(key, new_tid);
                    break;
                }
            }
        }
        Ok(())
    }

    /// `rewrite_heap_dead_tuple`: `old` is dead and not copied; an older
    /// version waiting for it is dead too (returns whether there was one).
    pub fn dead_tuple(&mut self, old: &HeapTuple) -> bool {
        let xmin = if old.infomask & HEAP_XMIN_FROZEN == HEAP_XMIN_FROZEN {
            crate::clog::FROZEN_XID
        } else {
            old.xmin
        };
        self.unresolved.remove(&(xmin, old.tid)).is_some()
    }

    /// `end_heap_rewrite`: write the old versions whose newer version
    /// never came (pointing at themselves) and the last page, and push the
    /// new pages out of the pool.
    pub fn end(mut self) -> Result<()> {
        // (stock walks its hash table; old tid order here)
        let mut left: Vec<(Tid, Vec<u8>)> = self.unresolved.drain().map(|(_, v)| v).collect();
        left.sort_by_key(|v| v.0);
        for (_, mut t) in left {
            self.raw_insert(&mut t, None)?;
        }
        if self.page.is_some() {
            self.write_page()?;
        }
        self.x.cluster().bulk_flush(self.rel)
    }

    /// `raw_heap_insert`: put `t` on the page being filled (a new one if
    /// it won't leave the fillfactor's room), its ctid `ctid` or itself.
    fn raw_insert(&mut self, t: &mut [u8], ctid: Option<Tid>) -> Result<Tid> {
        let len = t.len().next_multiple_of(8);
        if self
            .page
            .as_ref()
            .is_some_and(|p| len + self.save > page::heap_free_space(&p[..]))
        {
            self.write_page()?;
        }
        let p = self.page.get_or_insert_with(|| {
            let mut p = Box::new([0u8; BLCKSZ]);
            page::init(&mut p[..], 0);
            p
        });
        if let Some(ctid) = ctid {
            crate::heapam::put_ctid(t, ctid);
        }
        let Some(off) = page::add_heap_item(&mut p[..], t) else {
            return Err(error!(sqlstate::INTERNAL_ERROR, "failed to add tuple"));
        };
        let tid = (self.blockno, off);
        if ctid.is_none() {
            let at = page::item_id(&p[..], off).off as usize;
            crate::heapam::put_ctid(&mut p[at..], tid);
        }
        Ok(tid)
    }

    /// `smgr_bulk_write` of the page being filled: it goes to the pool as
    /// the next block, logged as a full-page image when the guard drops.
    fn write_page(&mut self) -> Result<()> {
        let p = self.page.take().expect("a page being filled");
        let c = self.x.cluster();
        let mut pool = c.buffers.write(&c.io);
        let (blk, _) = pool.extend(&c.smgr, self.rel, Fork::Main, |b| b.copy_from_slice(&p[..]))?;
        debug_assert_eq!(blk, self.blockno);
        self.blockno += 1;
        Ok(())
    }
}
