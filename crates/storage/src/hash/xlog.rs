//! Hash replay (src/backend/access/hash/hash_xlog.c `hash_redo`) and the
//! record types (hash_xlog.h).
//!
//! Blocks registered only for their cleanup lock (`REGBUF_NO_CHANGE`: the
//! primary bucket page of a delete or squeeze on an overflow page) are not
//! touched here: replay takes no locks.

use super::*;
use crate::xlogreader::Rec;
use crate::xlogrecovery::Redo;

pub(crate) const XLOG_HASH_INIT_META_PAGE: u8 = 0x00;
pub(crate) const XLOG_HASH_INIT_BITMAP_PAGE: u8 = 0x10;
pub(crate) const XLOG_HASH_INSERT: u8 = 0x20;
pub(crate) const XLOG_HASH_ADD_OVFL_PAGE: u8 = 0x30;
pub(crate) const XLOG_HASH_SPLIT_ALLOCATE_PAGE: u8 = 0x40;
pub(crate) const XLOG_HASH_SPLIT_PAGE: u8 = 0x50;
pub(crate) const XLOG_HASH_SPLIT_COMPLETE: u8 = 0x60;
pub(crate) const XLOG_HASH_MOVE_PAGE_CONTENTS: u8 = 0x70;
pub(crate) const XLOG_HASH_SQUEEZE_PAGE: u8 = 0x80;
pub(crate) const XLOG_HASH_DELETE: u8 = 0x90;
pub(crate) const XLOG_HASH_SPLIT_CLEANUP: u8 = 0xA0;
pub(crate) const XLOG_HASH_UPDATE_META_PAGE: u8 = 0xB0;
pub(crate) const XLOG_HASH_VACUUM_ONE_PAGE: u8 = 0xC0;

pub(crate) const XLH_SPLIT_META_UPDATE_MASKS: u8 = 1;
pub(crate) const XLH_SPLIT_META_UPDATE_SPLITPOINT: u8 = 2;

fn fail(what: &'static str) -> errors::PgError {
    error!(sqlstate::INTERNAL_ERROR, "%s", what)
}

fn data(r: &Rec, id: u8) -> Vec<u8> {
    r.block(id).map_or(Vec::new(), |b| b.data.clone())
}

fn blkno(r: &Rec, id: u8) -> u32 {
    r.block(id).map_or(INVALID_BLOCK, |b| b.blk)
}

fn with_meta(redo: &mut Redo, r: &Rec, id: u8, f: impl FnOnce(&mut Meta)) -> Result<()> {
    if let Some(p) = redo.page(r, id)? {
        let mut m = Meta::read(&p[..]);
        f(&mut m);
        m.write(&mut p[..]);
    }
    Ok(())
}

/// The offsets then the tuples of a move/squeeze write block.
fn add_tuples(p: &mut [u8], d: &[u8], ntups: usize, what: &'static str) -> Result<()> {
    let mut at = 2 * ntups;
    for i in 0..ntups {
        let t = d.get(at..at + TUPLE_SIZE).ok_or_else(|| fail(what))?;
        if !add_item(p, t, u16_at(d, 2 * i)) {
            return Err(fail(what));
        }
        at += TUPLE_SIZE;
    }
    Ok(())
}

fn offsets(d: &[u8]) -> Vec<u16> {
    d.as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect()
}

/// `hash_xlog_add_ovfl_page`.
fn add_ovfl_page(redo: &mut Redo, r: &Rec) -> Result<()> {
    let bmsize = u16_at(&r.main, 0);
    let found = r.main[2] != 0;
    let (rightblk, leftblk) = (blkno(r, 0), blkno(r, 1));
    let d0 = data(r, 0);
    if let Some(p) = redo.page(r, 0)? {
        initbuf(
            &mut p[..],
            INVALID_BLOCK,
            u32_at(&d0, 0),
            LH_OVERFLOW_PAGE,
            true,
        );
        set_prev(&mut p[..], leftblk);
    }
    if let Some(p) = redo.page(r, 1)? {
        set_next(&mut p[..], rightblk);
    }
    if r.block(2).is_some() {
        let d = data(r, 2);
        if let Some(p) = redo.page(r, 2)? {
            set_bit(&mut p[..], u32_at(&d, 0), true);
        }
    }
    let newmap = r.block(3).is_some();
    if newmap && let Some(p) = redo.page(r, 3)? {
        init_bitmap(&mut p[..], bmsize, true);
    }
    let newmapblk = blkno(r, 3);
    let d4 = data(r, 4);
    with_meta(redo, r, 4, |m| {
        m.firstfree = u32_at(&d4, 0);
        if !found {
            m.spares[m.ovflpoint as usize] += 1;
            if newmap {
                m.mapp[m.nmaps as usize] = newmapblk;
                m.nmaps += 1;
                m.spares[m.ovflpoint as usize] += 1;
            }
        }
    })
}

/// `hash_xlog_split_allocate_page`.
fn split_allocate_page(redo: &mut Redo, r: &Rec) -> Result<()> {
    let m0 = &r.main;
    let (new_bucket, oflag, nflag, flags) = (u32_at(m0, 0), u16_at(m0, 4), u16_at(m0, 6), m0[8]);
    // a restored image has the flags already
    if let Some(p) = redo.page(r, 0)? {
        set_flag(&mut p[..], oflag);
        set_prev(&mut p[..], new_bucket);
    }
    if let Some(p) = redo.page(r, 1)? {
        initbuf(&mut p[..], new_bucket, new_bucket, nflag, true);
    }
    let d = data(r, 2);
    with_meta(redo, r, 2, |m| {
        m.maxbucket = new_bucket;
        let mut at = 0;
        if flags & XLH_SPLIT_META_UPDATE_MASKS != 0 {
            m.lowmask = u32_at(&d, 0);
            m.highmask = u32_at(&d, 4);
            at = 8;
        }
        if flags & XLH_SPLIT_META_UPDATE_SPLITPOINT != 0 {
            m.ovflpoint = u32_at(&d, at);
            m.spares[m.ovflpoint as usize] = u32_at(&d, at + 4);
        }
    })
}

/// `hash_xlog_move_page_contents`.
fn move_page_contents(redo: &mut Redo, r: &Rec) -> Result<()> {
    let ntups = u16_at(&r.main, 0) as usize;
    let d = data(r, 1);
    if let Some(p) = redo.page(r, 1)? {
        add_tuples(
            &mut p[..],
            &d,
            ntups,
            "hash_xlog_move_page_contents: failed to add item to hash index page",
        )?;
    }
    let d = data(r, 2);
    if let Some(p) = redo.page(r, 2)? {
        multi_delete(&mut p[..], &offsets(&d));
    }
    Ok(())
}

/// `hash_xlog_squeeze_page`.
fn squeeze_page(redo: &mut Redo, r: &Rec) -> Result<()> {
    let m0 = &r.main;
    let (prevblk, nextblk, ntups) = (u32_at(m0, 0), u32_at(m0, 4), u16_at(m0, 8) as usize);
    let is_prev = m0[11] != 0;
    if ntups > 0 || is_prev {
        let d = data(r, 1);
        if let Some(p) = redo.page(r, 1)? {
            add_tuples(
                &mut p[..],
                &d,
                ntups,
                "hash_xlog_squeeze_page: failed to add item to hash index page",
            )?;
            if is_prev {
                set_next(&mut p[..], nextblk);
            }
        }
    }
    if let Some(p) = redo.page(r, 2)? {
        pageinit(&mut p[..]);
        set_opaque(
            &mut p[..],
            INVALID_BLOCK,
            INVALID_BLOCK,
            INVALID_BUCKET,
            LH_UNUSED_PAGE,
        );
    }
    if !is_prev
        && r.block(3).is_some()
        && let Some(p) = redo.page(r, 3)?
    {
        set_next(&mut p[..], nextblk);
    }
    if r.block(4).is_some()
        && let Some(p) = redo.page(r, 4)?
    {
        set_prev(&mut p[..], prevblk);
    }
    let d = data(r, 5);
    if let Some(p) = redo.page(r, 5)? {
        set_bit(&mut p[..], u32_at(&d, 0), false);
    }
    if r.block(6).is_some() {
        let d = data(r, 6);
        with_meta(redo, r, 6, |m| m.firstfree = u32_at(&d, 0))?;
    }
    Ok(())
}

/// `hash_xlog_delete`.
fn delete(redo: &mut Redo, r: &Rec) -> Result<()> {
    let clear_dead = r.main[0] != 0;
    let d = data(r, 1);
    if let Some(p) = redo.page(r, 1)? {
        multi_delete(&mut p[..], &offsets(&d));
        if clear_dead {
            clear_flag(&mut p[..], LH_PAGE_HAS_DEAD_TUPLES);
        }
    }
    Ok(())
}

/// `hash_redo`; `false` for a record it doesn't know.
pub fn hash_redo(redo: &mut Redo, r: &Rec) -> Result<bool> {
    let m0 = r.main.clone();
    match r.op() {
        XLOG_HASH_INIT_META_PAGE => {
            if let Some(p) = redo.page(r, 0)? {
                let ffactor = u16_at(&m0, 12);
                init_metapage(&mut p[..], f64_at(&m0, 0), u32_at(&m0, 8), ffactor, true);
            }
        }
        XLOG_HASH_INIT_BITMAP_PAGE => {
            if let Some(p) = redo.page(r, 0)? {
                init_bitmap(&mut p[..], u16_at(&m0, 0), true);
            }
            with_meta(redo, r, 1, |m| {
                m.mapp[m.nmaps as usize] = m.maxbucket + 2;
                m.nmaps += 1;
            })?;
        }
        XLOG_HASH_INSERT => {
            let d = data(r, 0);
            if let Some(p) = redo.page(r, 0)?
                && !add_item(&mut p[..], &d, u16_at(&m0, 0))
            {
                return Err(fail("hash_xlog_insert: failed to add item"));
            }
            with_meta(redo, r, 1, |m| m.ntuples += 1.0)?;
        }
        XLOG_HASH_ADD_OVFL_PAGE => add_ovfl_page(redo, r)?,
        XLOG_HASH_SPLIT_ALLOCATE_PAGE => split_allocate_page(redo, r)?,
        XLOG_HASH_SPLIT_PAGE => {
            // the block always carries its image
            if redo.page(r, 0)?.is_some() {
                return Err(fail("Hash split record did not contain a full-page image"));
            }
        }
        XLOG_HASH_SPLIT_COMPLETE => {
            for (id, f) in [(0, u16_at(&m0, 0)), (1, u16_at(&m0, 2))] {
                if let Some(p) = redo.page(r, id)? {
                    set_flag(&mut p[..], f);
                }
            }
        }
        XLOG_HASH_MOVE_PAGE_CONTENTS => move_page_contents(redo, r)?,
        XLOG_HASH_SQUEEZE_PAGE => squeeze_page(redo, r)?,
        XLOG_HASH_DELETE => delete(redo, r)?,
        XLOG_HASH_SPLIT_CLEANUP => {
            if let Some(p) = redo.page(r, 0)? {
                clear_flag(&mut p[..], LH_BUCKET_NEEDS_SPLIT_CLEANUP);
            }
        }
        XLOG_HASH_UPDATE_META_PAGE => with_meta(redo, r, 0, |m| m.ntuples = f64_at(&m0, 0))?,
        XLOG_HASH_VACUUM_ONE_PAGE => {
            let n = u16_at(&m0, 4) as usize;
            let offs = offsets(m0.get(8..8 + 2 * n).unwrap_or(&[]));
            if let Some(p) = redo.page(r, 0)? {
                multi_delete(&mut p[..], &offs);
                clear_flag(&mut p[..], LH_PAGE_HAS_DEAD_TUPLES);
            }
            with_meta(redo, r, 1, |m| m.ntuples -= n as f64)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn f64_at(d: &[u8], at: usize) -> f64 {
    f64::from_le_bytes(d[at..at + 8].try_into().unwrap())
}
