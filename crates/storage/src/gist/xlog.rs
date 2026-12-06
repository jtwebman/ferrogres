//! GiST replay (src/backend/access/gist/gistxlog.c `gist_redo`) of the
//! records stock writes (gistxlog.h, read at their C offsets). We write
//! none of these ourselves: our GiST pages go as full-page images.

use super::*;
use crate::u64_at;
use crate::xlogreader::Rec;
use crate::xlogrecovery::Redo;

const PAGE_UPDATE: u8 = 0x00;
const DELETE: u8 = 0x10;
const PAGE_REUSE: u8 = 0x20;
const PAGE_SPLIT: u8 = 0x30;
const PAGE_DELETE: u8 = 0x60;

fn failed(what: &'static str) -> errors::PgError {
    error!(sqlstate::INTERNAL_ERROR, "%s", what)
}

fn take(d: &[u8], at: usize, n: usize) -> Result<&[u8]> {
    d.get(at..at + n)
        .ok_or_else(|| failed("GiST WAL record is too short"))
}

fn add_failed(sz: usize) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "failed to add item to GiST index page, size %zu bytes", sz
    )
}

/// The index tuples packed one after another in `d`.
fn tuples(mut d: &[u8]) -> Result<Vec<&[u8]>> {
    let mut out = Vec::new();
    while !d.is_empty() {
        let sz = tuple_size(take(d, 0, 8)?);
        if sz == 0 {
            return Err(failed("GiST WAL record holds an empty tuple"));
        }
        out.push(take(d, 0, sz)?);
        d = &d[sz..];
    }
    Ok(out)
}

/// `PageIndexMultiDelete` of the offsets in `raw`.
fn delete_offsets(p: &mut [u8], raw: &[u8]) {
    let mut offs: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    offs.sort_unstable();
    crate::hash::multi_delete(p, &offs);
}

/// `gistRedoClearFollowRight`: also on a page restored from its image (the
/// new NSN isn't in it).
fn clear_follow_right(redo: &mut Redo, r: &Rec, id: u8) -> Result<()> {
    if let Some(p) = redo.page_or_restored(r, id)? {
        set_nsn(&mut p[..], r.end);
        let v = flags(&p[..]) & !F_FOLLOW_RIGHT;
        set_flags(&mut p[..], v);
    }
    Ok(())
}

/// `gistRedoPageUpdateRecord`.
fn page_update(redo: &mut Redo, r: &Rec) -> Result<()> {
    let x = take(&r.main, 0, 4)?;
    let (ntodelete, ntoinsert) = (u16_at(x, 0) as usize, u16_at(x, 2) as usize);
    let data = r.block(0).map_or(&[][..], |b| &b.data[..]);
    if let Some(p) = redo.page(r, 0)? {
        let p = &mut p[..];
        let mut rest = data;
        if ntodelete == 1 && ntoinsert == 1 {
            // one tuple replacing another: PageIndexTupleOverwrite, as
            // gistplacetopage does
            let off = u16_at(take(data, 0, 2)?, 0);
            let t = tuples(&data[2..])?;
            let t = t.first().ok_or_else(|| add_failed(0))?;
            if off == 0 || off > page::max_offset(p) || !nbtree::overwrite_item(p, off, t) {
                return Err(add_failed(t.len()));
            }
            rest = &[];
        } else if ntodelete > 0 {
            delete_offsets(p, take(data, 0, 2 * ntodelete)?);
            rest = &data[2 * ntodelete..];
        }
        for t in tuples(rest)? {
            if !nbtree::add_item(p, t, t.len(), page::max_offset(p) + 1) {
                return Err(add_failed(t.len()));
            }
        }
    }
    // the left child's follow-right, even if the target page is gone
    if r.block(1).is_some() {
        clear_follow_right(redo, r, 1)?;
    }
    Ok(())
}

/// `gistRedoPageSplitRecord`.
fn page_split(redo: &mut Redo, r: &Rec) -> Result<()> {
    // gistxlogPageSplit {origrlink, orignsn, origleaf, npage, markfollowright}
    let x = take(&r.main, 0, 21)?;
    let (origrlink, orignsn) = (u32_at(x, 0), u64_at(x, 8));
    let (origleaf, npage, markfollowright) = (x[16] != 0, u16_at(x, 18), x[20] != 0);
    let mut rootsplit = false;
    for i in 0..npage {
        let id = i as u8 + 1;
        let b = r
            .block(id)
            .ok_or_else(|| failed("gistRedoPageSplitRecord: missing page"))?;
        let blk = b.blk;
        // decodePageSplitRecord: the tuple count, then the tuples
        let n = u32_at(take(&b.data, 0, 4)?, 0) as usize;
        let items: Vec<Vec<u8>> = tuples(&b.data[4..])?
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect();
        if items.len() != n {
            return Err(failed("gistRedoPageSplitRecord: wrong tuple count"));
        }
        let next = r.block(id + 1).map(|b| b.blk);
        if blk == GIST_ROOT_BLKNO {
            rootsplit = true;
        }
        let Some(p) = redo.page(r, id)? else {
            continue;
        };
        let p = &mut p[..];
        init_page(
            p,
            if origleaf && blk != GIST_ROOT_BLKNO {
                F_LEAF
            } else {
                0
            },
        );
        fill_buffer(p, &items)?;
        set_nsn(p, orignsn);
        if blk == GIST_ROOT_BLKNO {
            set_rightlink(p, INVALID_BLOCK);
        } else {
            let last = i == npage - 1;
            set_rightlink(
                p,
                if last {
                    origrlink
                } else {
                    next.unwrap_or(INVALID_BLOCK)
                },
            );
            if !last && !rootsplit && markfollowright {
                set_flags(p, flags(p) | F_FOLLOW_RIGHT);
            }
        }
    }
    if r.block(0).is_some() {
        clear_follow_right(redo, r, 0)?;
    }
    Ok(())
}

pub(crate) fn gist_redo(redo: &mut Redo, r: &Rec) -> Result<bool> {
    match r.op() {
        PAGE_UPDATE => page_update(redo, r)?,
        DELETE => {
            // gistxlogDelete {snapshotConflictHorizon, ntodelete, isCatalogRel, offsets[]}
            let n = u16_at(take(&r.main, 0, 8)?, 4) as usize;
            let offs = take(&r.main, 8, 2 * n)?;
            if let Some(p) = redo.page(r, 0)? {
                delete_offsets(&mut p[..], offs);
                let v = flags(&p[..]) & !F_HAS_GARBAGE;
                set_flags(&mut p[..], v);
            }
        }
        // only a recovery conflict point for hot standby
        PAGE_REUSE => {}
        PAGE_SPLIT => page_split(redo, r)?,
        PAGE_DELETE => {
            // gistxlogPageDelete {deleteXid (full), downlinkOffset}
            let x = take(&r.main, 0, 10)?;
            if let Some(p) = redo.page(r, 0)? {
                // GistPageSetDeleted: GISTDeletedPageContents after the header
                let v = flags(&p[..]) | F_DELETED;
                set_flags(&mut p[..], v);
                page::set_lower(&mut p[..], (page::HEADER_SIZE + 8) as u16);
                p[page::HEADER_SIZE..page::HEADER_SIZE + 8].copy_from_slice(&x[..8]);
            }
            if let Some(p) = redo.page(r, 1)? {
                let off = u16_at(x, 8);
                if off == 0 || off > page::max_offset(&p[..]) {
                    return Err(failed("gistRedoPageDelete: invalid downlink offset"));
                }
                crate::gin::delete_item(&mut p[..], off);
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
