//! Heap writes: insert, delete, update (src/backend/access/heap/heapam.c
//! `heap_insert`/`heap_delete`/`heap_update`, hio.c
//! `RelationGetBufferForTuple`, visibilitymap.c `visibilitymap_clear`).
//!
//! The caller resolves the relation's files and descriptor (dropped columns
//! included, as NULL) and checks constraints. Big values are TOASTed on the
//! way in ([`crate::toast`]). Not done here, all phase 2: HOT (updates always make a new, non-heap-only version), index maintenance
//! (**don't write to a relation with indexes**: stock's index scans would
//! miss our rows), the FSM (we try the last page, then extend). Given a
//! [`Wait`], delete/update wait for a conflicting transaction like stock;
//! without one the conflict comes back as [`TmFailure::BeingModified`].
//!
//! Lock order: the page pool, then the transaction state, then `pg_xact`.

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
use crate::page::{self, LP_NORMAL, MAX_HEAP_TUPLE_SIZE, PD_ALL_VISIBLE};
use crate::xact::{CommandId, Transaction};
use crate::xlog::{self, Put, Record};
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

/// `PageClearAllVisible` + `visibilitymap_clear`, if the page was
/// all-visible: whether it was, and the map block if its bits changed.
fn clear_all_visible(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
) -> Result<(bool, Option<u32>)> {
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
    let flags = page::header(&p[..]).flags;
    if flags & PD_ALL_VISIBLE == 0 {
        return Ok((false, None));
    }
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
    if map_blk < pool.nblocks(&c.smgr, rel, Fork::Vm)? {
        let vm = pool.page(&c.smgr, c.checksums(), rel, Fork::Vm, map_blk)?;
        let (b, mask) = (
            &mut vm[page::HEADER_SIZE + rest as usize / 4],
            bits << ((rest % 4) * 2),
        );
        if *b & mask != 0 {
            *b &= !mask;
            return Ok(Some(map_blk));
        }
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
/// ctid; `None` if it doesn't fit.
fn put(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    blk: u32,
    t: &[u8],
    xid: TransactionId,
) -> Result<Option<Placed>> {
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, blk)?;
    if page::heap_free_space(&p[..]) < t.len().next_multiple_of(8) {
        return Ok(None);
    }
    let off = page::add_heap_item(&mut p[..], t).expect("free space was checked");
    let at = page::item_id(&p[..], off).off as usize;
    put_ctid(&mut p[at..], (blk, off));
    page::set_prunable(&mut p[..], xid);
    let (cleared, vm) = clear_all_visible(pool, c, rel, blk)?;
    Ok(Some(Placed {
        tid: (blk, off),
        cleared,
        vm,
    }))
}

/// Insert on the last page if it has room, else on a new page.
fn put_anywhere(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    t: &[u8],
    xid: TransactionId,
) -> Result<Placed> {
    let n = pool.nblocks(&c.smgr, rel, Fork::Main)?;
    if n > 0
        && let Some(placed) = put(pool, c, rel, n - 1, t, xid)?
    {
        return Ok(placed);
    }
    let (blk, _) = pool.extend(&c.smgr, rel, Fork::Main, |p| page::init(p, 0))?;
    Ok(put(pool, c, rel, blk, t, xid)?.expect("a tuple fits an empty page"))
}

// heapam_xlog.h
const XLOG_HEAP_INSERT: u8 = 0x00;
const XLOG_HEAP_DELETE: u8 = 0x10;
const XLOG_HEAP_UPDATE: u8 = 0x20;
const XLOG_HEAP_LOCK: u8 = 0x60;
const XLOG_HEAP_INIT_PAGE: u8 = 0x80;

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

/// The page holds just the tuple at offset 1: replay can rebuild it from
/// scratch (`XLOG_HEAP_INIT_PAGE`).
fn only_tuple(pool: &mut Pool, c: &Cluster, rel: RelFileLocator, tid: Tid) -> Result<bool> {
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, tid.0)?;
    Ok(tid.1 == 1 && page::max_offset(&p[..]) == 1)
}

/// heap_insert's XLOG_HEAP_INSERT: `t` is the tuple as stored.
fn log_insert(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    at: Placed,
    t: &[u8],
    xid: TransactionId,
) -> Result<()> {
    let (mut info, mut flags) = (XLOG_HEAP_INSERT, xlog::REGBUF_STANDARD);
    if only_tuple(pool, c, rel, at.tid)? {
        info |= XLOG_HEAP_INIT_PAGE;
        flags |= xlog::REGBUF_WILL_INIT;
    }
    let mut r = Record::new(xlog::RM_HEAP_ID, info, xid);
    // xl_heap_insert: offnum, flags (XLH_INSERT_ALL_VISIBLE_CLEARED)
    r.main.u16(at.tid.1).u8(at.cleared as u8);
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
    let xid = x.xid()?;
    let t = prepare(x, rel, desc, values, xid, x.command_id(true), 0)?;
    let c = x.cluster();
    let mut pool = c.buffers.lock();
    let at = put_anywhere(&mut pool, c, rel, &t, xid)?;
    log_insert(&mut pool, c, rel, at, &t, xid)?;
    Ok(at.tid)
}

/// `LockTupleMode`, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LockMode {
    KeyShare,
    Share,
    NoKeyExclusive,
    Exclusive,
}

/// Our own msgid: two transactions would hold the row (a MultiXactId).
fn multi_needed() -> errors::PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "could not lock a row another transaction holds: multixacts are not supported yet"
    )
}

/// `compute_new_xmax_infomask`: the xmax and infomask bits for `add`
/// (this transaction's current xid) locking (`is_update` false) or
/// updating/deleting a tuple whose xmax is `xmax` with `infomask`/`infomask2`.
/// A lock we already hold is kept by taking the stronger of the two.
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
        if infomask & HEAP_XMAX_IS_MULTI != 0 {
            return Err(heap::multi_unsupported());
        }
        if infomask & HEAP_XMAX_COMMITTED != 0 {
            return Err(multi_needed());
        }
        let locked_only = heap::xmax_locked_only(infomask);
        if x.is_current(xmax) || c.xid_in_progress(xmax) {
            let old_mode = if !locked_only {
                if infomask2 & HEAP_KEYS_UPDATED != 0 {
                    LockMode::Exclusive
                } else {
                    LockMode::NoKeyExclusive
                }
            } else {
                match infomask & HEAP_LOCK_MASK {
                    HEAP_XMAX_KEYSHR_LOCK => LockMode::KeyShare,
                    HEAP_XMAX_SHR_LOCK => LockMode::Share,
                    HEAP_XMAX_EXCL_LOCK if infomask2 & HEAP_KEYS_UPDATED != 0 => {
                        LockMode::Exclusive
                    }
                    HEAP_XMAX_EXCL_LOCK => LockMode::NoKeyExclusive,
                    _ => {
                        // "LOCK_ONLY found for Xid in progress"
                        infomask |= HEAP_XMAX_INVALID;
                        continue;
                    }
                }
            };
            // ponytail: a lock of another of our (sub)transactions is
            // taken over by `add` instead of kept in a MultiXactIdCreate
            // multixact: if `add`'s subtransaction aborts, the row is
            // unlocked. Fix with multixacts (P2-5 slice 2).
            if xmax == add || x.is_current(xmax) {
                mode = mode.max(old_mode);
                infomask |= HEAP_XMAX_INVALID;
                continue;
            }
            // Another transaction keeps its lock: MultiXactIdCreate.
            return Err(multi_needed());
        }
        if !locked_only && c.xid_did_commit(xmax)? {
            return Err(multi_needed());
        }
        infomask |= HEAP_XMAX_INVALID;
    }
}

/// Mark `t` deleted (`mode` Exclusive) or updated by us
/// (`compute_new_xmax_infomask`, `HeapTupleHeaderAdjustCmax`).
fn set_xmax(
    x: &Transaction,
    t: &mut HeapTuple,
    xid: TransactionId,
    cid: CommandId,
    mode: LockMode,
    ctid: Tid,
) -> Result<()> {
    let (xmax, m, m2) = compute_new_xmax(x, t.xmax, t.infomask, t.infomask2, xid, mode, true)?;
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
    t.infomask |= m;
    t.infomask2 &= !(HEAP_KEYS_UPDATED | HEAP_HOT_UPDATED);
    t.infomask2 |= m2;
    t.xmax = xmax;
    t.cid = cid;
    t.ctid = ctid;
    Ok(())
}

/// heap_delete's `l1` / heap_update's `l2` loop: the tuple at `tid` with
/// the pool locked, once nothing that conflicts with `mode` holds it,
/// waiting (with `w`) for transactions that do.
fn lock_for_change<'c>(
    x: &'c Transaction,
    w: Option<&Wait>,
    rel: RelFileLocator,
    tid: Tid,
    oper: Oper,
    mode: LockMode,
) -> Result<Result<(PoolGuard<'c>, HeapTuple), TmFailure>> {
    let c = x.cluster();
    let cid = x.command_id(true);
    loop {
        let mut pool = c.buffers.lock();
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, tid.0)?;
        let t = tuple_on(&p[..], tid)?;
        match heap::satisfies_update(&t, cid, x)? {
            Ok(()) => return Ok(Ok((pool, t))),
            Err(TmFailure::BeingModified { xmax }) => {
                // The only locker is us, or a key-share locker that an
                // update leaving the key alone doesn't conflict with: go
                // ahead, keeping the lock (compute_new_xmax_infomask).
                if x.is_current(xmax)
                    || (t.infomask & HEAP_LOCK_MASK == HEAP_XMAX_KEYSHR_LOCK
                        && heap::xmax_locked_only(t.infomask)
                        && mode != LockMode::Exclusive)
                {
                    return Ok(Ok((pool, t)));
                }
                let Some(w) = w else {
                    return Ok(Err(TmFailure::BeingModified { xmax }));
                };
                drop(pool);
                c.xact_wait(xmax, w, oper, tid)?;
            }
            Err(f) => return Ok(Err(f)),
        }
    }
}

/// `heap_delete`. `Ok(Err(_))` when someone (maybe this transaction)
/// already deleted or updated the row; nothing changed then.
pub fn delete(x: &Transaction, rel: RelFileLocator, tid: Tid) -> Result<Result<(), TmFailure>> {
    delete_wait(x, None, rel, tid)
}

/// [`delete`], waiting with `w` for a transaction changing or locking the
/// row.
pub fn delete_wait(
    x: &Transaction,
    w: Option<&Wait>,
    rel: RelFileLocator,
    tid: Tid,
) -> Result<Result<(), TmFailure>> {
    let xid = x.xid()?;
    let cid = x.command_id(true);
    let c = x.cluster();
    let mode = LockMode::Exclusive;
    let (mut pool, mut t) = match lock_for_change(x, w, rel, tid, Oper::Delete, mode)? {
        Ok(v) => v,
        Err(f) => return Ok(Err(f)),
    };
    set_xmax(x, &mut t, xid, cid, mode, tid)?;
    let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, tid.0)?;
    store_header(&mut p[..], &t);
    page::set_prunable(&mut p[..], xid);
    let (cleared, vm) = clear_all_visible(&mut pool, c, rel, tid.0)?;
    let mut r = Record::new(xlog::RM_HEAP_ID, XLOG_HEAP_DELETE, xid);
    // xl_heap_delete: xmax, offnum, infobits_set, flags
    (r.main)
        .u32(t.xmax)
        .u16(tid.1)
        .u8(infobits(t.infomask, t.infomask2))
        .u8(cleared as u8);
    r.block(0, rel, Fork::Main, tid.0, xlog::REGBUF_STANDARD);
    if let Some(vm) = vm {
        r.block(1, rel, Fork::Vm, vm, 0);
    }
    c.buffers.log(&mut pool, &r)?;
    Ok(Ok(()))
}

/// `heap_lock_tuple` with `LockRows`' flags (minus `follow_updates`'s
/// locking of newer versions): lock the tuple at `tid` in `mode` for this
/// transaction, waiting (`policy` Block) for a conflicting holder, skipping
/// the row (`TmFailure::WouldBlock`) or failing (NOWAIT). `Updated` /
/// `Deleted` when a committed transaction changed it; `SelfModified` when
/// this one did, in this command or a later one.
pub fn lock_tuple(
    x: &Transaction,
    w: &Wait,
    policy: WaitPolicy,
    rel: RelFileLocator,
    tid: Tid,
    mode: LockMode,
) -> Result<Result<(), TmFailure>> {
    let c = x.cluster();
    let cid = x.command_id(true);
    let mut first = true;
    loop {
        let mut pool = c.buffers.lock();
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, tid.0)?;
        let mut t = tuple_on(&p[..], tid)?;
        let f = match heap::satisfies_update(&t, cid, x)? {
            Ok(()) => None,
            Err(f @ TmFailure::SelfModified { .. }) => return Ok(Err(f)),
            Err(f) => Some(f),
        };
        if let Some(f) = f {
            let (xwait, m, m2) = (t.xmax, t.infomask, t.infomask2);
            if m & HEAP_XMAX_IS_MULTI != 0 {
                return Err(heap::multi_unsupported());
            }
            let locked_only = heap::xmax_locked_only(m);
            let lock = m & HEAP_LOCK_MASK;
            // A lock of ours at least as strong: nothing to do.
            if std::mem::take(&mut first) && x.is_current(xwait) {
                let held = match mode {
                    LockMode::KeyShare => true,
                    LockMode::Share => lock == HEAP_XMAX_SHR_LOCK || lock == HEAP_XMAX_EXCL_LOCK,
                    LockMode::NoKeyExclusive => lock == HEAP_XMAX_EXCL_LOCK,
                    LockMode::Exclusive => {
                        lock == HEAP_XMAX_EXCL_LOCK && m2 & HEAP_KEYS_UPDATED != 0
                    }
                };
                if held {
                    return Ok(Ok(()));
                }
            }
            let require_sleep = match mode {
                // ponytail: no heap_lock_updated_tuple for an in-progress
                // update that leaves the key alone.
                LockMode::KeyShare => m2 & HEAP_KEYS_UPDATED != 0,
                LockMode::Share => !locked_only || lock == HEAP_XMAX_EXCL_LOCK,
                LockMode::NoKeyExclusive => lock != HEAP_XMAX_KEYSHR_LOCK,
                LockMode::Exclusive => true,
            } && !x.is_current(xwait);
            if require_sleep {
                if matches!(f, TmFailure::Updated { .. } | TmFailure::Deleted { .. }) {
                    return Ok(Err(f));
                }
                if c.xid_in_progress(xwait) {
                    match policy {
                        WaitPolicy::Block => {
                            drop(pool);
                            c.xact_wait(xwait, w, Oper::Lock, tid)?;
                        }
                        WaitPolicy::Skip => return Ok(Err(TmFailure::WouldBlock)),
                        WaitPolicy::Error => {
                            return Err(error!(
                                sqlstate::LOCK_NOT_AVAILABLE,
                                "could not obtain lock on row in relation \"%s\"", w.rel
                            ));
                        }
                    }
                }
                continue; // l3: look again
            }
        }
        let xid = x.xid()?;
        let (xmax, nm, nm2) =
            compute_new_xmax(x, t.xmax, t.infomask, t.infomask2, xid, mode, false)?;
        t.infomask = t.infomask & !HEAP_XMAX_BITS | nm;
        t.infomask2 = t.infomask2 & !HEAP_KEYS_UPDATED | nm2;
        if heap::xmax_locked_only(nm) {
            t.infomask2 &= !HEAP_HOT_UPDATED;
            t.ctid = tid;
        }
        t.xmax = xmax;
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, tid.0)?;
        store_header(&mut p[..], &t);
        let all_visible = page::header(&p[..]).flags & PD_ALL_VISIBLE != 0;
        let vm = if all_visible {
            vm_clear(&mut pool, c, rel, tid.0, 2)?
        } else {
            None
        };
        let mut r = Record::new(xlog::RM_HEAP_ID, XLOG_HEAP_LOCK, xid);
        r.block(0, rel, Fork::Main, tid.0, xlog::REGBUF_STANDARD);
        // xl_heap_lock: xmax, offnum, infobits_set, flags
        // (XLH_LOCK_ALL_FROZEN_CLEARED)
        (r.main)
            .u32(xmax)
            .u16(tid.1)
            .u8(infobits(nm, t.infomask2))
            .u8(vm.is_some() as u8);
        if let Some(vm) = vm {
            r.block(1, rel, Fork::Vm, vm, 0);
        }
        c.buffers.log(&mut pool, &r)?;
        return Ok(Ok(()));
    }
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
    update_wait(x, None, rel, tid, desc, values)
}

/// [`update`], waiting with `w` for a transaction changing or locking the
/// row.
pub fn update_wait(
    x: &Transaction,
    w: Option<&Wait>,
    rel: RelFileLocator,
    tid: Tid,
    desc: &[Attr],
    values: &[Option<Datum>],
) -> Result<Result<Tid, TmFailure>> {
    let xid = x.xid()?;
    let cid = x.command_id(true);
    let newtup = prepare(x, rel, desc, values, xid, cid, HEAP_UPDATED)?;
    let c = x.cluster();
    let mode = LockMode::NoKeyExclusive;
    let (new_tid, old_ptrs) = {
        let (mut pool, mut old) = match lock_for_change(x, w, rel, tid, Oper::Update, mode)? {
            Ok(v) => v,
            Err(f) => return Ok(Err(f)),
        };
        let new_at = match put(&mut pool, c, rel, tid.0, &newtup, xid)? {
            Some(t) => t,
            None => put_anywhere(&mut pool, c, rel, &newtup, xid)?,
        };
        let new_tid = new_at.tid;
        set_xmax(x, &mut old, xid, cid, mode, new_tid)?;
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, tid.0)?;
        store_header(&mut p[..], &old);
        page::set_prunable(&mut p[..], xid);
        let (old_cleared, old_vm) = clear_all_visible(&mut pool, c, rel, tid.0)?;
        let cleared = (old_cleared, old_vm);
        log_update(&mut pool, c, rel, &old, new_at, cleared, &newtup, xid)?;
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

/// `log_heap_update` (never HOT): the new version `newtup` at `new`, the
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
    newtup: &[u8],
    xid: TransactionId,
) -> Result<()> {
    let same = new.tid.0 == old.tid.0;
    let hoff = newtup[22] as usize;
    // A common prefix and suffix of the data is left out when the new
    // version stays on the page and that page gets no image.
    let (mut prefix, mut suffix) = (0, 0);
    if same {
        let redo = c.buffers.with_wal(true, |w, _| Ok(w.redo))?;
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Main, new.tid.0)?;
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
    let mut info = XLOG_HEAP_UPDATE;
    let mut flags = xlog::REGBUF_STANDARD;
    if only_tuple(pool, c, rel, new.tid)? {
        info |= XLOG_HEAP_INIT_PAGE;
        flags |= xlog::REGBUF_WILL_INIT;
    }
    let mut r = Record::new(xlog::RM_HEAP_ID, info, xid);
    // XLH_UPDATE_OLD_ALL_VISIBLE_CLEARED, _NEW_, PREFIX_FROM_OLD, SUFFIX_FROM_OLD
    let xlflags = old_cleared as u8
        | (new.cleared as u8) << 1
        | ((prefix > 0) as u8) << 5
        | ((suffix > 0) as u8) << 6;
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
        .u32(0)
        .u16(new.tid.1);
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
