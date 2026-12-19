//! Heap writes: insert, delete, update (src/backend/access/heap/heapam.c
//! `heap_insert`/`heap_delete`/`heap_update`, hio.c
//! `RelationGetBufferForTuple`, visibilitymap.c `visibilitymap_clear`).
//!
//! The caller resolves the relation's files and descriptor (dropped columns
//! included, as NULL) and checks constraints. Big values are TOASTed on the
//! way in ([`crate::toast`]). Updates are HOT when the caller says no
//! indexed column changes ([`update_wait`]); index entries are the
//! caller's. Given a
//! [`Wait`], delete/update wait for a conflicting transaction like stock;
//! without one the conflict comes back as [`TmFailure::BeingModified`].
//! Row locks of several transactions (and an updater with lockers) share
//! the xmax as a multixact ([`crate::multixact`]).
//!
//! Lock order: the page pool, then the transaction state, then `pg_xact`.
//! Pages are held for change ([`crate::bufmgr::Buffers::write`]: their
//! exclusive content locks) in upstream's order: heap pages (two only in
//! an update: the lower block first; the old page is let go, its tuple
//! marked locked, while a page for the new version is found), then their visibility map pages by block, then one FSM page
//! at a time; a heap page that won't take the tuple is let go before the
//! next one is tried (hio.c `RelationGetBufferForTuple`).

use crate::bufmgr::{Pool, PoolGuard};
use crate::heap::{
    self, HEAP_COMBOCID, HEAP_HASEXTERNAL, HEAP_HOT_UPDATED, HEAP_KEYS_UPDATED, HEAP_MOVED,
    HEAP_UPDATED,
};
use crate::heap::{
    HEAP_LOCK_MASK, HEAP_XMAX_BITS, HEAP_XMAX_COMMITTED, HEAP_XMAX_EXCL_LOCK, HEAP_XMAX_INVALID,
    HEAP_XMAX_IS_MULTI, HEAP_XMAX_KEYSHR_LOCK, HEAP_XMAX_LOCK_ONLY, HEAP_XMAX_SHR_LOCK,
    HEAP_XMIN_COMMITTED, HeapTuple, Tid, TmFailure,
};
use crate::lmgr::{Oper, Wait, WaitPolicy};
use crate::multixact::{MultiXactId, Status};
use crate::page::{self, LP_NORMAL, MAX_HEAP_TUPLE_SIZE, PD_ALL_VISIBLE};
use crate::xact::{CommandId, Transaction};
use crate::xlog::{self, Put, Record};
use crate::{Attr, BLCKSZ, Cluster, Fork, RelFileLocator, Result, TransactionId};
use errors::{error, sqlstate};
use types::Datum;

/// `heap_form_tuple` + the size check of `RelationGetBufferForTuple`, with
/// the header `heap_prepare_insert` gives: xmin, cmin, invalid xmax.
/// `rewrite`: a CLUSTER / VACUUM FULL copy ([`crate::rewriteheap`]):
/// values that were out of line keep their TOAST value IDs (`rd_toastoid`
/// set in cluster.c copy_table_data; see toast_internals.c
/// toast_save_datum). `reuse`: an UPDATE's
/// [`crate::toast::unchanged_externals`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    values: &[Option<Datum>],
    (xid, cid): (TransactionId, CommandId),
    infomask: u16,
    rewrite: bool,
    reuse: &[Option<types::varlena::External>],
) -> Result<Vec<u8>> {
    let values = &*disk_values(x, rel, desc, values)?;
    let kept = crate::toast::kept_compressed(desc, values, false)?;
    let mut t = heap::form_tuple_raw(desc, values, &kept)?;
    // heap_prepare_insert / heap_update: heap_toast_insert_or_update
    if t.len() > crate::toast::TOAST_TUPLE_THRESHOLD || reuse.iter().any(Option::is_some) {
        t = crate::toast::toast_tuple(x, rel, desc, values, kept, rewrite, reuse)?;
    }
    finish_tuple(t, (xid, cid), infomask)
}

/// `values` in the database encoding, as stored.
fn disk_values<'a>(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    values: &'a [Option<Datum>],
) -> Result<std::borrow::Cow<'a, [Option<Datum>]>> {
    crate::dbenc::to_disk(
        || crate::dbenc::of(x.cluster(), rel.db),
        Some(x.cluster()),
        &crate::dbenc::types(x.cluster(), rel.db),
        desc,
        values,
    )
}

/// [`prepare`]'s size check and header for a formed (and TOASTed) tuple.
fn finish_tuple(
    mut t: Vec<u8>,
    (xid, cid): (TransactionId, CommandId),
    infomask: u16,
) -> Result<Vec<u8>> {
    if t.len() > MAX_HEAP_TUPLE_SIZE {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "row is too big: size %zu, maximum size %zu",
            t.len(),
            MAX_HEAP_TUPLE_SIZE
        ));
    }
    t[0..4].copy_from_slice(&xid.to_le_bytes());
    t[8..12].copy_from_slice(&cid.to_le_bytes());
    let m = u16::from_le_bytes([t[20], t[21]]) | HEAP_XMAX_INVALID | infomask;
    t[20..22].copy_from_slice(&m.to_le_bytes());
    Ok(t)
}

/// The parsed tuple at `tid` on a page.
fn tuple_on(p: &[u8], tid: Tid) -> Result<HeapTuple> {
    let invisible = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "attempted to update invisible tuple"
        )
    };
    if page::is_new(p) || tid.1 == 0 || tid.1 > page::max_offset(p) {
        return Err(invisible());
    }
    let lp = page::item_id(p, tid.1);
    let (start, len) = (lp.off as usize, lp.len as usize);
    if lp.flags != LP_NORMAL || start + len > BLCKSZ {
        return Err(invisible());
    }
    HeapTuple::parse(p[start..start + len].to_vec(), tid, lp.off)
}

/// The tuple at `tid` whatever its visibility, `None` if there is none.
pub fn read_tuple(c: &Cluster, rel: RelFileLocator, tid: Tid) -> Result<Option<HeapTuple>> {
    if tid.0 >= c.buffers.nblocks_in(&c.io, &c.smgr, rel, Fork::Main)? {
        return Ok(None);
    }
    let mut buf = Box::new([0u8; BLCKSZ]);
    c.buffers
        .read(&c.io, &c.smgr, rel, Fork::Main, tid.0, &mut buf)?;
    Ok(tuple_on(&buf[..], tid).ok().map(|mut t| {
        t.rel = Some(rel);
        t
    }))
}

/// `heap_hot_search_buffer` (first call): the first member of the HOT
/// chain an index entry `tid` points at (through a redirect) that
/// `visible` accepts. Stock's data folders have HOT chains in their
/// catalogs even though our updates are never HOT.
// matches src/backend/access/heap/heapam_indexscan.c heap_hot_search_buffer
pub fn hot_search(
    c: &Cluster,
    rel: RelFileLocator,
    (blk, off): Tid,
    visible: impl FnMut(&HeapTuple) -> Result<bool>,
) -> Result<Option<HeapTuple>> {
    if blk >= c.buffers.nblocks_in(&c.io, &c.smgr, rel, Fork::Main)? {
        return Ok(None);
    }
    // Copy out only the chain's tuples, not the page.
    let chain = c
        .buffers
        .read_with(&c.io, &c.smgr, rel, Fork::Main, blk, |p| {
            hot_chain(p, (blk, off))
        })?;
    hot_search_chain(c, rel, chain, visible)
}

/// An index scan's heap buffer (`IndexFetchHeapData.xs_cbuf`): the block
/// the last index entry led to stays pinned until one leads elsewhere
/// ([`Self::move_to`]), [`Self::release`] or the drop, so fetches from it
/// read its frame in place with no lookup.
pub struct IndexFetch {
    c: std::sync::Arc<Cluster>,
    rel: RelFileLocator,
    pin: Option<crate::BufPin>,
    /// In-place fetches from the pinned block so far.
    seen: std::cell::Cell<u32>,
    /// The pinned block's page, copied at its [`COPY_AT`]th fetch (`Some`
    /// while it holds that block), and the snapshot it is good for.
    copy: std::cell::RefCell<Option<crate::bufmgr::Page>>,
    copied: std::cell::Cell<Option<SnapKey>>,
}

/// What decides an MVCC snapshot's answers, for reusing a page copy:
/// two snapshots with equal keys see the same (xids below `xmax` only
/// leave `xip`/`subxip` as they finish, none join), so a copy made while
/// one was in use answers for the other: every later change to the page
/// is by a transaction both see as running, or by our own commands at or
/// past `curcid`.
type SnapKey = (TransactionId, TransactionId, CommandId, usize, usize, bool);

fn snap_key(s: &crate::xact::Snapshot) -> SnapKey {
    (
        s.xmin,
        s.xmax,
        s.curcid,
        s.xip.len(),
        s.subxip.len(),
        s.suboverflowed,
    )
}

/// At which fetch from one pinned block [`IndexFetch::hot_search_in_place`]
/// copies the page and reads later tuples from the copy, without the
/// frame's share lock. Index scans along a correlated index fetch dozens
/// of tuples per block; parallel participants scanning the same blocks
/// otherwise take that lock once per tuple each and bounce its cache line
/// between them (TPC-H Q18's three full lineitem index scans: the lock was
/// ~15% of their time). A block read once or twice is never copied.
const COPY_AT: u32 = 3;

impl IndexFetch {
    pub fn new(c: std::sync::Arc<Cluster>, rel: RelFileLocator) -> IndexFetch {
        IndexFetch {
            c,
            rel,
            pin: None,
            seen: Default::default(),
            copy: Default::default(),
            copied: Default::default(),
        }
    }

    /// `ReleaseAndReadBuffer` + `heap_page_prune_opt`: pin block `blk`
    /// instead, and prune it as `prune` says. Whether it was a buffer
    /// hit, and what pruning removed ([`crate::vacuumlazy::prune_opt`]).
    pub fn move_to(
        &mut self,
        blk: u32,
        prune: &crate::vacuumlazy::PruneOpt,
    ) -> Result<(bool, Option<u64>)> {
        self.release();
        if blk >= (self.c.buffers).nblocks_in(&self.c.io, &self.c.smgr, self.rel, Fork::Main)? {
            return Ok((false, None));
        }
        // (a temporary relation's block: whether in its local buffers)
        let local_hit = self.rel.backend.is_some() && self.c.block_cached(self.rel, blk);
        let (pin, hit) = self.c.pin_hit(self.rel, blk);
        let pin = self.pin.insert(pin);
        let hit = hit || local_hit;
        Ok((
            hit,
            crate::vacuumlazy::prune_opt_pinned(&self.c, pin, prune)?,
        ))
    }

    /// Let go of the block pinned (`heapam_index_fetch_reset`).
    pub fn release(&mut self) {
        self.seen.set(0);
        self.copied.set(None);
        if let Some(p) = self.pin.take() {
            self.c.unpin(p);
        }
    }

    /// [`hot_search`], on the pinned frame if `tid` is on its block.
    pub(crate) fn hot_search(
        &self,
        tid: Tid,
        visible: impl FnMut(&HeapTuple) -> Result<bool>,
    ) -> Result<Option<HeapTuple>> {
        let chain = match &self.pin {
            Some(p) if p.blk == tid.0 => p.frame.and_then(|i| {
                (self.c.buffers).read_frame(i, self.rel, Fork::Main, tid.0, |p| hot_chain(p, tid))
            }),
            _ => None,
        };
        match chain {
            Some(chain) => hot_search_chain(&self.c, self.rel, chain, visible),
            None => hot_search(&self.c, self.rel, tid, visible),
        }
    }

    /// [`Self::hot_search`] read in place (`heap_hot_search_buffer` on the
    /// pinned buffer, the slot pointing into it): the tuple `tid` points
    /// at, if `visible` accepts it, handed to `f` under the frame's share
    /// lock (or, from the block's [`COPY_AT`]th fetch under `snapshot`, read
    /// from a copy of the page). `None` when this can't decide and the caller must take the
    /// copying path: `tid` not on the pinned block, a redirect, a HOT chain
    /// to walk, `visible` would set hints (`None`), the tuple has TOAST
    /// pointers (`f` may read other buffers) or doesn't parse. `visible`
    /// and `f` must not touch the buffer pool.
    pub(crate) fn hot_search_in_place<R>(
        &self,
        tid: Tid,
        snapshot: &crate::xact::Snapshot,
        visible: impl FnOnce(&HeapTuple<&[u8]>) -> Result<Option<bool>>,
        f: impl FnOnce(&HeapTuple<&[u8]>) -> Result<R>,
    ) -> Option<Result<Option<R>>> {
        let p = self.pin.as_ref().filter(|p| p.blk == tid.0)?;
        let (blk, off) = tid;
        let read = |p: &[u8]| {
            if page::is_new(p) || off == 0 || off > page::max_offset(p) {
                return None;
            }
            let lp = page::item_id(p, off);
            let (s, l) = (lp.off as usize, lp.len as usize);
            if lp.flags != LP_NORMAL || s + l > BLCKSZ || l < heap::HEADER_LEN {
                return None;
            }
            let mut t = HeapTuple::parse_ref(&p[s..s + l], tid, lp.off).ok()?;
            if t.infomask2 & heap::HEAP_ONLY_TUPLE != 0 {
                return None;
            }
            t.rel = Some(self.rel);
            match visible(&t) {
                Err(e) => Some(Err(e)),
                Ok(None) => None,
                Ok(Some(true)) if t.infomask & heap::HEAP_HASEXTERNAL != 0 => None,
                Ok(Some(true)) => Some(f(&t).map(Some)),
                // the end of the chain: nothing visible
                Ok(Some(false)) if t.infomask2 & HEAP_HOT_UPDATED == 0 || t.ctid.0 != blk => {
                    Some(Ok(None))
                }
                Ok(Some(false)) => None,
            }
        };
        let n = self.seen.get() + 1;
        self.seen.set(n);
        let snap = snap_key(snapshot);
        if self.copied.get() == Some(snap) {
            return read(&self.copy.borrow().as_ref().unwrap()[..]);
        }
        if n >= COPY_AT {
            // (a copy made under another snapshot is taken again)
            let mut copy = self.copy.borrow_mut();
            let buf = copy.get_or_insert_with(|| Box::new([0; BLCKSZ]));
            (self.c.buffers).read_frame(p.frame?, self.rel, Fork::Main, blk, |p| {
                buf.copy_from_slice(p)
            })?;
            self.copied.set(Some(snap));
            return read(&buf[..]);
        }
        (self.c.buffers).read_frame(p.frame?, self.rel, Fork::Main, blk, read)?
    }

    pub fn rel(&self) -> RelFileLocator {
        self.rel
    }
}

impl Drop for IndexFetch {
    fn drop(&mut self) {
        self.release();
    }
}

/// The tuples of the HOT chain starting at `(blk, off)` on page `p`, as
/// far as the page links them (visibility decides how far
/// [`hot_search_chain`] goes).
/// (A tuple that doesn't parse ends it, its error raised only if reached.)
/// The first member apart, so the usual one-tuple chain allocates no Vec.
fn hot_chain(p: &[u8], (blk, off): Tid) -> Chain {
    let max = if page::is_new(p) {
        0
    } else {
        page::max_offset(p)
    };
    let mut out = Chain::default();
    let mut push = |t| match out.0 {
        None => out.0 = Some(t),
        Some(_) => out.1.push(t),
    };
    let mut off = off;
    let mut at_chain_start = true;
    // (a chain can't be longer than the page's line pointers)
    for _ in 0..=max {
        if off == 0 || off > max {
            break;
        }
        let lp = page::item_id(p, off);
        if lp.flags == page::LP_REDIRECT && at_chain_start {
            off = lp.off;
            at_chain_start = false;
            continue;
        }
        let (s, l) = (lp.off as usize, lp.len as usize);
        if lp.flags != LP_NORMAL || s + l > BLCKSZ || l < heap::HEADER_LEN {
            break;
        }
        let t = match HeapTuple::parse(p[s..s + l].to_vec(), (blk, off), lp.off) {
            Ok(t) => t,
            Err(e) => {
                push(Err(e));
                break;
            }
        };
        if at_chain_start && t.infomask2 & heap::HEAP_ONLY_TUPLE != 0 {
            break;
        }
        let next = (t.infomask2 & HEAP_HOT_UPDATED != 0 && t.ctid.0 == blk).then_some(t.ctid.1);
        push(Ok(t));
        let Some(n) = next else { break };
        off = n;
        at_chain_start = false;
    }
    out
}

type Chain = (Option<Result<HeapTuple>>, Vec<Result<HeapTuple>>);

/// `heap_hot_search_buffer`'s walk over [`hot_chain`]'s tuples: the first
/// visible one whose xmin matches its predecessor's updater.
fn hot_search_chain(
    c: &Cluster,
    rel: RelFileLocator,
    (first, rest): Chain,
    mut visible: impl FnMut(&HeapTuple) -> Result<bool>,
) -> Result<Option<HeapTuple>> {
    let mut prev_xmax: Option<TransactionId> = None;
    let n = first.is_some() as usize + rest.len();
    for (i, t) in first.into_iter().chain(rest).enumerate() {
        let mut t = t?;
        t.rel = Some(rel);
        if prev_xmax.is_some_and(|x| x != t.xmin) {
            break;
        }
        if visible(&t)? {
            return Ok(Some(t));
        }
        if i + 1 < n {
            prev_xmax = Some(heap::update_xid(&t, c)?);
        }
    }
    Ok(None)
}

/// [`hot_search`] on a copy `p` of block `blk`.
pub(crate) fn hot_search_page(
    c: &Cluster,
    rel: RelFileLocator,
    p: &[u8],
    tid: Tid,
    visible: impl FnMut(&HeapTuple) -> Result<bool>,
) -> Result<Option<HeapTuple>> {
    hot_search_chain(c, rel, hot_chain(p, tid), visible)
}

/// Write back the header fields a delete/update changes.
fn store_header(p: &mut [u8], t: &HeapTuple) {
    let at = page::item_id(p, t.tid.1).off as usize;
    p[at + 4..at + 8].copy_from_slice(&t.xmax.to_le_bytes());
    p[at + 8..at + 12].copy_from_slice(&t.cid.to_le_bytes());
    put_ctid(&mut p[at..], t.ctid);
    p[at + 18..at + 20].copy_from_slice(&t.infomask2.to_le_bytes());
    p[at + 20..at + 22].copy_from_slice(&t.infomask.to_le_bytes());
}

pub(crate) fn put_ctid(t: &mut [u8], tid: Tid) {
    t[12..14].copy_from_slice(&((tid.0 >> 16) as u16).to_le_bytes());
    t[14..16].copy_from_slice(&(tid.0 as u16).to_le_bytes());
    t[16..18].copy_from_slice(&tid.1.to_le_bytes());
}

/// `PageClearAllVisible` + `visibilitymap_clear`, if the page was
/// all-visible: whether it was, and the map block if its bits changed.
fn clear_all_visible(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
) -> Result<(bool, Option<u32>)> {
    let flags = page::header(pool.lock_page(&c.smgr, rel, Fork::Main, blk)?).flags;
    if flags & PD_ALL_VISIBLE == 0 {
        return Ok((false, None));
    }
    // in place: the caller's record covers it
    let p = pool.held_mut(&c.smgr, rel, Fork::Main, blk)?;
    page::set_flags(&mut p[..], flags & !PD_ALL_VISIBLE);
    Ok((true, vm_clear(pool, c, rel, blk, 3)?))
}

/// `visibilitymap_clear` of `bits` (1 all-visible, 2 all-frozen) for heap
/// block `blk`: the map block, if they were set.
fn vm_clear(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
    bits: u8,
) -> Result<Option<u32>> {
    // visibilitymap.c: 2 bits per heap block after the page header.
    const PER_PAGE: u32 = (BLCKSZ as u32 - page::HEADER_SIZE as u32) * 4;
    let (map_blk, rest) = (blk / PER_PAGE, blk % PER_PAGE);
    let (at, mask) = (
        page::HEADER_SIZE + rest as usize / 4,
        bits << ((rest % 4) * 2),
    );
    if map_blk < pool.nblocks(&c.smgr, rel, Fork::Vm)?
        && pool.lock_page(&c.smgr, rel, Fork::Vm, map_blk)?[at] & mask != 0
    {
        // in place: the caller's record registers the map block
        pool.held_mut(&c.smgr, rel, Fork::Vm, map_blk)?[at] &= !mask;
        return Ok(Some(map_blk));
    }
    Ok(None)
}

/// Where `put` put a tuple, and what `clear_all_visible` did there.
#[derive(Clone, Copy)]
struct Placed {
    tid: Tid,
    cleared: bool,
    vm: Option<u32>,
}

/// Put a prepared tuple on block `blk` (`RelationPutHeapTuple`), set its
/// ctid; `None` if it doesn't fit. `clear_vm`: clear the page's
/// all-visible bits now (else the caller does).
fn put(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
    t: &[u8],
    xid: TransactionId,
    clear_vm: bool,
) -> Result<Option<Placed>> {
    let free = page::heap_free_space(pool.lock_page(&c.smgr, rel, Fork::Main, blk)?);
    if free < t.len().next_multiple_of(8) {
        return Ok(None);
    }
    // in place: the caller's record covers it
    let p = pool.held_mut(&c.smgr, rel, Fork::Main, blk)?;
    let off = page::add_heap_item(&mut p[..], t).expect("free space was checked");
    let at = page::item_id(&p[..], off).off as usize;
    put_ctid(&mut p[at..], (blk, off));
    page::set_prunable(&mut p[..], xid);
    let all_visible = page::header(&p[..]).flags & PD_ALL_VISIBLE != 0;
    let (cleared, vm) = if clear_vm && all_visible {
        clear_all_visible(pool, c, rel, blk)?
    } else {
        (false, None)
    };
    Ok(Some(Placed {
        tid: (blk, off),
        cleared,
        vm,
    }))
}

/// `BulkInsertState` (heapam.c GetBulkInsertState) plus the statement's
/// `TABLE_INSERT_SKIP_FSM` option: the page inserts go to, and the pages a
/// bulk extension left over (hio.c RelationAddBlocks).
pub struct BulkInsert {
    current: Option<u32>,
    next_free: Option<u32>,
    last_free: u32,
    already_extended_by: u32,
    skip_fsm: bool,
    /// a frozen insert extended the visibility map (see `insert_multi`)
    vm_extended: bool,
}

impl BulkInsert {
    /// `skip_fsm`: `TABLE_INSERT_SKIP_FSM` (CTAS, matviews, table rewrites,
    /// COPY into a relation new in the transaction).
    pub fn new(skip_fsm: bool) -> Self {
        BulkInsert {
            current: None,
            next_free: None,
            last_free: 0,
            already_extended_by: 0,
            skip_fsm,
            vm_extended: false,
        }
    }
}

const MAX_BUFFERS_TO_EXTEND_BY: u32 = 64;

/// `RelationGetBufferForTuple`: the target block if it has room, else
/// the page the FSM offers (each one too full recorded as such on the
/// way), else the last page, else a new page. A page takes the tuple if
/// `save` bytes (`saveFreeSpace`, from fillfactor) stay free after it.
/// With a [`BulkInsert`] the pages left from the last bulk extension come
/// before the FSM and the relation grows by several pages at once.
/// `num_pages`: how many pages the caller expects to need (heap_multi_insert).
/// `other`: the block an update holds its old version on
/// (`otherBuffer`), not held on entry, held with the target on return;
/// `clear_vm` as for [`put`]. `x`'s session keeps
/// the target block; `ssi`: check for serializable conflicts.
#[allow(clippy::too_many_arguments)]
fn put_anywhere(
    pool: &mut Pool,
    x: &Transaction,
    rel: RelFileLocator,
    t: &[u8],
    xid: TransactionId,
    save: usize,
    mut bi: Option<&mut BulkInsert>,
    num_pages: u32,
    other: Option<u32>,
    clear_vm: bool,
    ssi: bool,
) -> Result<Placed> {
    let c = x.cluster();
    let targets = x.target_blocks();
    // heap_insert's CheckForSerializableConflictIn (relation-level SIREAD
    // locks are all a new tuple can conflict with): after the target page
    // is locked, before the tuple goes on it, so no scan slips in between.
    let check = || match ssi {
        true => crate::predicate::check_conflict_in(x, &rel, None, None),
        false => Ok(()),
    };
    let use_fsm = bi.as_ref().is_none_or(|b| !b.skip_fsm);
    let len = t.len().next_multiple_of(8);
    // nearlyEmptyFreeSpace
    let nearly_empty = MAX_HEAP_TUPLE_SIZE - (page::MAX_HEAP_TUPLES_PER_PAGE as usize / 8 * 4);
    let need = if len + save > nearly_empty {
        len.max(nearly_empty)
    } else {
        len + save
    };
    let n = pool.nblocks(&c.smgr, rel, Fork::Main)?;
    let mut target = match bi.as_ref().and_then(|b| b.current) {
        Some(b) => Some(b),
        None => targets.get(c, rel),
    }
    .filter(|&b| b < n);
    if target.is_none() && use_fsm {
        target = crate::freespace::get_page_with_free_space(pool, c, rel, need)?;
    }
    if target.is_none() && n > 0 {
        target = Some(n - 1);
    }
    while let Some(blk) = target {
        if blk >= n {
            break;
        }
        // Both pages locked, the lower block first.
        if let Some(o) = other.filter(|&o| o < blk) {
            pool.lock_page(&c.smgr, rel, Fork::Main, o)?;
        }
        let new = page::is_new(&pool.lock_page(&c.smgr, rel, Fork::Main, blk)?[..]);
        if let Some(o) = other.filter(|&o| o > blk) {
            pool.lock_page(&c.smgr, rel, Fork::Main, o)?;
        }
        if new {
            let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
            page::init(&mut p[..], 0);
        }
        let free = page::heap_free_space(pool.lock_page(&c.smgr, rel, Fork::Main, blk)?);
        if need <= free {
            check()?;
        }
        if need <= free
            && let Some(placed) = put(pool, c, rel, blk, t, xid, clear_vm)?
        {
            targets.set(c, rel, blk);
            if let Some(b) = bi {
                b.current = Some(blk);
            }
            return Ok(placed);
        }
        // LockBuffer(buffer, BUFFER_LOCK_UNLOCK) before the FSM
        c.buffers.unlock(pool, rel, Fork::Main, blk)?;
        if let Some(o) = other.filter(|&o| o != blk) {
            c.buffers.unlock(pool, rel, Fork::Main, o)?;
        }
        if let Some(b) = bi.as_deref_mut()
            && let Some(nf) = b.next_free
        {
            // an ongoing bulk extension
            if use_fsm {
                crate::freespace::record(pool, c, rel, blk, free)?;
            }
            target = Some(nf);
            b.next_free = (nf < b.last_free).then_some(nf + 1);
            continue;
        }
        if !use_fsm {
            break;
        }
        target = crate::freespace::record_and_get(pool, c, rel, blk, free, need)?;
    }
    // RelationAddBlocks (no extension lock waiters to count: ours is the
    // only backend extending)
    let extend_by = match bi.as_deref() {
        None => 1,
        Some(b) => num_pages
            .max(b.already_extended_by)
            .min(MAX_BUFFERS_TO_EXTEND_BY),
    };
    // The other page first, below the new block. (Stock takes it after
    // extending, conditionally: it does no I/O holding it.)
    if let Some(o) = other {
        pool.lock_page(&c.smgr, rel, Fork::Main, o)?;
    }
    // BAS_BULKWRITE: a bistate's extends count in that I/O context
    pool.bulk = bi.is_some();
    let r = pool.extend_by(&c.smgr, rel, Fork::Main, extend_by, |p| page::init(p, 0));
    // the other new pages stay zeroed until used (and unlocked)
    if let Ok(blk) = r {
        for b in blk + 1..blk + extend_by {
            pool.unlock_unlogged(rel, Fork::Main, b);
        }
    }
    pool.bulk = false;
    let blk = r?;
    // with a bistate only the pages beyond the ones the caller needs go
    // into the FSM (not_in_fsm_pages)
    let not_in_fsm = num_pages;
    if use_fsm && bi.is_some() && not_in_fsm < extend_by {
        for i in not_in_fsm..extend_by {
            crate::freespace::record(pool, c, rel, blk + i, BLCKSZ - page::HEADER_SIZE)?;
        }
        crate::freespace::vacuum_range(pool, c, rel, blk + not_in_fsm, blk + extend_by)?;
    }
    if let Some(b) = bi {
        (b.next_free, b.last_free) = if extend_by > 1 {
            (Some(blk + 1), blk + extend_by - 1)
        } else {
            (None, 0)
        };
        b.already_extended_by += extend_by;
        b.current = Some(blk);
    }
    targets.set(c, rel, blk);
    check()?;
    Ok(put(pool, c, rel, blk, t, xid, clear_vm)?.expect("a tuple fits an empty page"))
}

// heapam_xlog.h
const XLOG_HEAP_INSERT: u8 = 0x00;
const XLOG_HEAP_DELETE: u8 = 0x10;
const XLOG_HEAP_UPDATE: u8 = 0x20;
const XLOG_HEAP_HOT_UPDATE: u8 = 0x40;
const XLOG_HEAP_LOCK: u8 = 0x60;
const XLOG_HEAP_CONFIRM: u8 = 0x50;
const XLOG_HEAP_INPLACE: u8 = 0x70;
const XLOG_HEAP_INIT_PAGE: u8 = 0x80;
const XLH_INSERT_IS_SPECULATIVE: u8 = 1 << 2;
const XLH_DELETE_IS_SUPER: u8 = 1 << 3;

/// The ctid offset of a speculatively inserted tuple, whose block number
/// is the inserter's token (`SpecTokenOffsetNumber`).
pub const SPEC_TOKEN_OFFSET: u16 = 0xfffe;

/// `compute_infobits`.
fn infobits(infomask: u16, infomask2: u16) -> u8 {
    use crate::heap::{
        HEAP_XMAX_EXCL_LOCK, HEAP_XMAX_IS_MULTI, HEAP_XMAX_KEYSHR_LOCK, HEAP_XMAX_LOCK_ONLY,
    };
    let bit = |m: u16, b: u8| if m != 0 { b } else { 0 };
    bit(infomask & HEAP_XMAX_IS_MULTI, 0x01)
        | bit(infomask & HEAP_XMAX_LOCK_ONLY, 0x02)
        | bit(infomask & HEAP_XMAX_EXCL_LOCK, 0x04)
        | bit(infomask & HEAP_XMAX_KEYSHR_LOCK, 0x08)
        | bit(infomask2 & HEAP_KEYS_UPDATED, 0x10)
}

/// A logged old row: `xl_heap_header` + data, and whether it's the whole
/// row (`REPLICA IDENTITY FULL`).
type OldKey = (Vec<u8>, bool);

/// A table's REPLICA IDENTITY, for the old rows logical decoding logs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplIdent {
    /// `NOTHING`, or `DEFAULT` without a primary key.
    Nothing,
    /// `FULL`: the whole old row.
    Full,
    /// `DEFAULT` / `USING INDEX`: these columns (0-based) of the old row,
    /// with their `attmissingval` (a row stored before the column was
    /// added has it: heap_deform_tuple's getmissingattr).
    Key(Vec<(usize, Option<Datum>)>),
}

const XLOG_HEAP2_NEW_CID: u8 = 0x70;
const XLH_INSERT_CONTAINS_NEW_TUPLE: u8 = 1 << 3;
const XLH_INSERT_ON_TOAST_RELATION: u8 = 1 << 4;
const XLH_UPDATE_CONTAINS_OLD_TUPLE: u8 = 1 << 2;
const XLH_UPDATE_CONTAINS_OLD_KEY: u8 = 1 << 3;
const XLH_UPDATE_CONTAINS_NEW_TUPLE: u8 = 1 << 4;
const XLH_DELETE_CONTAINS_OLD_TUPLE: u8 = 1 << 1;
const XLH_DELETE_CONTAINS_OLD_KEY: u8 = 1 << 2;
const XLH_DELETE_NO_LOGICAL: u8 = 1 << 5;

/// What logical decoding needs logged for writes to `rel`:
/// `RelationIsLogicallyLogged` (`Some(false)`: the new rows' data, old
/// rows by replica identity) or `RelationIsAccessibleInLogicalDecoding`
/// (`Some(true)`: a catalog, whose row versions' command ids go out as
/// `XLOG_HEAP2_NEW_CID`); `None` while it isn't active.
// ponytail: a catalog is told by its file number below
// FirstNormalObjectId (no relation here, only its locator): a catalog
// rewritten into a new file (VACUUM FULL pg_class) isn't seen as one, and
// user_catalog_table isn't supported.
/// `None` too for writes the transaction marked not for decoding
/// ([`Transaction::set_no_logical`]).
fn logical(x: &Transaction, rel: RelFileLocator) -> Option<bool> {
    let c = x.cluster();
    (rel.backend.is_none() && c.slots.logical_info_active() && !x.no_logical(rel))
        .then(|| c.is_catalog_file(rel))
}

/// `log_heap_new_cid`: the command ids of catalog tuple `t` (header as now
/// stored) for decoding-time catalog snapshots.
fn log_new_cid(pool: &mut Pool, x: &Transaction, rel: RelFileLocator, t: &HeapTuple) -> Result<()> {
    const INVALID: CommandId = u32::MAX;
    let (cmin, cmax, combo) = if t.infomask & HEAP_COMBOCID != 0 {
        let (a, b) = x.combo_parts(t.cid);
        (a, b, t.cid)
    } else if t.infomask & HEAP_XMAX_INVALID != 0 {
        (t.cid, INVALID, INVALID)
    } else {
        (INVALID, t.cid, INVALID)
    };
    let mut r = Record::new(xlog::RM_HEAP2_ID, XLOG_HEAP2_NEW_CID, x.xid()?);
    // xl_heap_new_cid: top_xid, cmin, cmax, combocid, target_locator,
    // target_tid
    (r.main).u32(x.top_xid()?).u32(cmin).u32(cmax).u32(combo);
    (r.main)
        .locator(&rel)
        .u16((t.tid.0 >> 16) as u16)
        .u16(t.tid.0 as u16)
        .u16(t.tid.1);
    x.cluster().buffers.log(pool, &r).map(drop)
}

/// `ExtractReplicaIdentity`: the part of old row `old` an update or delete
/// of `rel` logs (`xl_heap_header` and the data), and whether it is the
/// whole row. `changed`: an update's new values (as stored); a key that
/// didn't change isn't logged.
fn replica_identity(
    x: &Transaction,
    rel: RelFileLocator,
    desc: Option<&[crate::Attr]>,
    old: &HeapTuple,
    changed: Option<&[Option<Datum>]>,
) -> Result<Option<OldKey>> {
    let ident = x.replica_identity(rel);
    let Some(desc) = desc else {
        return Ok(None);
    };
    let c = x.cluster();
    let rels: Vec<crate::toast::ToastInfo> = x
        .toast_info(rel)
        .map(|i| (*i).clone())
        .into_iter()
        .collect();
    // the values, and which were stored out of line
    let deform = || {
        let mut v = old.deform_with(desc, &mut |p| crate::toast::detoast(c, &rels, p))?;
        let mut external = vec![false; v.len()];
        // stored as plain values again (toast_flatten_tuple)
        for (i, d) in v.iter_mut().enumerate() {
            if let Some(Datum::Toasted(t)) = d {
                external[i] = t.chunk_id.is_some();
                *d = Some(Datum::ByRef(t.bytes.clone()));
            }
        }
        Ok::<_, errors::PgError>((v, external))
    };
    let tuple = match &ident {
        ReplIdent::Nothing => return Ok(None),
        ReplIdent::Full if old.infomask & HEAP_HASEXTERNAL == 0 => old.data.clone(),
        ReplIdent::Full => heap::form_tuple(desc, &deform()?.0)?,
        ReplIdent::Key(cols) if cols.is_empty() => return Ok(None),
        ReplIdent::Key(key) => {
            let (mut v, external) = deform()?;
            for (i, m) in key {
                if *i >= old.natts()
                    && let Some(d) = v.get_mut(*i)
                {
                    *d = m.clone();
                }
            }
            let cols: Vec<usize> = key.iter().map(|k| k.0).collect();
            // (an out-of-line key is logged even unchanged: id_has_external)
            if let Some(new) = changed
                && !cols.iter().any(|&i| external.get(i) == Some(&true))
            {
                let same = |i: &usize| match (v.get(*i), new.get(*i)) {
                    (Some(Some(a)), Some(Some(b))) => a == b,
                    (Some(None), Some(None)) => true,
                    _ => false,
                };
                if cols.iter().all(same) {
                    return Ok(None);
                }
            }
            for (i, d) in v.iter_mut().enumerate() {
                if !cols.contains(&i) {
                    *d = None;
                }
            }
            heap::form_tuple(desc, &v)?
        }
    };
    Ok(Some((tuple[18..].to_vec(), ident == ReplIdent::Full)))
}

/// The page holds just the tuple at offset 1: replay can rebuild it from
/// scratch (`XLOG_HEAP_INIT_PAGE`).
fn only_tuple(pool: &mut Pool, c: &Cluster, rel: RelFileLocator, tid: Tid) -> Result<bool> {
    let p = pool.lock_page(&c.smgr, rel, Fork::Main, tid.0)?;
    Ok(tid.1 == 1 && page::max_offset(&p[..]) == 1)
}

/// heap_insert's XLOG_HEAP_INSERT: `t` is the tuple as stored.
#[allow(clippy::too_many_arguments)]
fn log_insert(
    pool: &mut Pool,
    x: &Transaction,
    rel: RelFileLocator,
    at: Placed,
    t: &[u8],
    xid: TransactionId,
    speculative: bool,
    extra: u8,
) -> Result<()> {
    let c = x.cluster();
    let (mut info, mut flags) = (XLOG_HEAP_INSERT, xlog::REGBUF_STANDARD);
    let logical = logical(x, rel);
    if logical == Some(true) {
        let mut h = HeapTuple::parse(t.to_vec(), at.tid, 0)?;
        h.infomask |= HEAP_XMAX_INVALID;
        log_new_cid(pool, x, rel, &h)?;
    }
    if only_tuple(pool, c, rel, at.tid)? {
        info |= XLOG_HEAP_INIT_PAGE;
        flags |= xlog::REGBUF_WILL_INIT;
    }
    let mut r = Record::new(xlog::RM_HEAP_ID, info, xid);
    // xl_heap_insert: offnum, flags (XLH_INSERT_ALL_VISIBLE_CLEARED,
    // XLH_INSERT_IS_SPECULATIVE)
    let spec = if speculative {
        XLH_INSERT_IS_SPECULATIVE
    } else {
        0
    };
    let mut xlflags = at.cleared as u8 | spec;
    if logical == Some(false) {
        xlflags |= XLH_INSERT_CONTAINS_NEW_TUPLE;
        flags |= xlog::REGBUF_KEEP_DATA;
        xlflags |= extra;
    }
    r.main.u16(at.tid.1).u8(xlflags);
    // xl_heap_header (t_infomask2, t_infomask, t_hoff), then bitmap and data
    let d = r.block(0, rel, Fork::Main, at.tid.0, flags);
    d.extend_from_slice(&t[18..]);
    if let Some(vm) = at.vm {
        r.block(1, rel, Fork::Vm, vm, 0);
    }
    c.buffers.log(pool, &r).map(drop)
}

/// `heap_insert`: a new row version from this transaction's current
/// command. Returns where it went.
pub fn insert(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    values: &[Option<Datum>],
) -> Result<Tid> {
    insert_opts(x, rel, desc, values, None, 0, false)
}

/// [`insert`] of a TOAST chunk (`XLH_INSERT_ON_TOAST_RELATION`: logical
/// decoding holds back streaming until the row using it comes).
pub fn insert_toast(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    values: &[Option<Datum>],
) -> Result<Tid> {
    insert_opts(x, rel, desc, values, None, 0, true)
}

/// [`insert`] with a [`BulkInsert`] state carried across the statement's
/// inserts (`heap_insert` with a bistate).
pub fn insert_bulk(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    values: &[Option<Datum>],
    bi: &mut BulkInsert,
) -> Result<Tid> {
    insert_opts(x, rel, desc, values, Some(bi), 0, false)
}

/// `heap_insert` with `HEAP_INSERT_SPECULATIVE`: the new tuple's ctid
/// holds speculative insertion `token` (from
/// [`Transaction::spec_lock_acquire`]) until [`finish_speculative`] or
/// [`abort_speculative`].
pub fn insert_speculative(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    values: &[Option<Datum>],
    token: u32,
) -> Result<Tid> {
    insert_opts(x, rel, desc, values, None, token, false)
}

/// `token`: 0, or a speculative insertion's; `toast`: a TOAST chunk.
#[allow(clippy::too_many_arguments)]
fn insert_opts(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    values: &[Option<Datum>],
    bi: Option<&mut BulkInsert>,
    token: u32,
    toast: bool,
) -> Result<Tid> {
    let xid = x.xid()?;
    let t = prepare(
        x,
        rel,
        desc,
        values,
        (xid, x.command_id(true)),
        0,
        false,
        &[],
    )?;
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let save = x.target_page_free_space(rel);
    let at = put_anywhere(&mut pool, x, rel, &t, xid, save, bi, 1, None, true, true)?;
    if token != 0 {
        // RelationPutHeapTuple leaves the token in place
        let p = pool.held_mut(&c.smgr, rel, Fork::Main, at.tid.0)?;
        let off = page::item_id(&p[..], at.tid.1).off as usize;
        put_ctid(&mut p[off..], (token, SPEC_TOKEN_OFFSET));
    }
    let extra = if toast {
        XLH_INSERT_ON_TOAST_RELATION
    } else {
        0
    };
    log_insert(&mut pool, x, rel, at, &t, xid, token != 0, extra)?;
    Ok(at.tid)
}

/// `heap_finish_speculative`: the speculative insertion at `tid` went
/// ahead; its ctid points at itself like any new tuple's
/// (`XLOG_HEAP_CONFIRM`).
pub fn finish_speculative(x: &Transaction, rel: RelFileLocator, tid: Tid) -> Result<()> {
    let xid = x.xid()?;
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    tuple_on(pool.lock_page(&c.smgr, rel, Fork::Main, tid.0)?, tid)?;
    let p = pool.held_mut(&c.smgr, rel, Fork::Main, tid.0)?;
    let at = page::item_id(&p[..], tid.1).off as usize;
    put_ctid(&mut p[at..], tid);
    let mut r = Record::new(xlog::RM_HEAP_ID, XLOG_HEAP_CONFIRM, xid);
    // xl_heap_confirm: offnum
    r.main.u16(tid.1);
    r.block(0, rel, Fork::Main, tid.0, xlog::REGBUF_STANDARD);
    c.buffers.log(&mut pool, &r).map(drop)
}

/// `heap_abort_speculative`: kill this transaction's speculatively
/// inserted tuple at `tid` (or a TOAST chunk of one): with xmin invalid
/// it is dead to everyone at once, so nobody waits for this transaction
/// over it (`XLOG_HEAP_DELETE` with `XLH_DELETE_IS_SUPER`). Its
/// out-of-line values (`desc` is its layout) go the same way.
pub fn abort_speculative(
    x: &Transaction,
    rel: RelFileLocator,
    tid: Tid,
    desc: &[Attr],
) -> Result<()> {
    let xid = x.xid()?;
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let mut t = tuple_on(pool.lock_page(&c.smgr, rel, Fork::Main, tid.0)?, tid)?;
    if t.xmin != xid {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "attempted to kill a tuple inserted by another transaction"
        ));
    }
    let ptrs = if t.infomask & HEAP_HASEXTERNAL != 0 {
        crate::toast::external_pointers(&t, desc)?
    } else {
        Vec::new()
    };
    let p = pool.held_mut(&c.smgr, rel, Fork::Main, tid.0)?;
    // ponytail: prunable from our xid on, not TransactionXmin (pruned a
    // little later than stock's)
    page::set_prunable(&mut p[..], xid);
    t.infomask &= !(HEAP_XMAX_BITS | HEAP_MOVED);
    t.infomask2 &= !HEAP_KEYS_UPDATED;
    t.ctid = tid;
    store_header(&mut p[..], &t);
    let at = page::item_id(&p[..], tid.1).off as usize;
    p[at..at + 4].copy_from_slice(&0u32.to_le_bytes());
    let mut r = Record::new(xlog::RM_HEAP_ID, XLOG_HEAP_DELETE, xid);
    // xl_heap_delete: xmax, offnum, infobits_set, flags
    (r.main)
        .u32(xid)
        .u16(tid.1)
        .u8(infobits(t.infomask, t.infomask2))
        .u8(XLH_DELETE_IS_SUPER);
    r.block(0, rel, Fork::Main, tid.0, xlog::REGBUF_STANDARD);
    c.buffers.log(&mut pool, &r)?;
    drop(pool);
    crate::toast::delete_values(x, rel, &ptrs, true)
}

/// `heap_multi_insert_pages`: whole pages the tuples from `done` on need.
fn multi_insert_pages(tups: &[Vec<u8>], done: usize, save: usize) -> u32 {
    let avail = BLCKSZ - page::HEADER_SIZE - save;
    let (mut page_avail, mut npages) = (avail, 1);
    for t in &tups[done..] {
        let sz = 4 + t.len().next_multiple_of(8);
        if page_avail < sz {
            npages += 1;
            page_avail = avail;
        }
        page_avail = page_avail.saturating_sub(sz);
    }
    npages
}

/// The page-end of heap_multi_insert: one `XLOG_HEAP2_MULTI_INSERT`
/// record for the rows `on_page` put on page `blk` (`first`: the first
/// one's placement, which cleared the page's all-visible bit if any;
/// `last`: the call's last page, `XLH_INSERT_LAST_IN_MULTI`). With
/// `frozen` (`HEAP_INSERT_FROZEN`), a page that was empty goes
/// all-visible and all-frozen (`PageSetAllVisible`, `visibilitymap_set`,
/// `XLH_INSERT_ALL_FROZEN_SET`). Whether the map was extended.
#[allow(clippy::too_many_arguments)]
fn log_multi_insert(
    pool: &mut Pool,
    x: &Transaction,
    rel: RelFileLocator,
    (blk, first): (u32, Placed),
    on_page: &[(u16, usize)],
    tups: &[Vec<u8>],
    xid: TransactionId,
    (frozen, last): (bool, bool),
) -> Result<bool> {
    const XLOG_HEAP2_MULTI_INSERT: u8 = 0x50;
    const XLH_INSERT_LAST_IN_MULTI: u8 = 1 << 1;
    const XLH_INSERT_ALL_FROZEN_SET: u8 = 1 << 5;
    let c = x.cluster();
    let logical = logical(x, rel);
    if logical == Some(true) {
        for &(off, i) in on_page {
            let mut h = HeapTuple::parse(tups[i].clone(), (blk, off), 0)?;
            h.infomask |= HEAP_XMAX_INVALID;
            log_new_cid(pool, x, rel, &h)?;
        }
    }
    // starting_with_empty_page: the rows are all the page has
    let p = pool.lock_page(&c.smgr, rel, Fork::Main, blk)?;
    let starting_empty = on_page[0].0 == 1 && page::max_offset(&p[..]) as usize == on_page.len();
    let init = starting_empty;
    let all_frozen = frozen && starting_empty;
    let (mut vm, mut vm_extended) = (first.vm, false);
    if all_frozen {
        vm_extended = pool.nblocks(&c.smgr, rel, Fork::Vm)? <= blk / crate::vacuumlazy::VM_PER_PAGE;
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
        let f = page::header(&p[..]).flags;
        page::set_flags(&mut p[..], f | PD_ALL_VISIBLE);
        p[20..24].fill(0); // pd_prune_xid: nothing to prune
        vm = Some(crate::vacuumlazy::vm_set(pool, c, rel, blk, 3)?);
    }
    let (mut info, mut flags) = (XLOG_HEAP2_MULTI_INSERT, xlog::REGBUF_STANDARD);
    if init {
        info |= XLOG_HEAP_INIT_PAGE;
        flags |= xlog::REGBUF_WILL_INIT;
    }
    // XLH_INSERT_ALL_VISIBLE_CLEARED
    let mut xlflags = if all_frozen {
        XLH_INSERT_ALL_FROZEN_SET
    } else {
        first.cleared as u8
    };
    if last {
        xlflags |= XLH_INSERT_LAST_IN_MULTI;
    }
    if logical == Some(false) {
        xlflags |= XLH_INSERT_CONTAINS_NEW_TUPLE;
        flags |= xlog::REGBUF_KEEP_DATA;
    }
    let mut r = Record::new(xlog::RM_HEAP2_ID, info, xid);
    // xl_heap_multi_insert: flags, pad, ntuples, offsets[] unless INIT_PAGE
    r.main.u8(xlflags).u8(0).u16(on_page.len() as u16);
    if !init {
        for &(off, _) in on_page {
            r.main.u16(off);
        }
    }
    let d = r.block(0, rel, Fork::Main, blk, flags);
    for &(_, i) in on_page {
        // xl_multi_insert_tuple: datalen, t_infomask2, t_infomask, t_hoff,
        // SHORTALIGNed, then the bitmap and data
        if !d.len().is_multiple_of(2) {
            d.push(0);
        }
        let t = &tups[i];
        d.extend_from_slice(&((t.len() - 23) as u16).to_le_bytes());
        d.extend_from_slice(&t[18..]);
    }
    if let Some(vm) = vm {
        r.block(1, rel, Fork::Vm, vm, 0);
    }
    c.buffers.log(pool, &r)?;
    Ok(vm_extended)
}

/// `heap_multi_insert`: several rows at once (COPY's buffer). The page
/// count the relation is extended by follows the rows still to place.
pub fn insert_multi(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    rows: &[Vec<Option<Datum>>],
    bi: &mut BulkInsert,
    frozen: bool,
) -> Result<Vec<Tid>> {
    let xid = x.xid()?;
    let cid = (xid, x.command_id(true));
    // HEAP_INSERT_FROZEN: HeapTupleHeaderSetXminFrozen
    let fz = if frozen { heap::HEAP_XMIN_FROZEN } else { 0 };
    let tups = (rows.iter())
        .map(|r| prepare(x, rel, desc, r, cid, fz, false, &[]))
        .collect::<Result<Vec<_>>>()?;
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    // heap_multi_insert: checked first only to fail early; the check that
    // counts is the one at the end, after every page's lock was let go.
    crate::predicate::check_conflict_in(x, &rel, None, None)?;
    let save = x.target_page_free_space(rel);
    let mut out = Vec::with_capacity(tups.len());
    let (mut npages, mut npages_used, mut starting_empty) = (0, 0, false);
    let mut i = 0;
    while i < tups.len() {
        if i == 0 || !starting_empty {
            npages = multi_insert_pages(&tups, i, save);
            npages_used = 0;
        } else {
            npages_used += 1;
        }
        let at = put_anywhere(
            &mut pool,
            x,
            rel,
            &tups[i],
            xid,
            save,
            Some(bi),
            (npages - npages_used).max(1),
            None,
            !frozen,
            false,
        )?;
        starting_empty = at.tid.1 == 1;
        let blk = at.tid.0;
        // heap_multi_insert: one XLOG_HEAP2_MULTI_INSERT per page
        let mut on_page: Vec<(u16, usize)> = vec![(at.tid.1, i)];
        out.push(at.tid);
        i += 1;
        // as many more as the page takes, in place (its all-visible bit
        // is clear now if it is to be: `put` cleared it)
        let p = pool.held_mut(&c.smgr, rel, Fork::Main, blk)?;
        while i < tups.len()
            && page::heap_free_space(&p[..]) >= tups[i].len().next_multiple_of(8) + save
        {
            let off = page::add_heap_item(&mut p[..], &tups[i]).expect("free space was checked");
            let at = page::item_id(&p[..], off).off as usize;
            put_ctid(&mut p[at..], (blk, off));
            page::set_prunable(&mut p[..], xid);
            on_page.push((off, i));
            out.push((blk, off));
            i += 1;
        }
        let last = i == tups.len();
        bi.vm_extended |= log_multi_insert(
            &mut pool,
            x,
            rel,
            (blk, at),
            &on_page,
            &tups,
            xid,
            (frozen, last),
        )?;
        // the page is full: let it (and its map page) go
        pool.log_touched()?;
    }
    crate::predicate::check_conflict_in(x, &rel, None, None)?;
    if bi.vm_extended {
        // vm_extend's CacheInvalidateSmgr: the smgr entry (and its target
        // block) is closed at the next command counter increment
        c.forget_target_block(rel);
    }
    Ok(out)
}

/// `LockTupleMode`, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LockMode {
    KeyShare,
    Share,
    NoKeyExclusive,
    Exclusive,
}

impl LockMode {
    /// `get_mxact_status_for_lock`.
    fn status(self, is_update: bool) -> Status {
        match (self, is_update) {
            (LockMode::KeyShare, _) => Status::ForKeyShare,
            (LockMode::Share, _) => Status::ForShare,
            (LockMode::NoKeyExclusive, false) => Status::ForNoKeyUpdate,
            (LockMode::NoKeyExclusive, true) => Status::NoKeyUpdate,
            (LockMode::Exclusive, false) => Status::ForUpdate,
            (LockMode::Exclusive, true) => Status::Update,
        }
    }

    /// `TUPLOCK_from_mxstatus`.
    fn of(s: Status) -> LockMode {
        match s {
            Status::ForKeyShare => LockMode::KeyShare,
            Status::ForShare => LockMode::Share,
            Status::ForNoKeyUpdate | Status::NoKeyUpdate => LockMode::NoKeyExclusive,
            Status::ForUpdate | Status::Update => LockMode::Exclusive,
        }
    }

    /// `DoLockModesConflict` of the modes' heavyweight locks (AccessShare,
    /// RowShare, Exclusive, AccessExclusive): key share conflicts only
    /// with exclusive, share also with no-key exclusive, which also
    /// conflicts with itself.
    fn conflicts(self, other: LockMode) -> bool {
        self as u8 + other as u8 >= 3
    }
}

/// `heap_acquire_tuplock`'s heavyweight tuple lock (`have_tuple_lock`),
/// taken before sleeping on a row's xmax so that later waiters queue
/// behind; released when dropped (`UnlockTupleTuplock`), unless the
/// transaction already held it (a GRANT's `SearchSysCacheLocked1`).
struct TupLock<'a> {
    x: &'a Transaction,
    rel: RelFileLocator,
    tid: Tid,
    mode: i32,
    held: bool,
    release: bool,
}

impl<'a> TupLock<'a> {
    fn new(x: &'a Transaction, rel: RelFileLocator, tid: Tid, mode: i32) -> Self {
        TupLock {
            x,
            rel,
            tid,
            mode,
            held: false,
            release: false,
        }
    }

    /// `tupleLockExtraInfo[mode].hwlock`.
    fn of(x: &'a Transaction, rel: RelFileLocator, tid: Tid, mode: LockMode) -> Self {
        use crate::lmgr::{ACCESS_EXCLUSIVE, ACCESS_SHARE, EXCLUSIVE, ROW_SHARE};
        let m = match mode {
            LockMode::KeyShare => ACCESS_SHARE,
            LockMode::Share => ROW_SHARE,
            LockMode::NoKeyExclusive => EXCLUSIVE,
            LockMode::Exclusive => ACCESS_EXCLUSIVE,
        };
        Self::new(x, rel, tid, m)
    }

    /// `heap_acquire_tuplock`: false if `policy` is Skip and it's taken;
    /// NOWAIT's error if Error.
    // matches src/backend/access/heap/heapam.c heap_acquire_tuplock
    fn acquire(&mut self, policy: WaitPolicy, relname: &str) -> Result<bool> {
        if self.held {
            return Ok(true);
        }
        let (x, r, t, m) = (self.x, self.rel, self.tid, self.mode);
        if !x.holds_tuple_lock(r.db, r.rel, t, m) {
            let wait = policy == WaitPolicy::Block;
            if x.tuple_lock(r.db, r.rel, t, m, wait)? == crate::lmgr::Got::No {
                if policy == WaitPolicy::Skip {
                    return Ok(false);
                }
                return Err(error!(
                    sqlstate::LOCK_NOT_AVAILABLE,
                    "could not obtain lock on row in relation \"%s\"", relname
                ));
            }
            self.release = true;
        }
        self.held = true;
        Ok(true)
    }
}

impl Drop for TupLock<'_> {
    fn drop(&mut self) {
        if self.release {
            let r = self.rel;
            self.x.tuple_unlock(r.db, r.rel, self.tid, self.mode);
        }
    }
}

/// `GetMultiXactIdHintBits`: the infomask and infomask2 xmax bits for
/// multixact `multi`.
pub(crate) fn multi_hint_bits(c: &Cluster, multi: MultiXactId) -> Result<(u16, u16)> {
    let (mut bits2, mut has_update, mut strongest) = (0, false, LockMode::KeyShare);
    for (_, s) in c.multi_members(multi)? {
        strongest = strongest.max(LockMode::of(s));
        if matches!(s, Status::ForUpdate | Status::Update) {
            bits2 |= HEAP_KEYS_UPDATED;
        }
        has_update |= s.is_update();
    }
    let mut bits = HEAP_XMAX_IS_MULTI
        | match strongest {
            LockMode::KeyShare => HEAP_XMAX_KEYSHR_LOCK,
            LockMode::Share => HEAP_XMAX_SHR_LOCK,
            _ => HEAP_XMAX_EXCL_LOCK,
        };
    if !has_update {
        bits |= HEAP_XMAX_LOCK_ONLY;
    }
    Ok((bits, bits2))
}

/// `compute_new_xmax_infomask`: the xmax and infomask bits for `add`
/// (this transaction's current xid) locking (`is_update` false) or
/// updating/deleting a tuple whose xmax is `xmax` with `infomask`/`infomask2`.
/// Lockers still running and a committed updater are kept, in a new
/// multixact; a lock `add` itself holds is merged by taking the stronger.
fn compute_new_xmax(
    x: &Transaction,
    xmax: TransactionId,
    mut infomask: u16,
    infomask2: u16,
    add: TransactionId,
    mut mode: LockMode,
    is_update: bool,
) -> Result<(TransactionId, u16, u16)> {
    let c = x.cluster();
    let with_multi = |multi: MultiXactId| -> Result<(TransactionId, u16, u16)> {
        let (m, m2) = multi_hint_bits(c, multi)?;
        Ok((multi, m, m2))
    };
    loop {
        if infomask & HEAP_XMAX_INVALID != 0 {
            let (mut m, mut m2) = (0, 0);
            if is_update {
                if mode == LockMode::Exclusive {
                    m2 |= HEAP_KEYS_UPDATED;
                }
            } else {
                m |= HEAP_XMAX_LOCK_ONLY
                    | match mode {
                        LockMode::KeyShare => HEAP_XMAX_KEYSHR_LOCK,
                        LockMode::Share => HEAP_XMAX_SHR_LOCK,
                        _ => HEAP_XMAX_EXCL_LOCK,
                    };
                if mode == LockMode::Exclusive {
                    m2 |= HEAP_KEYS_UPDATED;
                }
            }
            return Ok((add, m, m2));
        }
        let locked_only = heap::xmax_locked_only(infomask);
        let status = mode.status(is_update);
        if infomask & HEAP_XMAX_IS_MULTI != 0 {
            // All lockers gone and no committed updater: start afresh.
            if !c.multi_is_running(xmax)?
                && (locked_only || !c.xid_did_commit(heap::multi_update_xid(c, xmax)?)?)
            {
                infomask = infomask & !HEAP_XMAX_IS_MULTI | HEAP_XMAX_INVALID;
                continue;
            }
            return with_multi(c.multi_expand(xmax, add, status, x)?);
        }
        let old_update = if infomask2 & HEAP_KEYS_UPDATED != 0 {
            Status::Update
        } else {
            Status::NoKeyUpdate
        };
        if infomask & HEAP_XMAX_COMMITTED != 0 {
            // A committed updater stays the tuple's updater.
            return with_multi(c.multi_create(
                add,
                vec![(xmax, old_update), (add, status)],
                Some(x),
            )?);
        }
        if x.is_current(xmax) || c.xid_in_progress(xmax) {
            let old_status = if !locked_only {
                old_update
            } else {
                match infomask & HEAP_LOCK_MASK {
                    HEAP_XMAX_KEYSHR_LOCK => Status::ForKeyShare,
                    HEAP_XMAX_SHR_LOCK => Status::ForShare,
                    HEAP_XMAX_EXCL_LOCK if infomask2 & HEAP_KEYS_UPDATED != 0 => Status::ForUpdate,
                    HEAP_XMAX_EXCL_LOCK => Status::ForNoKeyUpdate,
                    _ => {
                        // "LOCK_ONLY found for Xid in progress"
                        infomask |= HEAP_XMAX_INVALID;
                        continue;
                    }
                }
            };
            if xmax == add {
                // Our own lock: keep the stronger of the two.
                mode = mode.max(LockMode::of(old_status));
                infomask |= HEAP_XMAX_INVALID;
                continue;
            }
            return with_multi(c.multi_create(
                add,
                vec![(xmax, old_status), (add, status)],
                Some(x),
            )?);
        }
        if !locked_only && c.xid_did_commit(xmax)? {
            return with_multi(c.multi_create(
                add,
                vec![(xmax, old_update), (add, status)],
                Some(x),
            )?);
        }
        // The locker or updater ended meanwhile (aborted, or only locked).
        infomask |= HEAP_XMAX_INVALID;
    }
}

/// `DoesMultiXactIdConflict`: whether a member of `multi` other than this
/// transaction holds a lock conflicting with `mode` (a live locker or an
/// updater that didn't abort).
fn multi_conflicts(x: &Transaction, multi: MultiXactId, mode: LockMode) -> Result<bool> {
    let c = x.cluster();
    for (xid, s) in c.multi_members(multi)? {
        if x.is_current(xid) || !LockMode::of(s).conflicts(mode) {
            continue;
        }
        let live = c.xid_in_progress(xid) || (s.is_update() && c.xid_did_commit(xid)?);
        if live {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `Do_MultiXactIdWait`: wait for each member of `multi` whose lock
/// conflicts with `mode` (other than this transaction); with `nowait`
/// return `None` instead if one is running. The members still running
/// after, this transaction's included.
fn multi_wait(
    x: &Transaction,
    multi: MultiXactId,
    mode: LockMode,
    w: &Wait,
    oper: Oper,
    tid: Tid,
    nowait: bool,
) -> Result<Option<usize>> {
    let c = x.cluster();
    let mut remain = 0;
    for (xid, s) in c.multi_members(multi)? {
        if x.is_current(xid) {
            remain += 1;
        } else if !LockMode::of(s).conflicts(mode) {
            remain += c.xid_in_progress(xid) as usize;
        } else if nowait {
            if c.xid_in_progress(xid) {
                return Ok(None);
            }
        } else {
            x.xact_wait(xid, w, oper, tid)?;
        }
    }
    Ok(Some(remain))
}

/// `xmax_infomask_changed` or a different xmax: someone else got to the
/// tuple while we waited.
fn xmax_changed(t: &HeapTuple, xwait: TransactionId, infomask: u16) -> bool {
    const INTERESTING: u16 = HEAP_XMAX_IS_MULTI | HEAP_XMAX_LOCK_ONLY | HEAP_LOCK_MASK;
    t.xmax != xwait || t.infomask & INTERESTING != infomask & INTERESTING
}

/// `HeapTupleHeaderIsOnlyLocked`: no xmax, a locker, or a multixact whose
/// updater aborted.
pub(crate) fn only_locked(x: &Transaction, t: &HeapTuple) -> Result<bool> {
    if t.infomask & (HEAP_XMAX_INVALID | HEAP_XMAX_LOCK_ONLY) != 0 || t.xmax == 0 {
        return Ok(true);
    }
    if t.infomask & HEAP_XMAX_IS_MULTI == 0 {
        return Ok(false);
    }
    let c = x.cluster();
    let u = heap::update_xid(t, c)?;
    Ok(!x.is_current(u) && !c.xid_in_progress(u) && !c.xid_did_commit(u)?)
}

/// The `TM_Updated`/`TM_Deleted` of a tuple a committed transaction
/// changed.
fn gone(c: &Cluster, t: &HeapTuple) -> Result<TmFailure> {
    let xmax = heap::header_update_xid(t, c)?;
    Ok(if t.ctid != t.tid {
        TmFailure::Updated { ctid: t.ctid, xmax }
    } else {
        TmFailure::Deleted { xmax }
    })
}

/// The tuple at `tid`, with the pool locked.
fn locked_tuple<'c>(
    c: &'c Cluster,
    rel: RelFileLocator,
    tid: Tid,
) -> Result<(PoolGuard<'c>, HeapTuple)> {
    let mut pool = c.buffers.write(&c.io);
    let p = pool.lock_page(&c.smgr, rel, Fork::Main, tid.0)?;
    let t = tuple_on(&p[..], tid)?;
    Ok((pool, t))
}

/// Set hint bits `bits` on tuple `t`, on its page `pool` holds, and in
/// `t` (`HeapTupleSetHintBits`).
fn hint_locked(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    t: &mut HeapTuple,
    bits: u16,
) -> Result<()> {
    let bits = heap::durable_hints(c, t, bits);
    if bits & !t.infomask != 0 {
        let hint = |p: &mut [u8; BLCKSZ]| heap::hint_tuple(p, t, bits);
        c.buffers
            .hint_held(pool, rel, Fork::Main, t.tid.0, true, hint)?;
        t.infomask |= bits;
    }
    Ok(())
}

/// `HeapTupleSatisfiesUpdate` of `t`, on its page `pool` holds, setting
/// its hint bits.
fn satisfies_update(
    pool: &mut Pool,
    rel: RelFileLocator,
    t: &mut HeapTuple,
    cid: CommandId,
    x: &Transaction,
) -> Result<Result<(), TmFailure>> {
    let mut hint = 0;
    let r = heap::satisfies_update(t, cid, x, &mut hint);
    hint_locked(pool, x.cluster(), rel, t, hint)?;
    r
}

/// `HeapTupleHeaderAdjustCmax`: the cmax to store in `t` for command
/// `cid`, a combo cid if this transaction also inserted it.
fn adjust_cmax(x: &Transaction, t: &HeapTuple, cid: CommandId) -> (CommandId, bool) {
    if t.infomask & HEAP_XMIN_COMMITTED == 0 && x.is_current(t.xmin) {
        (x.combo_cid(t.cmin(x), cid), true)
    } else {
        (cid, false)
    }
}

/// Store in `t` the xmax and infomask bits `xm` (from
/// `compute_new_xmax_infomask`), cmax `(cid, combo)` from [`adjust_cmax`]
/// and `ctid`, as a delete/update/lock leaves the old version.
fn set_xmax(
    t: &mut HeapTuple,
    (xmax, m, m2): (TransactionId, u16, u16),
    (cid, combo): (CommandId, bool),
    ctid: Tid,
) {
    t.infomask &= !(HEAP_XMAX_BITS | HEAP_MOVED | HEAP_COMBOCID);
    if combo {
        t.infomask |= HEAP_COMBOCID;
    }
    t.infomask |= m;
    t.infomask2 &= !(HEAP_KEYS_UPDATED | HEAP_HOT_UPDATED);
    t.infomask2 |= m2;
    t.xmax = xmax;
    t.cid = cid;
    t.ctid = ctid;
}

/// heap_delete's `l1` / heap_update's `l2` loop: the tuple at `tid` with
/// the pool locked, once nothing that conflicts with `mode` holds it,
/// waiting (with `w`) for transactions that do. The flag: lockers that
/// keep their lock, whose xmax an update's new version carries on.
fn lock_for_change<'c>(
    x: &'c Transaction,
    w: Option<&Wait>,
    rel: RelFileLocator,
    tid: Tid,
    oper: Oper,
    mode: LockMode,
) -> Result<Result<(PoolGuard<'c>, HeapTuple, bool), TmFailure>> {
    let c = x.cluster();
    let cid = x.command_id(true);
    x.set_oldest_member();
    // kept across a start over: we stay at the head of the line
    let mut tuplock = TupLock::of(x, rel, tid, mode);
    loop {
        let (mut pool, mut t) = locked_tuple(c, rel, tid)?;
        let xwait = match satisfies_update(&mut pool, rel, &mut t, cid, x)? {
            Ok(()) => return Ok(Ok((pool, t, false))),
            Err(TmFailure::BeingModified { xmax }) => xmax,
            Err(f) => return Ok(Err(f)),
        };
        let infomask = t.infomask;
        let being = Ok(Err(TmFailure::BeingModified { xmax: xwait }));
        // (checked_lockers, locker_remains, can_continue)
        let (checked, remains, go_on);
        if infomask & HEAP_XMAX_IS_MULTI != 0 {
            let (mut ch, mut rem) = (false, false);
            if multi_conflicts(x, xwait, mode)? {
                let Some(w) = w else { return being };
                drop(pool);
                let member = (c.multi_members(xwait)?.iter()).any(|m| x.is_current(m.0));
                if !member {
                    tuplock.acquire(WaitPolicy::Block, w.rel)?;
                }
                let left = multi_wait(x, xwait, mode, w, oper, tid, false)?;
                (ch, rem) = (true, left != Some(0));
                (pool, t) = locked_tuple(c, rel, tid)?;
                if xmax_changed(&t, xwait, infomask) {
                    continue;
                }
            }
            let upd = if heap::xmax_locked_only(t.infomask) {
                0
            } else {
                heap::update_xid(&t, c)?
            };
            (checked, remains) = (ch, rem);
            go_on = upd == 0 || !c.xid_did_commit(upd)?;
        } else if x.is_current(xwait)
            || (infomask & HEAP_LOCK_MASK == HEAP_XMAX_KEYSHR_LOCK && mode != LockMode::Exclusive)
        {
            // Only we hold it, or a key-share locker an update leaving
            // the key alone doesn't conflict with: go ahead, keeping the
            // lock (compute_new_xmax_infomask).
            (checked, remains, go_on) = (true, true, true);
        } else {
            let Some(w) = w else { return being };
            drop(pool);
            tuplock.acquire(WaitPolicy::Block, w.rel)?;
            x.xact_wait(xwait, w, oper, tid)?;
            (pool, t) = locked_tuple(c, rel, tid)?;
            if xmax_changed(&t, xwait, infomask) {
                continue;
            }
            // UpdateXmaxHintBits: a locker that's gone, or an aborted
            // updater.
            (checked, remains) = (true, false);
            go_on = heap::xmax_locked_only(t.infomask) || !c.xid_did_commit(xwait)?;
            if t.infomask & (HEAP_XMAX_COMMITTED | HEAP_XMAX_INVALID) == 0 {
                let bits = if go_on {
                    HEAP_XMAX_INVALID
                } else {
                    HEAP_XMAX_COMMITTED
                };
                hint_locked(&mut pool, c, rel, &mut t, bits)?;
            }
        }
        if !go_on {
            return Ok(Err(gone(c, &t)?));
        }
        return Ok(Ok((pool, t, !(checked && !remains))));
    }
}

/// `heap_delete`. `Ok(Err(_))` when someone (maybe this transaction)
/// already deleted or updated the row; nothing changed then.
pub fn delete(x: &Transaction, rel: RelFileLocator, tid: Tid) -> Result<Result<(), TmFailure>> {
    delete_wait(x, None, rel, tid, false, None)
}

/// [`delete`], waiting with `w` for a transaction changing or locking the
/// row. `changing_part`: an UPDATE moving the row to another partition
/// (the ctid says so, `HeapTupleHeaderSetMovedPartitions`). `desc`: the
/// table's layout if it may have TOASTed columns (`heap_toast_delete`:
/// the row's out-of-line values go with it).
pub fn delete_wait(
    x: &Transaction,
    w: Option<&Wait>,
    rel: RelFileLocator,
    tid: Tid,
    changing_part: bool,
    desc: Option<&[Attr]>,
) -> Result<Result<(), TmFailure>> {
    let xid = x.xid()?;
    let cid = x.command_id(true);
    let c = x.cluster();
    let mode = LockMode::Exclusive;
    let (mut pool, mut t, _) = match lock_for_change(x, w, rel, tid, Oper::Delete, mode)? {
        Ok(v) => v,
        Err(f) => return Ok(Err(f)),
    };
    crate::predicate::check_conflict_in(x, &rel, Some(tid), Some(tid.0))?;
    let ctid = if changing_part { MOVED_PARTITIONS } else { tid };
    let logical = logical(x, rel);
    let old_key = match logical {
        Some(false) => replica_identity(x, rel, desc, &t, None)?,
        _ => None,
    };
    let xm = compute_new_xmax(x, t.xmax, t.infomask, t.infomask2, xid, mode, true)?;
    let cmax = adjust_cmax(x, &t, cid);
    set_xmax(&mut t, xm, cmax, ctid);
    if logical == Some(true) {
        log_new_cid(&mut pool, x, rel, &t)?;
    }
    let p = pool.held_mut(&c.smgr, rel, Fork::Main, tid.0)?;
    store_header(&mut p[..], &t);
    page::set_prunable(&mut p[..], xid);
    let (cleared, vm) = clear_all_visible(&mut pool, c, rel, tid.0)?;
    // XLH_DELETE_ALL_VISIBLE_CLEARED, XLH_DELETE_IS_PARTITION_MOVE
    let mut flags = cleared as u8 | (changing_part as u8) << 4;
    if x.no_logical(rel) {
        flags |= XLH_DELETE_NO_LOGICAL;
    }
    match &old_key {
        Some((_, true)) => flags |= XLH_DELETE_CONTAINS_OLD_TUPLE,
        Some((_, false)) => flags |= XLH_DELETE_CONTAINS_OLD_KEY,
        None => {}
    }
    let mut r = Record::new(xlog::RM_HEAP_ID, XLOG_HEAP_DELETE, xid);
    // xl_heap_delete: xmax, offnum, infobits_set, flags
    (r.main)
        .u32(t.xmax)
        .u16(tid.1)
        .u8(infobits(t.infomask, t.infomask2))
        .u8(flags);
    if let Some((k, _)) = &old_key {
        r.main.extend_from_slice(k);
    }
    r.block(0, rel, Fork::Main, tid.0, xlog::REGBUF_STANDARD);
    if let Some(vm) = vm {
        r.block(1, rel, Fork::Vm, vm, 0);
    }
    c.buffers.log(&mut pool, &r)?;
    drop(pool);
    if let Some(desc) = desc
        && let Some(t) = read_tuple(c, rel, tid)?
        && t.infomask & HEAP_HASEXTERNAL != 0
    {
        crate::toast::delete_values(x, rel, &crate::toast::external_pointers(&t, desc)?, false)?;
    }
    Ok(Ok(()))
}

/// `heap_lock_tuple` with `LockRows`' flags (minus `follow_updates`'s
/// locking of newer versions): lock the tuple at `tid` in `mode` for this
/// transaction, waiting (`policy` Block) for conflicting holders, skipping
/// the row (`TmFailure::WouldBlock`) or failing (NOWAIT). `Updated` /
/// `Deleted` when a committed transaction changed it; `SelfModified` when
/// this one did, in this command or a later one. `cid` is the executor's
/// `es_output_cid` (a cursor's is its DECLARE's).
pub fn lock_tuple(
    x: &Transaction,
    w: &Wait,
    policy: WaitPolicy,
    rel: RelFileLocator,
    tid: Tid,
    mode: LockMode,
    cid: CommandId,
) -> Result<Result<(), TmFailure>> {
    let c = x.cluster();
    x.command_id(true);
    x.set_oldest_member();
    let mut first = true;
    let mut tuplock = TupLock::of(x, rel, tid, mode);
    let mut skip_tuple_lock = false;
    let would_block = || {
        error!(
            sqlstate::LOCK_NOT_AVAILABLE,
            "could not obtain lock on row in relation \"%s\"", w.rel
        )
    };
    'l3: loop {
        let (mut pool, mut t) = locked_tuple(c, rel, tid)?;
        let f = match satisfies_update(&mut pool, rel, &mut t, cid, x)? {
            Ok(()) => None,
            Err(f @ TmFailure::SelfModified { .. }) => return Ok(Err(f)),
            Err(f) => Some(f),
        };
        if let Some(f) = f {
            let (xwait, m, m2) = (t.xmax, t.infomask, t.infomask2);
            let multi = m & HEAP_XMAX_IS_MULTI != 0;
            let locked_only = heap::xmax_locked_only(m);
            let lock = m & HEAP_LOCK_MASK;
            // A lock of ours at least as strong: nothing to do.
            if std::mem::take(&mut first) {
                if multi {
                    for (xid, s) in c.multi_members(xwait)? {
                        if x.is_current(xid) && LockMode::of(s) >= mode {
                            return Ok(Ok(()));
                        }
                        // promoting a weaker lock of ours: no tuple lock
                        // (a locker holding it may wait for us)
                        skip_tuple_lock |= x.is_current(xid);
                    }
                } else if x.is_current(xwait) {
                    let held = match mode {
                        LockMode::KeyShare => true,
                        LockMode::Share => {
                            lock == HEAP_XMAX_SHR_LOCK || lock == HEAP_XMAX_EXCL_LOCK
                        }
                        LockMode::NoKeyExclusive => lock == HEAP_XMAX_EXCL_LOCK,
                        LockMode::Exclusive => {
                            lock == HEAP_XMAX_EXCL_LOCK && m2 & HEAP_KEYS_UPDATED != 0
                        }
                    };
                    if held {
                        return Ok(Ok(()));
                    }
                }
            }
            // An update that leaves the key alone: lock the newer
            // versions too (heap_lock_updated_tuple), then this one.
            if mode == LockMode::KeyShare
                && m2 & HEAP_KEYS_UPDATED == 0
                && !locked_only
                && t.ctid != tid
                && !(!multi && x.is_current(xwait))
            {
                let (ctid, upd) = (t.ctid, heap::header_update_xid(&t, c)?);
                drop(pool);
                if let Err(f) = lock_updated(x, w, rel, ctid, upd, mode)? {
                    let (_, t) = locked_tuple(c, rel, tid)?;
                    return Ok(Err(match f {
                        TmFailure::Updated { .. } | TmFailure::Deleted { .. } => gone(c, &t)?,
                        f => f,
                    }));
                }
                (pool, t) = locked_tuple(c, rel, tid)?;
                if xmax_changed(&t, xwait, m) {
                    continue 'l3;
                }
            }
            let require_sleep = match mode {
                LockMode::KeyShare => m2 & HEAP_KEYS_UPDATED != 0,
                LockMode::Share => !locked_only || lock == HEAP_XMAX_EXCL_LOCK,
                LockMode::NoKeyExclusive if multi => multi_conflicts(x, xwait, mode)?,
                LockMode::NoKeyExclusive => lock != HEAP_XMAX_KEYSHR_LOCK,
                LockMode::Exclusive => true,
            } && (multi || !x.is_current(xwait));
            if require_sleep {
                if matches!(f, TmFailure::Updated { .. } | TmFailure::Deleted { .. }) {
                    return Ok(Err(f));
                }
                // heap_lock_tuple: after the wait, an update chain is followed
                // (even when the updater aborted)
                let follow = (!locked_only && t.ctid != tid)
                    .then(|| Ok::<_, errors::PgError>((t.ctid, heap::header_update_xid(&t, c)?)))
                    .transpose()?;
                drop(pool);
                if !skip_tuple_lock && !tuplock.acquire(policy, w.rel)? {
                    return Ok(Err(TmFailure::WouldBlock));
                }
                if multi {
                    let nowait = policy != WaitPolicy::Block;
                    if multi_wait(x, xwait, mode, w, Oper::Lock, tid, nowait)?.is_none() {
                        match policy {
                            WaitPolicy::Skip => return Ok(Err(TmFailure::WouldBlock)),
                            _ => return Err(would_block()),
                        }
                    }
                } else if c.xid_in_progress(xwait) {
                    match policy {
                        WaitPolicy::Block => x.xact_wait(xwait, w, Oper::Lock, tid)?,
                        WaitPolicy::Skip => return Ok(Err(TmFailure::WouldBlock)),
                        WaitPolicy::Error => return Err(would_block()),
                    }
                }
                if let Some((ctid, upd)) = follow
                    && let Err(f) = lock_updated(x, w, rel, ctid, upd, mode)?
                {
                    let (_, t) = locked_tuple(c, rel, tid)?;
                    return Ok(Err(match f {
                        TmFailure::Updated { .. } | TmFailure::Deleted { .. } => gone(c, &t)?,
                        f => f,
                    }));
                }
                (pool, t) = locked_tuple(c, rel, tid)?;
                if xmax_changed(&t, xwait, m) {
                    continue 'l3;
                }
                // Lockable if the updater aborted or it was only locked
                // (UpdateXmaxHintBits for a plain xmax).
                let ok = t.infomask & HEAP_XMAX_INVALID != 0
                    || heap::xmax_locked_only(t.infomask)
                    || only_locked(x, &t)?
                    || (!multi && !c.xid_did_commit(xwait)?);
                if !ok {
                    return Ok(Err(gone(c, &t)?));
                }
            }
        }
        set_lock(x, pool, t, rel, mode)?;
        return Ok(Ok(()));
    }
}

/// `heap_lock_tuple`'s locking of tuple `t` (at its tid, `pool` locked)
/// in `mode`, conflicts settled.
fn set_lock(
    x: &Transaction,
    mut pool: PoolGuard<'_>,
    mut t: HeapTuple,
    rel: RelFileLocator,
    mode: LockMode,
) -> Result<()> {
    let c = x.cluster();
    let tid = t.tid;
    let xid = x.xid()?;
    let (xmax, nm, nm2) = compute_new_xmax(x, t.xmax, t.infomask, t.infomask2, xid, mode, false)?;
    t.infomask = t.infomask & !HEAP_XMAX_BITS | nm;
    t.infomask2 = t.infomask2 & !HEAP_KEYS_UPDATED | nm2;
    if heap::xmax_locked_only(nm) {
        t.infomask2 &= !HEAP_HOT_UPDATED;
        t.ctid = tid;
    }
    t.xmax = xmax;
    log_lock(&mut pool, c, rel, &t, xid)
}

/// Store the locked header of `t` on its page, clear the page's
/// all-frozen bit and write `XLOG_HEAP_LOCK` (heap_lock_tuple, and
/// heap_update before it lets the old page go).
fn log_lock(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    t: &HeapTuple,
    xid: TransactionId,
) -> Result<()> {
    let tid = t.tid;
    let p = pool.held_mut(&c.smgr, rel, Fork::Main, tid.0)?;
    store_header(&mut p[..], t);
    let all_visible = page::header(&p[..]).flags & PD_ALL_VISIBLE != 0;
    let vm = if all_visible {
        vm_clear(pool, c, rel, tid.0, 2)?
    } else {
        None
    };
    let mut r = Record::new(xlog::RM_HEAP_ID, XLOG_HEAP_LOCK, xid);
    r.block(0, rel, Fork::Main, tid.0, xlog::REGBUF_STANDARD);
    // xl_heap_lock: xmax, offnum, infobits_set, flags
    // (XLH_LOCK_ALL_FROZEN_CLEARED)
    (r.main)
        .u32(t.xmax)
        .u16(tid.1)
        .u8(infobits(t.infomask, t.infomask2))
        .u8(vm.is_some() as u8);
    if let Some(vm) = vm {
        r.block(1, rel, Fork::Vm, vm, 0);
    }
    c.buffers.log(pool, &r)?;
    Ok(())
}

/// `heap_lock_updated_tuple_rec`: lock the newer versions of a row in
/// `mode` too, from `tid` on (made by `prior`), so that a later delete
/// of one waits for us; waits for a running transaction whose change
/// conflicts. `Updated`/`Deleted` when a committed one did.
// ponytail: waits report "while locking tuple" (stock XLTW_LockUpdated)
fn lock_updated(
    x: &Transaction,
    w: &Wait,
    rel: RelFileLocator,
    mut tid: Tid,
    mut prior: TransactionId,
    mode: LockMode,
) -> Result<Result<(), TmFailure>> {
    crate::injection_point!(x, "heap_lock_updated_tuple")?;
    let c = x.cluster();
    'next: loop {
        if read_tuple(c, rel, tid)?.is_none() {
            return Ok(Ok(()));
        }
        let (pool, t) = locked_tuple(c, rel, tid)?;
        let aborted = |xid| -> Result<bool> {
            Ok(!x.is_current(xid) && !c.xid_in_progress(xid) && !c.xid_did_commit(xid)?)
        };
        if t.xmin != prior || aborted(t.xmin)? {
            return Ok(Ok(()));
        }
        let (m, m2) = (t.infomask, t.infomask2);
        let mut mine = false;
        if m & HEAP_XMAX_INVALID == 0 {
            let members = if m & HEAP_XMAX_IS_MULTI != 0 {
                c.multi_members(t.xmax)?
            } else {
                let lock = m & HEAP_LOCK_MASK;
                let s = match (heap::xmax_locked_only(m), m2 & HEAP_KEYS_UPDATED != 0) {
                    (true, _) if lock == HEAP_XMAX_KEYSHR_LOCK => Status::ForKeyShare,
                    (true, _) if lock == HEAP_XMAX_SHR_LOCK => Status::ForShare,
                    (true, true) => Status::ForUpdate,
                    (true, false) => Status::ForNoKeyUpdate,
                    (false, true) => Status::Update,
                    (false, false) => Status::NoKeyUpdate,
                };
                vec![(t.xmax, s)]
            };
            // test_lockmode_for_conflict
            for (xid, s) in members {
                if x.is_current(xid) {
                    mine = true;
                    break;
                }
                if !LockMode::of(s).conflicts(mode) {
                    continue;
                }
                if c.xid_in_progress(xid) {
                    drop(pool);
                    x.xact_wait(xid, w, Oper::Lock, tid)?;
                    continue 'next;
                }
                if s.is_update() && c.xid_did_commit(xid)? {
                    return Ok(Err(gone(c, &t)?));
                }
            }
        }
        let end = m & HEAP_XMAX_INVALID != 0
            || t.ctid == MOVED_PARTITIONS
            || t.ctid == tid
            || heap::xmax_locked_only(m)
            || only_locked(x, &t)?;
        let (ctid, upd) = (t.ctid, heap::header_update_xid(&t, c)?);
        if mine {
            drop(pool);
        } else {
            set_lock(x, pool, t, rel, mode)?;
        }
        if end {
            return Ok(Ok(()));
        }
        (tid, prior) = (ctid, upd);
    }
}

/// `MovedPartitionsBlockNumber`, `MovedPartitionsOffsetNumber`: the ctid of
/// a row an UPDATE moved to another partition (itemptr.h).
pub const MOVED_PARTITIONS: Tid = (u32::MAX, 0xfffd);

/// [`lock_tuple`] with `TUPLE_LOCK_FLAG_FIND_LAST_VERSION`: a row a
/// committed transaction updated is followed along its update chain and
/// the newest version locked (heapam_handler.c `heapam_tuple_lock`). The
/// locked version's tid.
#[allow(clippy::too_many_arguments)]
pub fn lock_latest(
    x: &Transaction,
    w: &Wait,
    policy: WaitPolicy,
    rel: RelFileLocator,
    mut tid: Tid,
    mode: LockMode,
    cid: CommandId,
) -> Result<Result<Tid, TmFailure>> {
    let c = x.cluster();
    loop {
        let (ctid, prior) = match lock_tuple(x, w, policy, rel, tid, mode, cid)? {
            Ok(()) => return Ok(Ok(tid)),
            Err(TmFailure::Updated { ctid, xmax }) if ctid != tid => (ctid, xmax),
            Err(f) => return Ok(Err(f)),
        };
        if ctid == MOVED_PARTITIONS {
            return Err(error!(
                sqlstate::T_R_SERIALIZATION_FAILURE,
                "tuple to be locked was already moved to another partition due to concurrent update"
            ));
        }
        // The next version must be the updater's (else the slot was
        // reused: the row's newest version was deleted and pruned).
        let Some(t) = read_tuple(c, rel, ctid)? else {
            return Ok(Err(TmFailure::Deleted { xmax: prior }));
        };
        if t.xmin != prior {
            return Ok(Err(TmFailure::Deleted { xmax: prior }));
        }
        if x.is_current(prior) && t.cmin(x) >= cid {
            return Ok(Err(TmFailure::SelfModified { cmax: t.cmin(x) }));
        }
        tid = ctid;
    }
}

/// `heap_update` (never HOT): write the new version, on the same page if
/// it fits, and chain the old one to it. Returns the new version's tid.
/// Assumes no key columns change, so like stock for such an update it
/// takes `LockTupleNoKeyExclusive` and leaves `HEAP_KEYS_UPDATED` clear.
pub fn update(
    x: &Transaction,
    rel: RelFileLocator,
    tid: Tid,
    desc: &[Attr],
    values: &[Option<Datum>],
) -> Result<Result<Tid, TmFailure>> {
    update_wait(x, None, rel, tid, desc, values, false, false)
}

/// [`update_wait`] as `simple_heap_update` does it (catalog rows):
/// waiting for a transaction changing or locking the row, under the
/// session's `lock_timeout`; `relname` names the relation in errors.
#[allow(clippy::too_many_arguments)]
pub fn update_waiting(
    x: &Transaction,
    rel: RelFileLocator,
    relname: &str,
    tid: Tid,
    desc: &[Attr],
    values: &[Option<Datum>],
    keys_updated: bool,
    hot_ok: bool,
) -> Result<Result<Tid, TmFailure>> {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let w = Wait {
        cancel: &cancel,
        lock_timeout: x.lock_wait.borrow().lock_timeout,
        rel: relname,
    };
    update_wait(x, Some(&w), rel, tid, desc, values, keys_updated, hot_ok)
}

/// [`update`], waiting with `w` for a transaction changing or locking the
/// row. `keys_updated`: a column of a unique index usable by a foreign
/// key changes (`key_intact` false), so the update takes
/// `LockTupleExclusive` and conflicts with FOR KEY SHARE. `hot_ok`: no
/// column of an index (other than summarizing ones) changes, so a new
/// version on the same page is heap-only (a HOT update: the new tid is on
/// the old one's page, and needs no entries in those indexes).
#[allow(clippy::too_many_arguments)]
pub fn update_wait(
    x: &Transaction,
    w: Option<&Wait>,
    rel: RelFileLocator,
    tid: Tid,
    desc: &[Attr],
    values: &[Option<Datum>],
    keys_updated: bool,
    hot_ok: bool,
) -> Result<Result<Tid, TmFailure>> {
    let xid = x.xid()?;
    let cid = x.command_id(true);
    let c = x.cluster();
    let vals = disk_values(x, rel, desc, values)?;
    let kept = crate::toast::kept_compressed(desc, &vals, false)?;
    let raw = heap::form_tuple_raw(desc, &vals, &kept)?;
    let new_external =
        (values.iter()).any(|v| matches!(v, Some(Datum::Toasted(t)) if t.chunk_id.is_some()));
    let mode = if keys_updated {
        LockMode::Exclusive
    } else {
        LockMode::NoKeyExclusive
    };
    crate::injection_point!(x, "heap_update-before-pin")?;
    let (mut pool, mut old, carry) = match lock_for_change(x, w, rel, tid, Oper::Update, mode)? {
        Ok(v) => v,
        Err(f) => return Ok(Err(f)),
    };
    crate::predicate::check_conflict_in(x, &rel, Some(tid), Some(tid.0))?;
    let xm_old = compute_new_xmax(x, old.xmax, old.infomask, old.infomask2, xid, mode, true)?;
    // The new version keeps the old one's surviving (key-share)
    // lockers. ponytail: a finished locker whose xmax stock would
    // have hinted invalid while checking isn't carried on.
    let carried = if carry && old.infomask & HEAP_XMAX_INVALID == 0 {
        Some(if old.infomask & HEAP_XMAX_IS_MULTI != 0 {
            multi_hint_bits(c, old.xmax)?
        } else {
            (HEAP_XMAX_KEYSHR_LOCK | HEAP_XMAX_LOCK_ONLY, 0)
        })
    } else {
        None
    };
    let cmax = adjust_cmax(x, &old, cid);
    let logical = logical(x, rel);
    let old_key = match logical {
        Some(false) => replica_identity(x, rel, Some(desc), &old, Some(&vals))?,
        _ => None,
    };
    let need_toast = old.infomask & HEAP_HASEXTERNAL != 0
        || new_external
        || raw.len() > crate::toast::TOAST_TUPLE_THRESHOLD;
    let pagefree = page::heap_free_space(pool.lock_page(&c.smgr, rel, Fork::Main, tid.0)?);
    let (raw, relocked) = if need_toast || raw.len().next_multiple_of(8) > pagefree {
        // The old page is let go while the tuple is TOASTed and/or a
        // page found for the new version: mark the old version locked
        // meanwhile, logged (an aborted xmax if we crash before the
        // update), so no one else updates it.
        let xm_lock = compute_new_xmax(x, old.xmax, old.infomask, old.infomask2, xid, mode, false)?;
        let mut locked = old.clone();
        set_xmax(&mut locked, xm_lock, cmax, tid);
        log_lock(&mut pool, c, rel, &locked, xid)?;
        drop(pool);
        let reuse = crate::toast::unchanged_externals(&old, desc, values)?;
        let t = if raw.len() > crate::toast::TOAST_TUPLE_THRESHOLD
            || reuse.iter().any(Option::is_some)
        {
            crate::toast::toast_tuple(x, rel, desc, &vals, kept, false, &reuse)?
        } else {
            raw
        };
        // toast_tuple_cleanup: the old version's out-of-line values the
        // new one doesn't share are dead with it
        let mut ptrs = if old.infomask & HEAP_HASEXTERNAL != 0 {
            crate::toast::external_pointers(&old, desc)?
        } else {
            Vec::new()
        };
        ptrs.retain(|p| !reuse.contains(&Some(*p)));
        crate::toast::delete_values(x, rel, &ptrs, false)?;
        pool = c.buffers.write(&c.io);
        (t, true)
    } else {
        (raw, false)
    };
    let mut newtup = finish_tuple(raw, (xid, cid), HEAP_UPDATED)?;
    let new_xmax = match carried {
        Some((m, m2)) => {
            newtup[4..8].copy_from_slice(&old.xmax.to_le_bytes());
            let im = u16::from_le_bytes([newtup[20], newtup[21]]) & !HEAP_XMAX_INVALID | m;
            newtup[20..22].copy_from_slice(&im.to_le_bytes());
            let im2 = u16::from_le_bytes([newtup[18], newtup[19]]) | m2;
            newtup[18..20].copy_from_slice(&im2.to_le_bytes());
            old.xmax
        }
        None => 0,
    };
    let set_im2 = |t: &mut [u8], on: bool, bit: u16| {
        let im2 = u16::from_le_bytes([t[18], t[19]]);
        let im2 = if on { im2 | bit } else { im2 & !bit };
        t[18..20].copy_from_slice(&im2.to_le_bytes());
    };
    set_im2(&mut newtup, hot_ok, heap::HEAP_ONLY_TUPLE);
    // (the map bits of both pages are cleared below, map pages in
    // block order)
    let mut same = None;
    if newtup.len().next_multiple_of(8) <= pagefree {
        // (re)locks the old page, rechecking its free space
        same = put(&mut pool, c, rel, tid.0, &newtup, xid, false)?;
        if same.is_none() {
            assert!(relocked, "free space was checked");
            c.buffers.unlock(&mut pool, rel, Fork::Main, tid.0)?;
        }
    }
    set_im2(&mut newtup, hot_ok && same.is_some(), heap::HEAP_ONLY_TUPLE);
    let mut new_at = match same {
        Some(t) => t,
        None => put_anywhere(
            &mut pool,
            x,
            rel,
            &newtup,
            xid,
            x.target_page_free_space(rel),
            None,
            1,
            Some(tid.0),
            false,
            false,
        )?,
    };
    let new_tid = new_at.tid;
    if hot_ok && same.is_none() && new_tid.0 == tid.0 {
        // the old page took it after all (space freed while it was let
        // go): heap-only, as stock decides HOT once both pages are locked
        set_im2(&mut newtup, true, heap::HEAP_ONLY_TUPLE);
        let p = pool.held_mut(&c.smgr, rel, Fork::Main, tid.0)?;
        let at = page::item_id(&p[..], new_tid.1).off as usize;
        p[at + 18..at + 20].copy_from_slice(&newtup[18..20]);
    }
    let vm_page = |b: u32| b / crate::vacuumlazy::VM_PER_PAGE;
    // (on the old page, the new version clears its bits as the old: stock
    // clear_all_visible_new only for another page)
    let (other_page, new_first) = (new_tid.0 != tid.0, vm_page(new_tid.0) <= vm_page(tid.0));
    if other_page && new_first {
        (new_at.cleared, new_at.vm) = clear_all_visible(&mut pool, c, rel, new_tid.0)?;
    }
    set_xmax(&mut old, xm_old, cmax, new_tid);
    if hot_ok && new_tid.0 == tid.0 {
        old.infomask2 |= HEAP_HOT_UPDATED;
    }
    let p = pool.held_mut(&c.smgr, rel, Fork::Main, tid.0)?;
    store_header(&mut p[..], &old);
    if new_tid.0 != tid.0 {
        // PageSetFull: the old page could use pruning
        let f = page::header(&p[..]).flags;
        page::set_flags(&mut p[..], f | page::PD_PAGE_FULL);
    }
    page::set_prunable(&mut p[..], xid);
    let (old_cleared, old_vm) = clear_all_visible(&mut pool, c, rel, tid.0)?;
    if other_page && !new_first {
        (new_at.cleared, new_at.vm) = clear_all_visible(&mut pool, c, rel, new_tid.0)?;
    }
    let cleared = (old_cleared, old_vm);
    if logical == Some(true) {
        log_new_cid(&mut pool, x, rel, &old)?;
        let mut h = HeapTuple::parse(newtup.clone(), new_tid, 0)?;
        if new_xmax == 0 {
            h.infomask |= HEAP_XMAX_INVALID;
        }
        log_new_cid(&mut pool, x, rel, &h)?;
    }
    log_update(
        &mut pool,
        c,
        rel,
        &old,
        new_at,
        cleared,
        (&newtup, new_xmax),
        xid,
        logical.map(|catalog| (!catalog, old_key)),
    )?;
    Ok(Ok(new_tid))
}

/// `log_heap_update`: the new version `newtup` at `new`, the
/// old one `old` (its header as now stored) whose page's all-visible
/// clearing is `old_cleared`.
#[allow(clippy::too_many_arguments)]
fn log_update(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    old: &HeapTuple,
    new: Placed,
    (old_cleared, old_vm): (bool, Option<u32>),
    (newtup, new_xmax): (&[u8], TransactionId),
    xid: TransactionId,
    logical: Option<(bool, Option<OldKey>)>,
) -> Result<()> {
    let same = new.tid.0 == old.tid.0;
    let hoff = newtup[22] as usize;
    // logical decoding: the whole new tuple, and the old key
    let (need_tuple_data, old_key) = logical.unwrap_or((false, None));
    // A common prefix and suffix of the data is left out when the new
    // version stays on the page and that page gets no image, as far as
    // the backend's `RedoRecPtr` copy says (XLogCheckBufferNeedsBackup:
    // stale after a checkpoint until its next insert; an image taken
    // anyway makes the data unused).
    let (mut prefix, mut suffix) = (0, 0);
    if same && !need_tuple_data {
        let redo = match c.io.redo.load(std::sync::atomic::Ordering::Relaxed) {
            0 => c.buffers.with_wal(true, |w, _| Ok(w.redo))?,
            r => r,
        };
        let p = pool.lock_page(&c.smgr, rel, Fork::Main, new.tid.0)?;
        if xlog::page_lsn(&p[..]) > redo {
            let o = &old.data[old.hoff as usize..];
            let n = &newtup[hoff..];
            let min = o.len().min(n.len());
            prefix = (0..min).take_while(|&i| o[i] == n[i]).count();
            if prefix < 3 {
                prefix = 0;
            }
            suffix = (0..min - prefix)
                .take_while(|&i| o[o.len() - i - 1] == n[n.len() - i - 1])
                .count();
            if suffix < 3 {
                suffix = 0;
            }
        }
    }
    let hot = u16::from_le_bytes([newtup[18], newtup[19]]) & heap::HEAP_ONLY_TUPLE != 0;
    let mut info = if hot {
        XLOG_HEAP_HOT_UPDATE
    } else {
        XLOG_HEAP_UPDATE
    };
    let mut flags = xlog::REGBUF_STANDARD;
    if only_tuple(pool, c, rel, new.tid)? {
        info |= XLOG_HEAP_INIT_PAGE;
        flags |= xlog::REGBUF_WILL_INIT;
    }
    let mut r = Record::new(xlog::RM_HEAP_ID, info, xid);
    // XLH_UPDATE_OLD_ALL_VISIBLE_CLEARED, _NEW_, PREFIX_FROM_OLD, SUFFIX_FROM_OLD
    let mut xlflags = old_cleared as u8
        | (new.cleared as u8) << 1
        | ((prefix > 0) as u8) << 5
        | ((suffix > 0) as u8) << 6;
    if need_tuple_data {
        xlflags |= XLH_UPDATE_CONTAINS_NEW_TUPLE;
        flags |= xlog::REGBUF_KEEP_DATA;
        match &old_key {
            Some((_, true)) => xlflags |= XLH_UPDATE_CONTAINS_OLD_TUPLE,
            Some((_, false)) => xlflags |= XLH_UPDATE_CONTAINS_OLD_KEY,
            None => {}
        }
    }
    let d = r.block(0, rel, Fork::Main, new.tid.0, flags);
    if prefix > 0 {
        d.u16(prefix as u16);
    }
    if suffix > 0 {
        d.u16(suffix as u16);
    }
    // xl_heap_header, bitmap [+ padding], data less prefix and suffix
    d.extend_from_slice(&newtup[18..hoff]);
    d.extend_from_slice(&newtup[hoff + prefix..newtup.len() - suffix]);
    if !same {
        r.block(1, rel, Fork::Main, old.tid.0, xlog::REGBUF_STANDARD);
    }
    // xl_heap_update: old_xmax, old_offnum, old_infobits_set, flags,
    // new_xmax, new_offnum
    (r.main)
        .u32(old.xmax)
        .u16(old.tid.1)
        .u8(infobits(old.infomask, old.infomask2))
        .u8(xlflags)
        .u32(new_xmax)
        .u16(new.tid.1);
    if let Some((k, _)) = &old_key {
        r.main.extend_from_slice(k);
    }
    // Both heap pages' bits on one map page: registered once, as the new.
    let old_vm = old_vm.filter(|&o| new.vm != Some(o));
    if let Some(n) = new.vm {
        r.block(2, rel, Fork::Vm, n, 0);
    }
    if let Some(o) = old_vm {
        r.block(3, rel, Fork::Vm, o, 0);
    }
    c.buffers.log(pool, &r).map(drop)
}

/// How [`inplace_update`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inplace {
    Done,
    /// The new data's length differs: the caller updates instead.
    LengthDiffers,
    /// A concurrent transaction changed or locked the tuple and we waited
    /// for it, or a newer version is there: look the row up again.
    Retry,
}

/// `heap_inplace_update_and_unlock` (heapam.c): overwrite the data of the
/// tuple at `tid` of relation `relname` with `values` (no new version, not
/// undone by an abort), as VACUUM and index builds write pg_class counts.
/// First `heap_inplace_lock`'s check, under the tuple's
/// `InplaceUpdateTupleLock` (ExclusiveLock; a GRANT holds it while it
/// updates the row): a running transaction that updated the tuple or
/// locked it more strongly than FOR KEY SHARE is waited for (its new
/// version would lose our change).
pub fn inplace_update(
    x: &Transaction,
    rel: RelFileLocator,
    relname: &str,
    tid: Tid,
    desc: &[Attr],
    values: &[Option<Datum>],
) -> Result<Inplace> {
    let values = &*crate::dbenc::to_disk(
        || crate::dbenc::of(x.cluster(), rel.db),
        Some(x.cluster()),
        &crate::dbenc::types(x.cluster(), rel.db),
        desc,
        values,
    )?;
    let new = heap::form_tuple(desc, values)?;
    let hoff = new[22] as usize;
    let c = x.cluster();
    let mut tuplock = TupLock::new(x, rel, tid, crate::lmgr::EXCLUSIVE);
    tuplock.acquire(WaitPolicy::Block, relname)?;
    let mut pool = c.buffers.write(&c.io);
    let p = pool.lock_page(&c.smgr, rel, Fork::Main, tid.0)?;
    let mut old = tuple_on(&p[..], tid)?;
    // matches src/backend/access/heap/heapam.c heap_inplace_lock
    match satisfies_update(&mut pool, rel, &mut old, x.command_id(false), x)? {
        // ponytail: stock errors on SelfModified; we keep overwriting as
        // before, in case a caller of ours skips a CommandCounterIncrement
        // stock has. Error here once callers are audited.
        Ok(()) | Err(TmFailure::SelfModified { .. }) => {}
        Err(TmFailure::BeingModified { xmax }) => {
            let m = old.infomask;
            let multi = m & HEAP_XMAX_IS_MULTI != 0;
            let wait = if multi {
                multi_conflicts(x, xmax, LockMode::NoKeyExclusive)?
            } else {
                !x.is_current(xmax) && m & HEAP_LOCK_MASK != HEAP_XMAX_KEYSHR_LOCK
            };
            if wait {
                drop(pool);
                // (the tuple lock is held through the wait, as stock's)
                let cancel = std::sync::atomic::AtomicBool::new(false);
                let w = Wait {
                    cancel: &cancel,
                    lock_timeout: 0,
                    rel: relname,
                };
                if multi {
                    multi_wait(
                        x,
                        xmax,
                        LockMode::NoKeyExclusive,
                        &w,
                        Oper::Update,
                        tid,
                        false,
                    )?;
                } else {
                    x.xact_wait(xmax, &w, Oper::Update, tid)?;
                }
                return Ok(Inplace::Retry);
            }
        }
        // a committed transaction updated or deleted it
        Err(_) => return Ok(Inplace::Retry),
    }
    if old.hoff as usize != hoff || old.data.len() != new.len() {
        return Ok(Inplace::LengthDiffers);
    }
    let p = pool.lock_page(&c.smgr, rel, Fork::Main, tid.0)?;
    let at = page::item_id(&p[..], tid.1).off as usize;
    if p[at + hoff..at + new.len()] == new[hoff..] {
        // the callers' `systable_inplace_update_cancel` when nothing
        // changed (after the wait above, as stock's)
        return Ok(Inplace::Done);
    }
    let p = pool.held_mut(&c.smgr, rel, Fork::Main, tid.0)?;
    p[at + hoff..at + new.len()].copy_from_slice(&new[hoff..]);
    // xl_heap_inplace: offnum, dbId, tsId, relcacheInitFileInval, nmsgs.
    // ponytail: no invalidation messages (only a hot standby's backends
    // would read them).
    let mut r = Record::new(
        xlog::RM_HEAP_ID,
        XLOG_HEAP_INPLACE,
        x.xid_if_any().unwrap_or(0),
    );
    (r.main)
        .u16(tid.1)
        .u16(0)
        .u32(rel.db)
        .u32(rel.spc)
        .u8(0)
        .u8(0)
        .u16(0)
        .u32(0);
    let d = r.block(0, rel, Fork::Main, tid.0, xlog::REGBUF_STANDARD);
    d.extend_from_slice(&new[hoff..]);
    c.buffers.log(&mut pool, &r).map(|_| Inplace::Done)
}

/// [`delete`] for a table that may have TOASTed columns (`heap_delete`'s
/// `heap_toast_delete`): `desc` is the tuple's layout. The out-of-line
/// values' chunks are deleted too.
pub fn delete_toasted(
    x: &Transaction,
    rel: RelFileLocator,
    tid: Tid,
    desc: &[Attr],
) -> Result<Result<(), TmFailure>> {
    let ptrs = match read_tuple(x.cluster(), rel, tid)? {
        Some(t) if t.infomask & HEAP_HASEXTERNAL != 0 => crate::toast::external_pointers(&t, desc)?,
        _ => Vec::new(),
    };
    let r = delete(x, rel, tid)?;
    if r.is_ok() {
        crate::toast::delete_values(x, rel, &ptrs, false)?;
    }
    Ok(r)
}

/// Add a block built whole by the caller (index metapages) to a fork,
/// through the pool.
pub fn init_block(
    c: &Cluster,
    rel: RelFileLocator,
    fork: Fork,
    fill: impl FnOnce(&mut [u8]),
) -> Result<u32> {
    let mut pool = c.buffers.write(&c.io);
    Ok(pool.extend(&c.smgr, rel, fork, fill)?.0)
}

/// `visibilitymap_count`: heap pages marked all-visible and all-frozen.
pub fn visibilitymap_count(c: &Cluster, rel: RelFileLocator) -> Result<(u32, u32)> {
    let mut pool = c.buffers.share(&c.io);
    let n = pool.nblocks(&c.smgr, rel, Fork::Vm)?;
    let (mut visible, mut frozen) = (0, 0);
    let mut p = Box::new([0u8; BLCKSZ]);
    for blk in 0..n {
        pool.get(&c.smgr, c.checksums(), rel, Fork::Vm, blk, &mut p)?;
        for &b in &p[page::HEADER_SIZE..] {
            visible += (b & 0x55).count_ones();
            frozen += (b & 0xAA).count_ones();
        }
    }
    Ok((visible, frozen))
}

/// contrib/pg_surgery `heap_force_kill` (`kill`) / `heap_force_freeze`: the
/// pages changed are logged as full-page images when the pool guard drops
/// (`XLOG_FPI`, the record stock writes too, VM page included).
// matches contrib/pg_surgery/heap_surgery.c heap_force_common
// ponytail: no cleanup lock on the heap page (LockBufferForCleanup).
pub fn force_surgery(
    x: &Transaction,
    rel: RelFileLocator,
    relname: &str,
    kill: bool,
    mut tids: Vec<Tid>,
) -> Result<()> {
    use crate::heap::{HEAP_KEYS_UPDATED, HEAP_MOVED, HEAP_XMAX_INVALID, HEAP_XMIN_FROZEN};
    let c = x.cluster();
    tids.sort();
    let mut pool = c.buffers.write(&c.io);
    let nblocks = pool.nblocks(&c.smgr, rel, Fork::Main)?;
    let notice = |m: &'static str, a: Vec<errors::Arg>| {
        x.notice(errors::PgError::new(
            errors::Severity::Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            m,
            a,
        ))
    };
    let mut i = 0;
    while i < tids.len() {
        let blk = tids[i].0;
        let j = i + tids[i..].iter().take_while(|t| t.0 == blk).count();
        let group = &tids[i..j];
        i = j;
        if blk >= nblocks {
            notice(
                "skipping block %u for relation \"%s\" because the block number is out of range",
                errors::args![blk, relname],
            );
            continue;
        }
        let snapshot = c.read_page(rel, Fork::Main, blk)?;
        let maxoff = page::max_offset(&snapshot[..]);
        let mut offs = Vec::new();
        for &(_, off) in group {
            let a = || errors::args![blk, off as u32, relname];
            if off == 0 || off > maxoff {
                notice(
                    "skipping tid (%u, %u) for relation \"%s\" because the item number is out of range",
                    a(),
                );
                continue;
            }
            let id = page::item_id(&snapshot[..], off);
            match id.flags {
                page::LP_REDIRECT => notice(
                    "skipping tid (%u, %u) for relation \"%s\" because it redirects to item %u",
                    errors::args![blk, off as u32, relname, id.off as u32],
                ),
                page::LP_DEAD => notice(
                    "skipping tid (%u, %u) for relation \"%s\" because it is marked dead",
                    a(),
                ),
                page::LP_UNUSED => notice(
                    "skipping tid (%u, %u) for relation \"%s\" because it is marked unused",
                    a(),
                ),
                _ => offs.push(off),
            }
        }
        offs.dedup();
        if offs.is_empty() {
            continue;
        }
        let mut was_visible = false;
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
        for off in offs {
            let id = page::item_id(&p[..], off);
            if kill {
                let flags = page::header(&p[..]).flags;
                page::set_item_id(
                    &mut p[..],
                    off,
                    page::ItemId {
                        flags: page::LP_DEAD,
                        ..id
                    },
                );
                if flags & PD_ALL_VISIBLE != 0 {
                    page::set_flags(&mut p[..], flags & !PD_ALL_VISIBLE);
                    was_visible = true;
                }
                continue;
            }
            let at = id.off as usize;
            put_ctid(&mut p[at..], (blk, off));
            let m = u16::from_le_bytes([p[at + 20], p[at + 21]]);
            p[at..at + 4].copy_from_slice(&2u32.to_le_bytes());
            p[at + 4..at + 8].copy_from_slice(&0u32.to_le_bytes());
            if m & HEAP_MOVED != 0 {
                // HEAP_MOVED_OFF: xvac invalid, else frozen
                let xvac: u32 = if m & 0x4000 != 0 { 0 } else { 2 };
                p[at + 8..at + 12].copy_from_slice(&xvac.to_le_bytes());
            }
            let m = (m & !0xFFF0) | HEAP_XMIN_FROZEN | HEAP_XMAX_INVALID;
            p[at + 20..at + 22].copy_from_slice(&m.to_le_bytes());
            let m2 = u16::from_le_bytes([p[at + 18], p[at + 19]]);
            let m2 = m2 & !HEAP_HOT_UPDATED & !HEAP_KEYS_UPDATED;
            p[at + 18..at + 20].copy_from_slice(&m2.to_le_bytes());
        }
        if was_visible {
            vm_clear(&mut pool, c, rel, blk, 3)?;
        }
    }
    Ok(())
}
