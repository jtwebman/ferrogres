//! Btree replay (src/backend/access/nbtree/nbtxlog.c `btree_redo`): leaf,
//! upper, metapage and posting-split inserts, page splits and new roots
//! (what [`super::insert`] writes), and stock's deduplication and
//! simple/VACUUM deletion, page deletion (half-dead, unlink) and
//! META_CLEANUP.

use super::insert::swap_posting;
use super::*;
use crate::xlogreader::Rec;
use crate::xlogrecovery::Redo;

const XLOG_BTREE_INSERT_LEAF: u8 = 0x00;
const XLOG_BTREE_INSERT_UPPER: u8 = 0x10;
const XLOG_BTREE_INSERT_META: u8 = 0x20;
const XLOG_BTREE_SPLIT_L: u8 = 0x30;
const XLOG_BTREE_SPLIT_R: u8 = 0x40;
const XLOG_BTREE_INSERT_POST: u8 = 0x50;
const XLOG_BTREE_DEDUP: u8 = 0x60;
const XLOG_BTREE_DELETE: u8 = 0x70;
const XLOG_BTREE_UNLINK_PAGE: u8 = 0x80;
const XLOG_BTREE_UNLINK_PAGE_META: u8 = 0x90;
const XLOG_BTREE_NEWROOT: u8 = 0xA0;
const XLOG_BTREE_MARK_PAGE_HALFDEAD: u8 = 0xB0;
const XLOG_BTREE_VACUUM: u8 = 0xC0;
const XLOG_BTREE_REUSE_PAGE: u8 = 0xD0;
const XLOG_BTREE_META_CLEANUP: u8 = 0xE0;

fn fail(what: &'static str) -> errors::PgError {
    error!(sqlstate::INTERNAL_ERROR, "%s", what)
}

fn data(r: &Rec, id: u8) -> &[u8] {
    r.block(id).map_or(&[][..], |b| &b.data[..])
}

/// `_bt_restore_page`: `from` is a page's tuple area (`pd_upper` to
/// `pd_special`), highest offset first.
fn restore_page(p: &mut [u8], from: &[u8]) -> Result<()> {
    let mut items = Vec::new();
    let mut at = 0;
    while at < from.len() {
        let sz = maxalign(tuple_size(&from[at..]));
        if sz == 0 || at + sz > from.len() {
            return Err(fail("_bt_restore_page: cannot add item to page"));
        }
        items.push(&from[at..at + sz]);
        at += sz;
    }
    for (i, it) in items.iter().rev().enumerate() {
        if !add_item(p, it, it.len(), i as u16 + 1) {
            return Err(fail("_bt_restore_page: cannot add item to page"));
        }
    }
    Ok(())
}

/// `_bt_restore_meta` from block `id`'s `xl_btree_metadata`.
fn restore_meta(redo: &mut Redo, r: &Rec, id: u8) -> Result<()> {
    let d = data(r, id).to_vec();
    let Some(p) = redo.page(r, id)? else {
        return Ok(());
    };
    if d.len() < 25 {
        return Err(fail("invalid btree metadata"));
    }
    init_metapage(&mut p[..], u32_at(&d, 4), u32_at(&d, 8), d[24] != 0);
    let m = page::HEADER_SIZE;
    // version, fastroot, fastlevel, last_cleanup_num_delpages
    for (to, from) in [(4, 0), (16, 12), (20, 16), (24, 20)] {
        p[m + to..m + to + 4].copy_from_slice(&d[from..from + 4]);
    }
    Ok(())
}

/// `_bt_clear_incomplete_split` on block `id`.
fn clear_incomplete_split(redo: &mut Redo, r: &Rec, id: u8) -> Result<()> {
    if let Some(p) = redo.page(r, id)? {
        let f = opaque_flags(&p[..]);
        set_flags(&mut p[..], f & !BTP_INCOMPLETE_SPLIT);
    }
    Ok(())
}

fn insert(redo: &mut Redo, r: &Rec, isleaf: bool, ismeta: bool, posting: bool) -> Result<()> {
    let off = u16_at(&r.main, 0);
    if !isleaf {
        clear_incomplete_split(redo, r, 1)?;
    }
    let d = data(r, 0);
    if let Some(p) = redo.page(r, 0)? {
        if !posting {
            if !add_item(&mut p[..], d, d.len(), off) {
                return Err(fail("failed to add new item"));
            }
        } else {
            let postingoff = u16_at(d, 0) as usize;
            let mut newitem = d[2..].to_vec();
            let oposting = item(&p[..], off - 1).to_vec();
            let np = swap_posting(&mut newitem, &oposting, postingoff)?;
            let at = page::item_id(&p[..], off - 1).off as usize;
            p[at..at + np.len()].copy_from_slice(&np);
            if !add_item(&mut p[..], &newitem, newitem.len(), off) {
                return Err(fail("failed to add posting split new item"));
            }
        }
    }
    if ismeta {
        restore_meta(redo, r, 2)?;
    }
    Ok(())
}

fn split(redo: &mut Redo, r: &Rec, newitemonleft: bool) -> Result<()> {
    // xl_btree_split {level, firstrightoff, newitemoff, postingoff}
    let m = &r.main;
    let (level, firstright, newitemoff, postingoff) = (
        u32_at(m, 0),
        u16_at(m, 4),
        u16_at(m, 6),
        u16_at(m, 8) as usize,
    );
    let isleaf = level == 0;
    let blk = |id| r.block(id).map(|b| b.blk);
    let origblk = blk(0).ok_or_else(|| fail("no left page"))?;
    let rightblk = blk(1).ok_or_else(|| fail("no right page"))?;
    let sblk = blk(2).unwrap_or(P_NONE);
    if !isleaf {
        clear_incomplete_split(redo, r, 3)?;
    }
    // The right page, from scratch.
    if let Some(rp) = redo.page(r, 1)? {
        pageinit(&mut rp[..]);
        set_prev(&mut rp[..], origblk);
        set_next(&mut rp[..], sblk);
        set_level(&mut rp[..], level);
        set_flags(&mut rp[..], if isleaf { BTP_LEAF } else { 0 });
        set_cycleid(&mut rp[..], 0);
        restore_page(&mut rp[..], data(r, 1))?;
    }
    // The left page: hikey, then its items in order, the new one (or the
    // split posting list) in place.
    if let Some(op) = redo.page(r, 0)? {
        let mut d = data(r, 0);
        let mut newitem = Vec::new();
        let mut nposting = None;
        if newitemonleft || postingoff != 0 {
            let sz = maxalign(tuple_size(d));
            newitem = d[..sz].to_vec();
            d = &d[sz..];
            if postingoff != 0 {
                let oposting = item(&op[..], newitemoff - 1).to_vec();
                nposting = Some(swap_posting(&mut newitem, &oposting, postingoff)?);
            }
        }
        let hikey = &d[..maxalign(tuple_size(d))];
        let mut lp = new_page();
        pageinit(&mut lp[..]);
        lp[SPECIAL..].copy_from_slice(&op[SPECIAL..]);
        let add = |lp: &mut [u8], t: &[u8], n: &mut u16| {
            let ok = add_item(lp, t, t.len(), *n);
            *n += 1;
            if ok {
                Ok(())
            } else {
                Err(fail("failed to add item to left page after split"))
            }
        };
        let mut n = P_HIKEY;
        add(&mut lp[..], hikey, &mut n)?;
        let mut off = first_data_key(&op[..]);
        while off < firstright {
            if postingoff != 0 && off == newitemoff - 1 {
                add(&mut lp[..], nposting.as_deref().unwrap(), &mut n)?;
                off += 1;
                continue;
            }
            if newitemonleft && off == newitemoff {
                add(&mut lp[..], &newitem, &mut n)?;
            }
            add(&mut lp[..], item(&op[..], off), &mut n)?;
            off += 1;
        }
        if newitemonleft && off == newitemoff {
            add(&mut lp[..], &newitem, &mut n)?;
        }
        op.copy_from_slice(&lp[..]);
        set_flags(
            &mut op[..],
            BTP_INCOMPLETE_SPLIT | if isleaf { BTP_LEAF } else { 0 },
        );
        set_next(&mut op[..], rightblk);
        set_cycleid(&mut op[..], 0);
    }
    if sblk != P_NONE
        && let Some(sp) = redo.page(r, 2)?
    {
        set_prev(&mut sp[..], rightblk);
    }
    Ok(())
}

fn newroot(redo: &mut Redo, r: &Rec) -> Result<()> {
    // xl_btree_newroot {rootblk, level}
    let level = u32_at(&r.main, 4);
    if let Some(p) = redo.page(r, 0)? {
        pageinit(&mut p[..]);
        set_flags(&mut p[..], BTP_ROOT | if level == 0 { BTP_LEAF } else { 0 });
        set_prev(&mut p[..], P_NONE);
        set_next(&mut p[..], P_NONE);
        set_level(&mut p[..], level);
        set_cycleid(&mut p[..], 0);
        if level > 0 {
            restore_page(&mut p[..], data(r, 0))?;
        }
    }
    if level > 0 {
        clear_incomplete_split(redo, r, 1)?;
    }
    restore_meta(redo, r, 2)
}

/// `btree_xlog_dedup`: merge the items of each logged interval
/// (`baseoff`, `nitems`) into a posting list, as `_bt_dedup_pass` did.
fn dedup(redo: &mut Redo, r: &Rec) -> Result<()> {
    let nint = u16_at(&r.main, 0) as usize;
    let d = data(r, 0);
    let interval = |k: usize| (u16_at(d, 4 * k), u16_at(d, 4 * k + 2) as usize);
    let Some(p) = redo.page(r, 0)? else {
        return Ok(());
    };
    let mut st = super::insert::Dedup::new(MAX_ITEM_SIZE);
    let (minoff, maxoff) = (first_data_key(&p[..]), page::max_offset(&p[..]));
    let mut np = new_page();
    pageinit(&mut np[..]);
    np[SPECIAL..].copy_from_slice(&p[SPECIAL..]);
    if !is_rightmost(&p[..]) {
        let hk = item(&p[..], P_HIKEY);
        if !add_item(&mut np[..], hk, hk.len(), P_HIKEY) {
            return Err(fail("deduplication failed to add highkey"));
        }
    }
    let mut baseoff = minoff;
    for off in minoff..=maxoff {
        let t = item(&p[..], off);
        if off == minoff {
            st.start_pending(t);
        } else if st.nintervals < nint
            && interval(st.nintervals).0 == baseoff
            && st.nitems < interval(st.nintervals).1
        {
            if !st.save_htid(t) {
                return Err(fail(
                    "deduplication failed to add heap tid to pending posting list",
                ));
            }
        } else {
            st.finish_pending(&mut np[..])?;
            st.start_pending(t);
            baseoff = off;
        }
    }
    st.finish_pending(&mut np[..])?;
    let f = opaque_flags(&np[..]);
    set_flags(&mut np[..], f & !BTP_HAS_GARBAGE);
    p.copy_from_slice(&np[..]);
    Ok(())
}

/// `btree_xlog_delete` / `btree_xlog_vacuum`: posting lists lose some
/// TIDs (`btree_xlog_updates`), whole items go (`PageIndexMultiDelete`).
fn delete(redo: &mut Redo, r: &Rec, vacuum: bool) -> Result<()> {
    // xl_btree_vacuum {ndeleted, nupdated}; xl_btree_delete has
    // snapshotConflictHorizon first.
    let at = if vacuum { 0 } else { 4 };
    let (ndeleted, nupdated) = (
        u16_at(&r.main, at) as usize,
        u16_at(&r.main, at + 2) as usize,
    );
    let d = data(r, 0);
    let Some(p) = redo.page(r, 0)? else {
        return Ok(());
    };
    let deleted: Vec<u16> = (0..ndeleted).map(|i| u16_at(d, 2 * i)).collect();
    let mut upd = 2 * (ndeleted + nupdated);
    for i in 0..nupdated {
        let off = u16_at(d, 2 * (ndeleted + i));
        // xl_btree_update {ndeletedtids, offsets into the posting list}
        let n = u16_at(d, upd) as usize;
        let gone: Vec<usize> = (0..n)
            .map(|k| u16_at(d, upd + 2 + 2 * k) as usize)
            .collect();
        upd += 2 + 2 * n;
        let orig = item(&p[..], off).to_vec();
        let keep: Vec<Tid> = (0..nposting(&orig))
            .filter(|k| !gone.contains(k))
            .map(|k| posting_tid(&orig, k))
            .collect();
        let t = form_posting(&orig, &keep);
        if !overwrite_item(&mut p[..], off, &t) {
            return Err(fail("failed to update partially dead item"));
        }
    }
    if !deleted.is_empty() {
        delete_items(&mut p[..], &deleted);
    }
    let f = opaque_flags(&p[..]);
    set_flags(&mut p[..], f & !BTP_HAS_GARBAGE);
    if vacuum {
        set_cycleid(&mut p[..], 0);
    }
    Ok(())
}

/// A half-dead leaf (`_bt_pageinit` + the dummy high key pointing at the
/// subtree's top parent, `BTreeTupleSetTopParent`).
fn halfdead_leaf(p: &mut [u8], prev: u32, next: u32, topparent: u32) -> Result<()> {
    pageinit(p);
    set_prev(p, prev);
    set_next(p, next);
    set_level(p, 0);
    set_flags(p, BTP_HALF_DEAD | BTP_LEAF);
    set_cycleid(p, 0);
    let mut t = [0u8; 8];
    t[6..8].copy_from_slice(&8u16.to_le_bytes());
    set_tid_block(&mut t, topparent);
    set_natts(&mut t, 0, false);
    if !add_item(p, &t, t.len(), P_HIKEY) {
        return Err(fail("could not add dummy high key to half-dead page"));
    }
    Ok(())
}

/// `btree_xlog_mark_page_halfdead`.
fn mark_page_halfdead(redo: &mut Redo, r: &Rec) -> Result<()> {
    // xl_btree_mark_page_halfdead {poffset, leafblk, leftblk, rightblk, topparent}
    let m = &r.main;
    let poffset = u16_at(m, 0);
    if let Some(p) = redo.page(r, 1)? {
        // The parent: the downlink to the right sibling moves to poffset.
        let rightsib = downlink(item(&p[..], poffset + 1));
        let at = page::item_id(&p[..], poffset).off as usize;
        set_downlink(&mut p[at..], rightsib);
        delete_items(&mut p[..], &[poffset + 1]);
    }
    if let Some(p) = redo.page(r, 0)? {
        halfdead_leaf(&mut p[..], u32_at(m, 8), u32_at(m, 12), u32_at(m, 16))?;
    }
    Ok(())
}

/// `btree_xlog_unlink_page`.
fn unlink_page(redo: &mut Redo, r: &Rec, meta: bool) -> Result<()> {
    // xl_btree_unlink_page {leftsib, rightsib, level, safexid (8-aligned),
    // leafleftsib, leafrightsib, leaftopparent}
    let m = &r.main;
    let (leftsib, rightsib, level) = (u32_at(m, 0), u32_at(m, 4), u32_at(m, 8));
    if leftsib != P_NONE
        && let Some(p) = redo.page(r, 1)?
    {
        set_next(&mut p[..], rightsib);
    }
    if let Some(p) = redo.page(r, 0)? {
        pageinit(&mut p[..]);
        set_prev(&mut p[..], leftsib);
        set_next(&mut p[..], rightsib);
        set_level(&mut p[..], level);
        // BTPageSetDeleted
        let leaf = if level == 0 { BTP_LEAF } else { 0 };
        set_flags(&mut p[..], BTP_DELETED | BTP_HAS_FULLXID | leaf);
        set_lower(&mut p[..], page::HEADER_SIZE + 8);
        set_upper(&mut p[..], SPECIAL);
        p[page::HEADER_SIZE..page::HEADER_SIZE + 8].copy_from_slice(&m[16..24]);
        set_cycleid(&mut p[..], 0);
    }
    if let Some(p) = redo.page(r, 2)? {
        set_prev(&mut p[..], leftsib);
    }
    if r.block(3).is_some()
        && let Some(p) = redo.page(r, 3)?
    {
        halfdead_leaf(&mut p[..], u32_at(m, 24), u32_at(m, 28), u32_at(m, 32))?;
    }
    if meta {
        restore_meta(redo, r, 4)?;
    }
    Ok(())
}

/// `btree_redo`; `false` for a record it doesn't know.
pub fn btree_redo(redo: &mut Redo, r: &Rec) -> Result<bool> {
    match r.op() {
        XLOG_BTREE_INSERT_LEAF => insert(redo, r, true, false, false)?,
        XLOG_BTREE_INSERT_UPPER => insert(redo, r, false, false, false)?,
        XLOG_BTREE_INSERT_META => insert(redo, r, false, true, false)?,
        XLOG_BTREE_SPLIT_L => split(redo, r, true)?,
        XLOG_BTREE_SPLIT_R => split(redo, r, false)?,
        XLOG_BTREE_INSERT_POST => insert(redo, r, true, false, true)?,
        XLOG_BTREE_DEDUP => dedup(redo, r)?,
        XLOG_BTREE_DELETE => delete(redo, r, false)?,
        XLOG_BTREE_VACUUM => delete(redo, r, true)?,
        XLOG_BTREE_NEWROOT => newroot(redo, r)?,
        XLOG_BTREE_MARK_PAGE_HALFDEAD => mark_page_halfdead(redo, r)?,
        XLOG_BTREE_UNLINK_PAGE => unlink_page(redo, r, false)?,
        XLOG_BTREE_UNLINK_PAGE_META => unlink_page(redo, r, true)?,
        XLOG_BTREE_META_CLEANUP => restore_meta(redo, r, 0)?,
        XLOG_BTREE_REUSE_PAGE => {} // hot standby only
        _ => return Ok(false),
    }
    Ok(true)
}
