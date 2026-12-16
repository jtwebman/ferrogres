//! Heap replay (src/backend/access/heap/heapam_xlog.c `heap_redo`,
//! `heap2_redo`): insert, delete, update (HOT or not, prefix/suffix
//! compression), lock, in-place update, and the visibility map bits these
//! clear; Heap2's pruning and freezing (pruneheap.c `heap_page_prune_execute`,
//! bufpage.c `PageRepairFragmentation`), multi-insert and lock of an
//! updated version, which only stock writes.
//!
//! ponytail: no FSM updates (`XLogRecordPageWithFreeSpace`), the map is a hint.

use crate::heap::{
    HEAP_COMBOCID, HEAP_HOT_UPDATED, HEAP_KEYS_UPDATED, HEAP_MOVED, HEAP_XMAX_BITS,
    HEAP_XMAX_EXCL_LOCK, HEAP_XMAX_IS_MULTI, HEAP_XMAX_KEYSHR_LOCK, HEAP_XMAX_LOCK_ONLY,
    xmax_locked_only,
};
use crate::page::{self, PD_ALL_VISIBLE};
use crate::xlogreader::Rec;
use crate::xlogrecovery::Redo;
use crate::{BLCKSZ, u16_at, u32_at};
use errors::{PgError, Result, error, sqlstate};

const XLOG_HEAP_INSERT: u8 = 0x00;
const XLOG_HEAP_DELETE: u8 = 0x10;
const XLOG_HEAP_UPDATE: u8 = 0x20;
const XLOG_HEAP_TRUNCATE: u8 = 0x30;
const XLOG_HEAP_HOT_UPDATE: u8 = 0x40;
const XLOG_HEAP_CONFIRM: u8 = 0x50;
const XLOG_HEAP_LOCK: u8 = 0x60;
const XLOG_HEAP_INPLACE: u8 = 0x70;
const XLOG_HEAP_INIT_PAGE: u8 = 0x80;

const XLH_DELETE_IS_SUPER: u8 = 1 << 3;
const XLH_DELETE_IS_PARTITION_MOVE: u8 = 1 << 4;
const XLH_UPDATE_PREFIX_FROM_OLD: u8 = 1 << 5;
const XLH_UPDATE_SUFFIX_FROM_OLD: u8 = 1 << 6;
/// `SizeofHeapTupleHeader`, `SizeOfHeapHeader`.
const TUPLE_HEADER: usize = 23;
const XL_HEAP_HEADER: usize = 5;
/// `VISIBILITYMAP_VALID_BITS`, `VISIBILITYMAP_ALL_FROZEN`.
const VM_VALID_BITS: u8 = 3;
const VM_ALL_FROZEN: u8 = 2;
const VM_PER_PAGE: u32 = (BLCKSZ as u32 - page::HEADER_SIZE as u32) * 4;

fn panic(what: &'static str) -> PgError {
    error!(sqlstate::INTERNAL_ERROR, "%s", what)
}

/// The tuple at `off` (`ItemIdIsNormal`): its start and length.
fn tuple(p: &[u8], off: u16) -> Result<(usize, usize)> {
    if off < 1 || off > page::max_offset(p) {
        return Err(panic("offnum out of range"));
    }
    let lp = page::item_id(p, off);
    if lp.flags != page::LP_NORMAL || lp.off as usize + lp.len as usize > BLCKSZ {
        return Err(panic("invalid lp"));
    }
    Ok((lp.off as usize, lp.len as usize))
}

fn get16(t: &[u8], at: usize) -> u16 {
    u16_at(t, at)
}
fn put16(t: &mut [u8], at: usize, v: u16) {
    t[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(t: &mut [u8], at: usize, v: u32) {
    t[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn set_ctid(t: &mut [u8], blk: u32, off: u16) {
    put16(t, 12, (blk >> 16) as u16);
    put16(t, 14, blk as u16);
    put16(t, 16, off);
}

/// The xmax half common to delete, update and lock: xmax bits from
/// `infobits` (`fix_infomask_from_infobits`), `HeapTupleHeaderSetXmax`,
/// `HeapTupleHeaderSetCmax(FirstCommandId, false)`.
fn set_xmax(t: &mut [u8], xmax: u32, infobits: u8, hot: Option<bool>) {
    let mut im = get16(t, 20) & !(HEAP_XMAX_BITS | HEAP_MOVED | HEAP_COMBOCID);
    let mut im2 = get16(t, 18) & !HEAP_KEYS_UPDATED;
    match hot {
        Some(true) => im2 |= HEAP_HOT_UPDATED,
        Some(false) => im2 &= !HEAP_HOT_UPDATED,
        None => {}
    }
    for (bit, mask) in [
        (0x01, HEAP_XMAX_IS_MULTI),
        (0x02, HEAP_XMAX_LOCK_ONLY),
        (0x04, HEAP_XMAX_EXCL_LOCK),
        (0x08, HEAP_XMAX_KEYSHR_LOCK),
    ] {
        if infobits & bit != 0 {
            im |= mask;
        }
    }
    if infobits & 0x10 != 0 {
        im2 |= HEAP_KEYS_UPDATED;
    }
    put16(t, 20, im);
    put16(t, 18, im2);
    put32(t, 4, xmax);
    put32(t, 8, 0);
}

fn take16(d: &mut &[u8]) -> usize {
    let v = u16_at(d, 0) as usize;
    *d = &d[2..];
    v
}

fn clear_all_visible(p: &mut [u8]) {
    let f = page::header(p).flags;
    page::set_flags(p, f & !PD_ALL_VISIBLE);
}

/// `heap_xlog_vm_clear`: clear `flags` for `heap_blk` on VM block `id`.
fn vm_clear(redo: &mut Redo, r: &Rec, id: u8, heap_blk: u32, flags: u8) -> Result<()> {
    let Some(b) = r.block(id) else {
        return Ok(());
    };
    let vm_blk = b.blk;
    if let Some(p) = redo.page(r, id)? {
        // visibilitymap_clear, if heap_blk's bits are on this map page
        // (visibilitymap_pin_ok).
        if heap_blk / VM_PER_PAGE == vm_blk {
            let rest = heap_blk % VM_PER_PAGE;
            let byte = page::HEADER_SIZE + rest as usize / 4;
            p[byte] &= !(flags << ((rest % 4) * 2));
        }
    }
    Ok(())
}

/// A tuple rebuilt from the record (`xl_heap_header` + bitmap + data)
/// with xmin = the record's xid, cmin 0, `t_ctid` = where it goes.
fn new_tuple(hdr: &[u8], rest: &[&[u8]], xid: u32, xmax: u32, blk: u32, off: u16) -> Vec<u8> {
    let mut t = vec![0u8; TUPLE_HEADER];
    for part in rest {
        t.extend_from_slice(part);
    }
    put32(&mut t, 0, xid);
    put32(&mut t, 4, xmax);
    set_ctid(&mut t, blk, off);
    t[18..20].copy_from_slice(&hdr[0..2]);
    t[20..22].copy_from_slice(&hdr[2..4]);
    t[22] = hdr[4];
    t
}

fn insert(redo: &mut Redo, r: &Rec) -> Result<()> {
    // xl_heap_insert {offnum, flags}
    let (off, flags) = (u16_at(&r.main, 0), r.main[2]);
    let b = r.block(0).ok_or_else(|| panic("no heap block"))?;
    if flags & 1 != 0 {
        vm_clear(redo, r, 1, b.blk, VM_VALID_BITS)?;
    }
    let Some(p) = redo.page(r, 0)? else {
        return Ok(());
    };
    if r.info & XLOG_HEAP_INIT_PAGE != 0 {
        page::init(&mut p[..], 0);
    }
    if page::max_offset(&p[..]) + 1 < off {
        return Err(panic("invalid max offset number"));
    }
    let d = &b.data;
    if d.len() <= XL_HEAP_HEADER {
        return Err(panic("failed to add tuple"));
    }
    let t = new_tuple(
        &d[..XL_HEAP_HEADER],
        &[&d[XL_HEAP_HEADER..]],
        r.xid,
        0,
        b.blk,
        off,
    );
    if !page::add_heap_item_at(&mut p[..], &t, off) {
        return Err(panic("failed to add tuple"));
    }
    // HeapTupleHeaderXminFrozen: both xmin bits.
    if r.xid >= crate::clog::FIRST_NORMAL_XID
        && get16(&t, 20) & crate::heap::HEAP_XMIN_FROZEN != crate::heap::HEAP_XMIN_FROZEN
    {
        page::set_prunable(&mut p[..], r.xid);
    }
    if flags & 1 != 0 {
        clear_all_visible(&mut p[..]);
    }
    // the FSM learns of a nearly full page (not after an image)
    let free = page::heap_free_space(&p[..]);
    if free < BLCKSZ / 5 {
        redo.record_free_space(b.rel, b.blk, free)?;
    }
    Ok(())
}

fn delete(redo: &mut Redo, r: &Rec) -> Result<()> {
    // xl_heap_delete {xmax, offnum, infobits_set, flags}
    let m = &r.main;
    let (xmax, off, infobits, flags) = (u32_at(m, 0), u16_at(m, 4), m[6], m[7]);
    let blk = r.block(0).ok_or_else(|| panic("no heap block"))?.blk;
    if flags & 1 != 0 {
        vm_clear(redo, r, 1, blk, VM_VALID_BITS)?;
    }
    let Some(p) = redo.page(r, 0)? else {
        return Ok(());
    };
    let (at, _) = tuple(&p[..], off)?;
    let t = &mut p[at..];
    let is_super = flags & XLH_DELETE_IS_SUPER != 0;
    // A super-deleted (speculative) tuple keeps its xmax and loses its xmin.
    set_xmax(
        t,
        if is_super { u32_at(t, 4) } else { xmax },
        infobits,
        Some(false),
    );
    if is_super {
        put32(t, 0, 0);
    }
    if flags & XLH_DELETE_IS_PARTITION_MOVE != 0 {
        // HeapTupleHeaderSetMovedPartitions
        set_ctid(t, 0xFFFF_FFFF, 0xFFFD);
    } else {
        set_ctid(t, blk, off);
    }
    page::set_prunable(&mut p[..], r.xid);
    if flags & 1 != 0 {
        clear_all_visible(&mut p[..]);
    }
    Ok(())
}

fn update(redo: &mut Redo, r: &Rec, hot: bool) -> Result<()> {
    // xl_heap_update {old_xmax, old_offnum, old_infobits_set, flags,
    // new_xmax, new_offnum}
    let m = &r.main;
    let (old_xmax, old_off, infobits, flags) = (u32_at(m, 0), u16_at(m, 4), m[6], m[7]);
    let (new_xmax, new_off) = (u32_at(m, 8), u16_at(m, 12));
    let nb = r.block(0).ok_or_else(|| panic("no heap block"))?;
    let newblk = nb.blk;
    let oldblk = r.block(1).map_or(newblk, |b| b.blk);
    if r.block(2).is_some() {
        if flags & 1 != 0 {
            vm_clear(redo, r, 2, oldblk, VM_VALID_BITS)?;
        }
        vm_clear(redo, r, 2, newblk, VM_VALID_BITS)?;
    }
    if r.block(3).is_some() {
        vm_clear(redo, r, 3, oldblk, VM_VALID_BITS)?;
    }
    let old_id = if oldblk == newblk { 0 } else { 1 };
    let mut oldtup = None;
    if let Some(p) = redo.page(r, old_id)? {
        let (at, len) = tuple(&p[..], old_off)?;
        let t = &mut p[at..at + len];
        set_xmax(t, old_xmax, infobits, Some(hot));
        set_ctid(t, newblk, new_off);
        oldtup = Some(t.to_vec());
        page::set_prunable(&mut p[..], r.xid);
        if flags & 1 != 0 {
            clear_all_visible(&mut p[..]);
        }
    }
    let Some(p) = (if oldblk == newblk && oldtup.is_none() {
        None
    } else {
        redo.page(r, 0)?
    }) else {
        return Ok(());
    };
    if oldblk != newblk && r.info & XLOG_HEAP_INIT_PAGE != 0 {
        page::init(&mut p[..], 0);
    }
    if page::max_offset(&p[..]) + 1 < new_off {
        return Err(panic("invalid max offset number"));
    }
    let mut d = &nb.data[..];
    let prefix = if flags & XLH_UPDATE_PREFIX_FROM_OLD != 0 {
        take16(&mut d)
    } else {
        0
    };
    let suffix = if flags & XLH_UPDATE_SUFFIX_FROM_OLD != 0 {
        take16(&mut d)
    } else {
        0
    };
    let (hdr, d) = d.split_at(XL_HEAP_HEADER);
    let hoff = hdr[4] as usize;
    let t = if prefix > 0 || suffix > 0 {
        let old = oldtup.as_deref().ok_or_else(|| panic("no old tuple"))?;
        let ohoff = old[22] as usize;
        let (bitmap, data) = d.split_at(hoff - TUPLE_HEADER);
        new_tuple(
            hdr,
            &[
                bitmap,
                &old[ohoff..ohoff + prefix],
                data,
                &old[old.len() - suffix..],
            ],
            r.xid,
            new_xmax,
            newblk,
            new_off,
        )
    } else {
        new_tuple(hdr, &[d], r.xid, new_xmax, newblk, new_off)
    };
    if !page::add_heap_item_at(&mut p[..], &t, new_off) {
        return Err(panic("failed to add tuple"));
    }
    if flags & 2 != 0 {
        clear_all_visible(&mut p[..]);
    }
    page::set_prunable(&mut p[..], r.xid);
    let free = page::heap_free_space(&p[..]);
    if !hot && free < BLCKSZ / 5 {
        redo.record_free_space(nb.rel, newblk, free)?;
    }
    Ok(())
}

fn lock(redo: &mut Redo, r: &Rec) -> Result<()> {
    // xl_heap_lock {xmax, offnum, infobits_set, flags}
    let m = &r.main;
    let (xmax, off, infobits, flags) = (u32_at(m, 0), u16_at(m, 4), m[6], m[7]);
    let blk = r.block(0).ok_or_else(|| panic("no heap block"))?.blk;
    if flags & 1 != 0 {
        vm_clear(redo, r, 1, blk, VM_ALL_FROZEN)?;
    }
    let Some(p) = redo.page(r, 0)? else {
        return Ok(());
    };
    let (at, _) = tuple(&p[..], off)?;
    let t = &mut p[at..];
    set_xmax(t, xmax, infobits, None);
    if xmax_locked_only(get16(t, 20)) {
        put16(t, 18, get16(t, 18) & !HEAP_HOT_UPDATED);
        set_ctid(t, blk, off);
    }
    Ok(())
}

fn inplace(redo: &mut Redo, r: &Rec) -> Result<()> {
    let off = u16_at(&r.main, 0);
    let data = &r.block(0).ok_or_else(|| panic("no heap block"))?.data;
    let Some(p) = redo.page(r, 0)? else {
        return Ok(());
    };
    let (at, len) = tuple(&p[..], off)?;
    let hoff = p[at + 22] as usize;
    if len - hoff != data.len() {
        return Err(panic("wrong tuple length"));
    }
    p[at + hoff..at + len].copy_from_slice(data);
    // ponytail: its invalidation messages only matter to running backends.
    Ok(())
}

fn confirm(redo: &mut Redo, r: &Rec) -> Result<()> {
    let off = u16_at(&r.main, 0);
    let blk = r.block(0).ok_or_else(|| panic("no heap block"))?.blk;
    if let Some(p) = redo.page(r, 0)? {
        let (at, _) = tuple(&p[..], off)?;
        set_ctid(&mut p[at..], blk, off);
    }
    Ok(())
}

/// `heap_redo`; `false` for a record it doesn't know.
pub fn heap_redo(redo: &mut Redo, r: &Rec) -> Result<bool> {
    match r.op() & 0x70 {
        XLOG_HEAP_INSERT => insert(redo, r)?,
        XLOG_HEAP_DELETE => delete(redo, r)?,
        XLOG_HEAP_UPDATE => update(redo, r, false)?,
        XLOG_HEAP_TRUNCATE => {} // for logical decoding only
        XLOG_HEAP_HOT_UPDATE => update(redo, r, true)?,
        XLOG_HEAP_CONFIRM => confirm(redo, r)?,
        XLOG_HEAP_LOCK => lock(redo, r)?,
        XLOG_HEAP_INPLACE => inplace(redo, r)?,
        _ => unreachable!(),
    }
    Ok(true)
}

/// `heap_xlog_prune_freeze`: line pointers redirected, dead or unused,
/// the page compacted, tuples frozen, the page set all-visible.
fn prune_freeze(redo: &mut Redo, r: &Rec) -> Result<()> {
    let flags = u16_at(&r.main, 0);
    let vmflags = if flags & (1 << 8) != 0 {
        1 | if flags & (1 << 9) != 0 { 2 } else { 0 }
    } else {
        0
    };
    let b = r.block(0).ok_or_else(|| panic("no heap block"))?;
    let (blk, d) = (b.blk, &b.data[..]);
    if flags & (1 << 7) != 0 {
        // items made unused: a hot standby's index-only scans
        // (Buffers::tids_recycled)
        redo.pool.note_tids_recycled();
    }
    if let Some(p) = redo.page(r, 0)? {
        // heap_xlog_deserialize_prune_and_freeze
        let mut at = 0;
        let mut plans = Vec::new();
        if flags & (1 << 4) != 0 {
            let n = u16_at(d, 0) as usize;
            at = 4;
            for _ in 0..n {
                // xlhp_freeze_plan {xmax, t_infomask2, t_infomask, frzflags, ntuples}
                plans.push((
                    u32_at(d, at),
                    u16_at(d, at + 4),
                    u16_at(d, at + 6),
                    d[at + 8],
                    u16_at(d, at + 10),
                ));
                at += 12;
            }
        }
        let mut items = |bit: u16, per: usize| -> Vec<u16> {
            if flags & bit == 0 {
                return Vec::new();
            }
            let n = u16_at(d, at) as usize * per;
            let v = (0..n).map(|i| u16_at(d, at + 2 + 2 * i)).collect();
            at += 2 + 2 * n;
            v
        };
        let redirected = items(1 << 5, 2);
        let dead = items(1 << 6, 1);
        let unused = items(1 << 7, 1);
        if !redirected.is_empty() || !dead.is_empty() || !unused.is_empty() {
            // heap_page_prune_execute
            for pair in redirected.chunks(2) {
                page::set_line_pointer(&mut p[..], pair[0], page::LP_REDIRECT, pair[1]);
            }
            for &off in &dead {
                page::set_line_pointer(&mut p[..], off, page::LP_DEAD, 0);
            }
            for &off in &unused {
                page::set_line_pointer(&mut p[..], off, page::LP_UNUSED, 0);
            }
            if flags & (1 << 2) == 0 {
                page::truncate_line_pointers(&mut p[..]);
            } else {
                page::repair_fragmentation(&mut p[..]);
            }
        }
        for (xmax, im2, im, frz, n) in plans {
            for _ in 0..n {
                let (t, _) = tuple(&p[..], u16_at(d, at))?;
                at += 2;
                // heap_execute_freeze_tuple
                put32(&mut p[t..], 4, xmax);
                if frz & 0x02 != 0 {
                    put32(&mut p[t..], 8, crate::clog::FROZEN_XID);
                }
                if frz & 0x04 != 0 {
                    put32(&mut p[t..], 8, 0);
                }
                put16(&mut p[t..], 20, im);
                put16(&mut p[t..], 18, im2);
            }
        }
        if vmflags != 0 {
            let f = page::header(&p[..]).flags;
            page::set_flags(&mut p[..], f | PD_ALL_VISIBLE);
            p[20..24].fill(0); // PageClearPrunable
        }
    }
    if vmflags != 0 {
        vm_set(redo, r, 1, blk, vmflags)?;
    }
    // XLHP_HAS_REDIRECTIONS | XLHP_HAS_DEAD_ITEMS | XLHP_HAS_NOW_UNUSED_ITEMS
    if (flags & (7 << 5) != 0 || vmflags != 0)
        && let Some(p) = redo.page_any(r, 0)?
    {
        let free = page::heap_free_space(&p[..]);
        redo.record_free_space(b.rel, blk, free)?;
    }
    Ok(())
}

/// The VM page of block `id` (`RBM_ZERO_ON_ERROR`, initialized if new)
/// gets `flags` for `heap_blk` (`visibilitymap_set`).
fn vm_set(redo: &mut Redo, r: &Rec, id: u8, heap_blk: u32, flags: u8) -> Result<()> {
    if let Some(p) = redo.page_ext(r, id, true)? {
        if page::is_new(&p[..]) {
            page::init(&mut p[..], 0);
        }
        let rest = heap_blk % VM_PER_PAGE;
        p[page::HEADER_SIZE + rest as usize / 4] |= flags << ((rest % 4) * 2);
    }
    Ok(())
}

/// `heap_xlog_multi_insert` (COPY).
fn multi_insert(redo: &mut Redo, r: &Rec) -> Result<()> {
    // xl_heap_multi_insert {flags, ntuples, offsets[] unless INIT_PAGE}
    let m = &r.main;
    let (flags, ntuples) = (m[0], u16_at(m, 2) as usize);
    let isinit = r.info & XLOG_HEAP_INIT_PAGE != 0;
    let b = r.block(0).ok_or_else(|| panic("no heap block"))?;
    let blk = b.blk;
    if flags & 1 != 0 {
        vm_clear(redo, r, 1, blk, VM_VALID_BITS)?;
    }
    let all_frozen = flags & (1 << 5) != 0;
    let mut free = None;
    if let Some(p) = redo.page(r, 0)? {
        if isinit {
            page::init(&mut p[..], 0);
        }
        let d = &b.data;
        let mut at = 0usize;
        let mut frozen = false;
        for i in 0..ntuples {
            let off = if isinit {
                i as u16 + 1
            } else {
                u16_at(m, 4 + 2 * i)
            };
            if page::max_offset(&p[..]) + 1 < off {
                return Err(panic("invalid max offset number"));
            }
            // xl_multi_insert_tuple {datalen, t_infomask2, t_infomask, t_hoff}, SHORTALIGNed
            at = at.next_multiple_of(2);
            let len = u16_at(d, at) as usize;
            let hdr = &d[at + 2..at + 7];
            let t = new_tuple(hdr, &[&d[at + 7..at + 7 + len]], r.xid, 0, blk, off);
            at += 7 + len;
            if i == 0 {
                frozen =
                    get16(&t, 20) & crate::heap::HEAP_XMIN_FROZEN == crate::heap::HEAP_XMIN_FROZEN;
            }
            if !page::add_heap_item_at(&mut p[..], &t, off) {
                return Err(panic("failed to add tuple"));
            }
        }
        if at != d.len() {
            return Err(panic("total tuple length mismatch"));
        }
        if flags & 1 != 0 {
            clear_all_visible(&mut p[..]);
        }
        if all_frozen {
            let f = page::header(&p[..]).flags;
            page::set_flags(&mut p[..], f | PD_ALL_VISIBLE);
            p[20..24].fill(0);
        } else if !frozen {
            page::set_prunable(&mut p[..], r.xid);
        }
        free = Some(page::heap_free_space(&p[..]));
    }
    if all_frozen {
        vm_set(redo, r, 1, blk, 3)?;
    }
    // the FSM: a nearly full page, or any all-frozen one (an image too)
    if all_frozen && free.is_none() && redo.restored(0) {
        free = (redo.page_any(r, 0)?).map(|p| page::heap_free_space(&p[..]));
    }
    if let Some(free) = free.filter(|&f| all_frozen || f < BLCKSZ / 5) {
        redo.record_free_space(b.rel, blk, free)?;
    }
    Ok(())
}

/// `heap_xlog_lock_updated`.
fn lock_updated(redo: &mut Redo, r: &Rec) -> Result<()> {
    // xl_heap_lock_updated {xmax, offnum, infobits_set, flags}
    let m = &r.main;
    let (xmax, off, infobits, flags) = (u32_at(m, 0), u16_at(m, 4), m[6], m[7]);
    let blk = r.block(0).ok_or_else(|| panic("no heap block"))?.blk;
    if flags & 1 != 0 {
        vm_clear(redo, r, 1, blk, VM_ALL_FROZEN)?;
    }
    if let Some(p) = redo.page(r, 0)? {
        let (at, _) = tuple(&p[..], off)?;
        let t = &mut p[at..];
        let cid = u32_at(t, 8);
        set_xmax(t, xmax, infobits, None);
        put32(t, 8, cid); // no HeapTupleHeaderSetCmax here
    }
    Ok(())
}

/// `heap2_redo`; `false` for a record it doesn't know.
pub fn heap2_redo(redo: &mut Redo, r: &Rec) -> Result<bool> {
    match r.op() & 0x70 {
        0x00 | 0x70 => {} // REWRITE, NEW_CID: logical decoding only
        0x10..=0x30 => prune_freeze(redo, r)?,
        0x50 => multi_insert(redo, r)?,
        0x60 => lock_updated(redo, r)?,
        _ => return Ok(false),
    }
    Ok(true)
}
