//! Heap writes: insert, delete, update (src/backend/access/heap/heapam.c
//! `heap_insert`/`heap_delete`/`heap_update`, hio.c
//! `RelationGetBufferForTuple`, visibilitymap.c `visibilitymap_clear`).
//!
//! The caller resolves the relation's files and descriptor (dropped columns
//! included, as NULL) and checks constraints. Big values are TOASTed on the
//! way in ([`crate::toast`]). Not done here, all phase 2: HOT (updates always make a new, non-heap-only version), index maintenance
//! (**don't write to a relation with indexes**: stock's index scans would
//! miss our rows), the FSM (we try the last page, then extend), row locks
//! (a conflict comes back as [`TmFailure`] instead of waiting).
//!
//! Lock order: the page pool, then the transaction state, then `pg_xact`.

use crate::bufmgr::Pool;
use crate::heap::{
    self, HEAP_COMBOCID, HEAP_HASEXTERNAL, HEAP_HOT_UPDATED, HEAP_KEYS_UPDATED, HEAP_MOVED,
    HEAP_UPDATED,
};
use crate::heap::{
    HEAP_XMAX_BITS, HEAP_XMAX_INVALID, HEAP_XMIN_COMMITTED, HeapTuple, Tid, TmFailure,
};
use crate::page::{self, LP_NORMAL, MAX_HEAP_TUPLE_SIZE, PD_ALL_VISIBLE};
use crate::xact::{CommandId, Transaction};
use crate::{Attr, BLCKSZ, Cluster, Fork, RelFileLocator, Result, TransactionId};
use errors::{error, sqlstate};
use types::Datum;

/// `heap_form_tuple` + the size check of `RelationGetBufferForTuple`, with
/// the header `heap_prepare_insert` gives: xmin, cmin, invalid xmax.
fn prepare(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    values: &[Option<Datum>],
    xid: TransactionId,
    cid: CommandId,
    infomask: u16,
) -> Result<Vec<u8>> {
    let mut t = heap::form_tuple(desc, values)?;
    if t.len() > crate::toast::TOAST_TUPLE_THRESHOLD {
        // heap_prepare_insert: heap_toast_insert_or_update
        t = crate::toast::toast_tuple(x, rel, desc, values)?;
    }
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
    if tid.0 >= c.buffers.lock().nblocks(&c.smgr, rel, Fork::Main)? {
        return Ok(None);
    }
    let mut buf = Box::new([0u8; BLCKSZ]);
    c.buffers.read(&c.smgr, rel, Fork::Main, tid.0, &mut buf)?;
    Ok(tuple_on(&buf[..], tid).ok().map(|mut t| {
        t.rel = Some(rel);
        t
    }))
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

fn put_ctid(t: &mut [u8], tid: Tid) {
    t[12..14].copy_from_slice(&((tid.0 >> 16) as u16).to_le_bytes());
    t[14..16].copy_from_slice(&(tid.0 as u16).to_le_bytes());
    t[16..18].copy_from_slice(&tid.1.to_le_bytes());
}

/// `PageClearAllVisible` + `visibilitymap_clear`, if the page was all-visible.
fn clear_all_visible(pool: &mut Pool, c: &Cluster, rel: RelFileLocator, blk: u32) -> Result<()> {
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
    let flags = page::header(&p[..]).flags;
    if flags & PD_ALL_VISIBLE == 0 {
        return Ok(());
    }
    page::set_flags(&mut p[..], flags & !PD_ALL_VISIBLE);
    // visibilitymap.c: 2 bits per heap block after the page header.
    const PER_PAGE: u32 = (BLCKSZ as u32 - page::HEADER_SIZE as u32) * 4;
    let (map_blk, rest) = (blk / PER_PAGE, blk % PER_PAGE);
    if map_blk < pool.nblocks(&c.smgr, rel, Fork::Vm)? {
        let vm = pool.page(&c.smgr, c.checksums(), rel, Fork::Vm, map_blk)?;
        vm[page::HEADER_SIZE + rest as usize / 4] &= !(3 << ((rest % 4) * 2));
    }
    Ok(())
}

/// Put a prepared tuple on block `blk` (`RelationPutHeapTuple`), set its
/// ctid; `None` if it doesn't fit.
fn put(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
    t: &[u8],
    xid: TransactionId,
) -> Result<Option<Tid>> {
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
    if page::heap_free_space(&p[..]) < t.len().next_multiple_of(8) {
        return Ok(None);
    }
    let off = page::add_heap_item(&mut p[..], t).expect("free space was checked");
    let at = page::item_id(&p[..], off).off as usize;
    put_ctid(&mut p[at..], (blk, off));
    page::set_prunable(&mut p[..], xid);
    clear_all_visible(pool, c, rel, blk)?;
    Ok(Some((blk, off)))
}

/// Insert on the last page if it has room, else on a new page.
fn put_anywhere(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    t: &[u8],
    xid: TransactionId,
) -> Result<Tid> {
    let n = pool.nblocks(&c.smgr, rel, Fork::Main)?;
    if n > 0
        && let Some(tid) = put(pool, c, rel, n - 1, t, xid)?
    {
        return Ok(tid);
    }
    let (blk, _) = pool.extend(&c.smgr, rel, Fork::Main, |p| page::init(p, 0))?;
    Ok(put(pool, c, rel, blk, t, xid)?.expect("a tuple fits an empty page"))
}

/// `heap_insert`: a new row version from this transaction's current
/// command. Returns where it went.
pub fn insert(
    x: &Transaction,
    rel: RelFileLocator,
    desc: &[Attr],
    values: &[Option<Datum>],
) -> Result<Tid> {
    let xid = x.xid()?;
    let t = prepare(x, rel, desc, values, xid, x.command_id(true), 0)?;
    let c = x.cluster();
    let mut pool = c.buffers.lock();
    put_anywhere(&mut pool, c, rel, &t, xid)
}

/// Mark `t` deleted by us (`compute_new_xmax_infomask` for a plain
/// update/delete with no live lockers, `HeapTupleHeaderAdjustCmax`).
fn set_xmax(
    x: &Transaction,
    t: &mut HeapTuple,
    xid: TransactionId,
    cid: CommandId,
    keys_updated: bool,
    ctid: Tid,
) {
    let ours = t.infomask & HEAP_XMIN_COMMITTED == 0 && x.is_current(t.xmin);
    let (cid, combo) = if ours {
        (x.combo_cid(t.cmin(x), cid), true)
    } else {
        (cid, false)
    };
    t.infomask &= !(HEAP_XMAX_BITS | HEAP_MOVED | HEAP_COMBOCID);
    if combo {
        t.infomask |= HEAP_COMBOCID;
    }
    t.infomask2 &= !(HEAP_KEYS_UPDATED | HEAP_HOT_UPDATED);
    if keys_updated {
        t.infomask2 |= HEAP_KEYS_UPDATED;
    }
    t.xmax = xid;
    t.cid = cid;
    t.ctid = ctid;
}

/// `heap_delete`. `Ok(Err(_))` when someone (maybe this transaction)
/// already deleted or updated the row; nothing changed then.
pub fn delete(x: &Transaction, rel: RelFileLocator, tid: Tid) -> Result<Result<(), TmFailure>> {
    let xid = x.xid()?;
    let cid = x.command_id(true);
    let c = x.cluster();
    let mut pool = c.buffers.lock();
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, tid.0)?;
    let mut t = tuple_on(&p[..], tid)?;
    if let Err(f) = heap::satisfies_update(&t, cid, x)? {
        return Ok(Err(f));
    }
    set_xmax(x, &mut t, xid, cid, true, tid);
    store_header(&mut p[..], &t);
    page::set_prunable(&mut p[..], xid);
    clear_all_visible(&mut pool, c, rel, tid.0)?;
    Ok(Ok(()))
}

/// `heap_update` (never HOT): write the new version, on the same page if
/// it fits, and chain the old one to it. Returns the new version's tid.
/// Assumes no key columns change (no indexes), so like stock for such a
/// table it takes `LockTupleNoKeyExclusive` and leaves `HEAP_KEYS_UPDATED`
/// clear.
pub fn update(
    x: &Transaction,
    rel: RelFileLocator,
    tid: Tid,
    desc: &[Attr],
    values: &[Option<Datum>],
) -> Result<Result<Tid, TmFailure>> {
    let xid = x.xid()?;
    let cid = x.command_id(true);
    let newtup = prepare(x, rel, desc, values, xid, cid, HEAP_UPDATED)?;
    let c = x.cluster();
    let (new_tid, old_ptrs) = {
        let mut pool = c.buffers.lock();
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, tid.0)?;
        let mut old = tuple_on(&p[..], tid)?;
        if let Err(f) = heap::satisfies_update(&old, cid, x)? {
            return Ok(Err(f));
        }
        let new_tid = match put(&mut pool, c, rel, tid.0, &newtup, xid)? {
            Some(t) => t,
            None => put_anywhere(&mut pool, c, rel, &newtup, xid)?,
        };
        set_xmax(x, &mut old, xid, cid, false, new_tid);
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, tid.0)?;
        store_header(&mut p[..], &old);
        page::set_prunable(&mut p[..], xid);
        clear_all_visible(&mut pool, c, rel, tid.0)?;
        // The new version holds fresh copies of every big value, so the
        // old version's out-of-line values are dead with it
        // (toast_tuple_cleanup's toast_delete_datum).
        let ptrs = if old.infomask & HEAP_HASEXTERNAL != 0 {
            crate::toast::external_pointers(&old, desc)?
        } else {
            Vec::new()
        };
        (new_tid, ptrs)
    };
    crate::toast::delete_values(x, rel, &old_ptrs)?;
    Ok(Ok(new_tid))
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
        crate::toast::delete_values(x, rel, &ptrs)?;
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
    let mut pool = c.buffers.lock();
    Ok(pool.extend(&c.smgr, rel, fork, fill)?.0)
}

/// `visibilitymap_count`: heap pages marked all-visible and all-frozen.
pub fn visibilitymap_count(c: &Cluster, rel: RelFileLocator) -> Result<(u32, u32)> {
    let mut pool = c.buffers.lock();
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
