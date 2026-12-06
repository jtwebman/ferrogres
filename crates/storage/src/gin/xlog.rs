//! GIN replay (src/backend/access/gin/ginxlog.c `gin_redo`) of the
//! records stock writes (ginxlog.h, read at their C offsets). We write
//! none of these ourselves: our GIN pages go as full-page images.

use super::btree::{add_posting_item, leaf_items, leaf_segments, set_data_size};
use super::postinglist::{self, HEADER, seg_size};
use super::*;
use crate::xlogreader::Rec;
use crate::xlogrecovery::Redo;

const CREATE_PTREE: u8 = 0x10;
const INSERT: u8 = 0x20;
const SPLIT: u8 = 0x30;
const VACUUM_PAGE: u8 = 0x40;
const DELETE_PAGE: u8 = 0x50;
const UPDATE_META_PAGE: u8 = 0x60;
const INSERT_LISTPAGE: u8 = 0x70;
const DELETE_LISTPAGE: u8 = 0x80;
const VACUUM_DATA_LEAF_PAGE: u8 = 0x90;

const INSERT_ISDATA: u16 = 0x01;
const INSERT_ISLEAF: u16 = 0x02;
const SPLIT_ROOT: u16 = 0x04;

// ginxlogSegmentAction types
const SEGMENT_DELETE: u8 = 1;
const SEGMENT_INSERT: u8 = 2;
const SEGMENT_REPLACE: u8 = 3;
const SEGMENT_ADDITEMS: u8 = 4;

/// Offset of `GinMetaPageData` in `ginxlogUpdateMeta` (after the 12-byte
/// locator, 8-aligned), and its size.
const UPDATE_META_DATA: usize = 16;
const META_SIZE: usize = 56;

fn failed(what: &'static str) -> errors::PgError {
    error!(sqlstate::INTERNAL_ERROR, "%s", what)
}

/// `BlockIdGetBlockNumber`.
fn block_id(d: &[u8], at: usize) -> u32 {
    (u16_at(d, at) as u32) << 16 | u16_at(d, at + 2) as u32
}

/// Bytes `at..at + n` of a record's data, or the error a short record is.
fn take(d: &[u8], at: usize, n: usize) -> Result<&[u8]> {
    d.get(at..at + n)
        .ok_or_else(|| failed("GIN WAL record is too short"))
}

/// `ginRedoClearIncompleteSplit`.
fn clear_incomplete_split(redo: &mut Redo, r: &Rec, id: u8) -> Result<()> {
    if let Some(p) = redo.page(r, id)? {
        let v = flags(&p[..]) & !GIN_INCOMPLETE_SPLIT;
        set_flags(&mut p[..], v);
    }
    Ok(())
}

/// `ginRedoInsertEntry`: `d` is a `ginxlogInsertEntry`.
fn insert_entry(p: &mut [u8], rel: &RelFileLocator, right: u32, d: &[u8]) -> Result<()> {
    let off = u16_at(take(d, 0, 4)?, 0);
    let in_page = |p: &[u8]| off >= 1 && off <= page::max_offset(p);
    if right != INVALID_BLOCK {
        // update the downlink to the right page after a split
        if !in_page(p) {
            return Err(failed("ginRedoInsertEntry: invalid offset"));
        }
        let at = page::item_id(p, off).off as usize;
        set_downlink(&mut p[at..], right);
    }
    if d[2] != 0 {
        if !in_page(p) {
            return Err(failed("ginRedoInsertEntry: invalid offset"));
        }
        delete_item(p, off);
    }
    let t = &d[4..];
    let sz = tuple_size(take(t, 0, 8)?);
    if sz > t.len() || !nbtree::add_item(p, t, sz, off) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "failed to add item to index page in %u/%u/%u", rel.spc, rel.db, rel.rel
        ));
    }
    Ok(())
}

/// `ginRedoRecompress`: apply the segment actions of the
/// `ginxlogRecompressDataLeaf` at `d` to a leaf data page. The page's
/// segments are taken apart, edited, and put back in one piece (stock
/// edits in place with a copy of the tail: same bytes).
fn recompress(p: &mut [u8], d: &[u8]) -> Result<()> {
    if flags(p) & GIN_COMPRESSED == 0 {
        // A pre-9.4 page: convert to the compressed format first.
        let items = leaf_items(p);
        let seg = if items.is_empty() {
            Vec::new()
        } else {
            postinglist::compress(&items, BLCKSZ).0
        };
        p[DATA_START..DATA_START + seg.len()].copy_from_slice(&seg);
        set_data_size(p, seg.len());
        set_flags(p, flags(p) | GIN_COMPRESSED);
        set_opaque_maxoff(p, 0);
    }
    let mut old: Vec<&[u8]> = Vec::new();
    let mut b = leaf_segments(p);
    while b.len() >= HEADER {
        let n = seg_size(b).min(b.len());
        old.push(&b[..n]);
        b = &b[n..];
    }
    let mut out: Vec<u8> = Vec::new();
    let mut next = 0;
    let nactions = u16_at(take(d, 0, 2)?, 0);
    let mut w = 2;
    for _ in 0..nactions {
        let h = take(d, w, 2)?;
        let (segno, action) = (h[0] as usize, h[1]);
        w += 2;
        if segno < next || segno > old.len() {
            return Err(failed("ginRedoRecompress: invalid segment number"));
        }
        for s in &old[next..segno] {
            out.extend_from_slice(s);
        }
        next = segno;
        let old_seg = || {
            old.get(next)
                .ok_or_else(|| failed("ginRedoRecompress: invalid segment number"))
        };
        match action {
            SEGMENT_DELETE => {
                old_seg()?;
                next += 1;
            }
            SEGMENT_INSERT | SEGMENT_REPLACE => {
                let n = seg_size(take(d, w, HEADER)?);
                out.extend_from_slice(take(d, w, n)?);
                w += n;
                if action == SEGMENT_REPLACE {
                    old_seg()?;
                    next += 1;
                }
            }
            SEGMENT_ADDITEMS => {
                let n = u16_at(take(d, w, 2)?, 0) as usize;
                let raw = take(d, w + 2, 6 * n)?;
                w += 2 + 6 * n;
                let items: Vec<Tid> = (0..n).map(|i| read_tid(raw, 6 * i)).collect();
                let merged = postinglist::merge(&items, &postinglist::decode_all(old_seg()?));
                out.extend_from_slice(&postinglist::compress(&merged, BLCKSZ).0);
                next += 1;
            }
            a => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unexpected GIN leaf action: %u", a as u32
                ));
            }
        }
    }
    for s in &old[next..] {
        out.extend_from_slice(s);
    }
    if DATA_START + out.len() > SPECIAL {
        return Err(failed("ginRedoRecompress: segments do not fit on the page"));
    }
    p[DATA_START..DATA_START + out.len()].copy_from_slice(&out);
    set_data_size(p, out.len());
    Ok(())
}

/// `GinPageDeletePostingItem`.
fn delete_posting_item(p: &mut [u8], off: u16) {
    let maxoff = opaque_maxoff(p);
    if off == 0 || off > maxoff {
        return;
    }
    let at = DATA_START + (off as usize - 1) * POSTING_ITEM;
    let end = DATA_START + maxoff as usize * POSTING_ITEM;
    p.copy_within(at + POSTING_ITEM..end, at);
    set_opaque_maxoff(p, maxoff - 1);
    set_data_size(p, (maxoff as usize - 1) * POSTING_ITEM);
}

/// Append `n` index tuples from `d` at the end of the page (the pending
/// list's `PageAddItem` loops).
fn add_tuples(p: &mut [u8], d: &[u8], n: i32) -> Result<()> {
    let mut at = 0;
    let mut off = page::max_offset(p) + 1;
    for _ in 0..n {
        let sz = tuple_size(take(d, at, 8)?);
        let t = take(d, at, sz)?;
        if sz == 0 || !nbtree::add_item(p, t, sz, off) {
            return Err(failed("failed to add item to index page"));
        }
        at += sz;
        off += 1;
    }
    Ok(())
}

/// `GinInitMetabuffer` + the logged `GinMetaPageData`.
fn put_meta(p: &mut [u8], meta: &[u8]) -> Result<()> {
    init_metapage(p);
    p[page::HEADER_SIZE..page::HEADER_SIZE + META_SIZE].copy_from_slice(take(meta, 0, META_SIZE)?);
    Ok(())
}

pub(crate) fn gin_redo(redo: &mut Redo, r: &Rec) -> Result<bool> {
    let d = &r.main;
    let data0 = r.block(0).map_or(&[][..], |b| &b.data[..]);
    match r.op() {
        CREATE_PTREE => {
            let size = u32_at(take(d, 0, 4)?, 0) as usize;
            let list = take(d, 4, size)?;
            if DATA_START + size > SPECIAL {
                return Err(failed("ginRedoCreatePTree: posting list too big"));
            }
            if let Some(p) = redo.page(r, 0)? {
                init_page(&mut p[..], GIN_DATA | GIN_LEAF | GIN_COMPRESSED);
                p[DATA_START..DATA_START + size].copy_from_slice(list);
                set_data_size(&mut p[..], size);
            }
        }
        INSERT => {
            let fl = u16_at(take(d, 0, 2)?, 0);
            let leaf = fl & INSERT_ISLEAF != 0;
            let mut right = INVALID_BLOCK;
            if !leaf {
                // the left and right child whose split this finishes
                right = block_id(take(d, 2, 8)?, 4);
                clear_incomplete_split(redo, r, 1)?;
            }
            let rel = r.block(0).map(|b| b.rel);
            if let Some(p) = redo.page(r, 0)? {
                let p = &mut p[..];
                if fl & INSERT_ISDATA != 0 {
                    if leaf {
                        recompress(p, data0)?;
                    } else {
                        // ginxlogInsertDataInternal {offset, PostingItem}
                        let x = take(data0, 0, 12)?;
                        let off = u16_at(x, 0);
                        if off == 0 || off > opaque_maxoff(p) + 1 {
                            return Err(failed("ginRedoInsertData: invalid offset"));
                        }
                        if off <= opaque_maxoff(p) {
                            super::btree::set_posting_item_block(p, off, right);
                        }
                        add_posting_item(p, (block_id(x, 2), read_tid(x, 6)), off);
                    }
                } else {
                    insert_entry(p, &rel.unwrap(), right, data0)?;
                }
            }
        }
        SPLIT => {
            let fl = u16_at(take(d, 0, 26)?, 24);
            if fl & INSERT_ISLEAF == 0 {
                clear_incomplete_split(redo, r, 3)?;
            }
            if !redo.restored(0) {
                return Err(failed(
                    "GIN split record did not contain a full-page image of left page",
                ));
            }
            if !redo.restored(1) {
                return Err(failed(
                    "GIN split record did not contain a full-page image of right page",
                ));
            }
            if fl & SPLIT_ROOT != 0 && !redo.restored(2) {
                return Err(failed(
                    "GIN split record did not contain a full-page image of root page",
                ));
            }
        }
        VACUUM_PAGE => {
            if !redo.restored(0) {
                return Err(failed(
                    "replay of gin entry tree page vacuum did not restore the page",
                ));
            }
        }
        VACUUM_DATA_LEAF_PAGE => {
            if let Some(p) = redo.page(r, 0)? {
                recompress(&mut p[..], data0)?;
            }
        }
        DELETE_PAGE => {
            // ginxlogDeletePage {parentOffset, rightLink, deleteXid}
            let x = take(d, 0, 12)?;
            if let Some(p) = redo.page(r, 2)? {
                set_rightlink(&mut p[..], u32_at(x, 4));
            }
            if let Some(p) = redo.page(r, 0)? {
                let v = flags(&p[..]) | GIN_DELETED;
                set_flags(&mut p[..], v);
                p[20..24].copy_from_slice(&x[8..12]); // pd_prune_xid
            }
            if let Some(p) = redo.page(r, 1)? {
                delete_posting_item(&mut p[..], u16_at(x, 0));
            }
        }
        UPDATE_META_PAGE => {
            // ginxlogUpdateMeta {locator, metadata, prevTail, newRightlink, ntuples}
            let x = take(d, 0, UPDATE_META_DATA + META_SIZE + 12)?;
            let at = UPDATE_META_DATA + META_SIZE;
            let (prev_tail, new_right) = (u32_at(x, at), u32_at(x, at + 4));
            let ntuples = u32_at(x, at + 8) as i32;
            if let Some(p) = redo.page(r, 0)? {
                put_meta(&mut p[..], &x[UPDATE_META_DATA..])?;
            }
            if ntuples > 0 {
                let tuples = r.block(1).map_or(&[][..], |b| &b.data[..]);
                if let Some(p) = redo.page(r, 1)? {
                    add_tuples(&mut p[..], tuples, ntuples)?;
                    // one more heap row in the tail page
                    let v = opaque_maxoff(&p[..]) + 1;
                    set_opaque_maxoff(&mut p[..], v);
                }
            } else if prev_tail != INVALID_BLOCK
                && let Some(p) = redo.page(r, 1)?
            {
                set_rightlink(&mut p[..], new_right);
            }
        }
        INSERT_LISTPAGE => {
            // ginxlogInsertListPage {rightlink, ntuples}
            let x = take(d, 0, 8)?;
            let (right, ntuples) = (u32_at(x, 0), u32_at(x, 4) as i32);
            if let Some(p) = redo.page(r, 0)? {
                let p = &mut p[..];
                init_page(p, GIN_LIST);
                set_rightlink(p, right);
                if right == INVALID_BLOCK {
                    // the tail of a sublist
                    set_flags(p, GIN_LIST | GIN_LIST_FULLROW);
                    set_opaque_maxoff(p, 1);
                }
                add_tuples(p, data0, ntuples)?;
            }
        }
        DELETE_LISTPAGE => {
            // ginxlogDeleteListPages {metadata, ndeleted}
            let x = take(d, 0, META_SIZE + 4)?;
            if let Some(p) = redo.page(r, 0)? {
                put_meta(&mut p[..], x)?;
            }
            for i in 0..u32_at(x, META_SIZE) as i32 {
                if let Some(p) = redo.page(r, i as u8 + 1)? {
                    init_page(&mut p[..], GIN_DELETED);
                }
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
