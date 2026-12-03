//! BRIN replay (src/backend/access/brin/brin_xlog.c `brin_redo`) and the
//! record types (brin_xlog.h), read at their C offsets.

use super::*;
use crate::xlogreader::Rec;
use crate::xlogrecovery::Redo;

pub(crate) const CREATE_INDEX: u8 = 0x00;
pub(crate) const INSERT: u8 = 0x10;
pub(crate) const UPDATE: u8 = 0x20;
pub(crate) const SAMEPAGE_UPDATE: u8 = 0x30;
pub(crate) const REVMAP_EXTEND: u8 = 0x40;
pub(crate) const DESUMMARIZE: u8 = 0x50;
const OPMASK: u8 = 0x70;
pub(crate) const INIT_PAGE: u8 = 0x80;

fn failed(what: &'static str) -> errors::PgError {
    error!(sqlstate::INTERNAL_ERROR, "%s", what)
}

/// `brin_xlog_insert_update` for the `xl_brin_insert` at `d`.
fn insert_update(redo: &mut Redo, r: &Rec, d: &[u8]) -> Result<()> {
    let (heap_blk, ppr, off) = (u32_at(d, 0), u32_at(d, 4), u16_at(d, 8));
    let tuple = r.block(0).map(|b| b.data.clone()).unwrap_or_default();
    let regpg = r.block(0).map_or(0, |b| b.blk);
    if let Some(p) = redo.page(r, 0)? {
        if r.info & INIT_PAGE != 0 {
            page_init(&mut p[..], PAGETYPE_REGULAR);
        }
        if page::max_offset(&p[..]) + 1 < off {
            return Err(failed(
                "brin_xlog_insert_update: invalid max offset number",
            ));
        }
        if add_item(&mut p[..], &tuple, off, true).is_none() {
            return Err(failed("brin_xlog_insert_update: failed to add tuple"));
        }
    }
    if let Some(p) = redo.page(r, 1)? {
        set_revmap_ptr(&mut p[..], ppr, heap_blk, Some((regpg, off)));
    }
    Ok(())
}

pub(crate) fn brin_redo(redo: &mut Redo, r: &Rec) -> Result<bool> {
    let d = &r.main;
    match r.info & OPMASK {
        CREATE_INDEX => {
            if let Some(p) = redo.page(r, 0)? {
                meta_init(&mut p[..], u32_at(d, 0), u16_at(d, 4) as u32);
            }
        }
        INSERT => insert_update(redo, r, d)?,
        UPDATE => {
            if let Some(p) = redo.page(r, 2)? {
                delete_no_compact(&mut p[..], u16_at(d, 0))?;
            }
            insert_update(redo, r, &d[4..])?;
        }
        SAMEPAGE_UPDATE => {
            let t = r.block(0).map(|b| b.data.clone()).unwrap_or_default();
            if let Some(p) = redo.page(r, 0)?
                && !overwrite_item(&mut p[..], u16_at(d, 0), &t)
            {
                return Err(failed(
                    "brin_xlog_samepage_update: failed to replace tuple",
                ));
            }
        }
        REVMAP_EXTEND => {
            let target = u32_at(d, 0);
            if let Some(p) = redo.page(r, 0)? {
                set_last_revmap(&mut p[..], target);
            }
            if let Some(p) = redo.page(r, 1)? {
                page_init(&mut p[..], PAGETYPE_REVMAP);
            }
        }
        DESUMMARIZE => {
            let (ppr, heap_blk, off) = (u32_at(d, 0), u32_at(d, 4), u16_at(d, 8));
            if let Some(p) = redo.page(r, 0)? {
                set_revmap_ptr(&mut p[..], ppr, heap_blk, None);
            }
            if let Some(p) = redo.page(r, 1)? {
                delete_no_compact(&mut p[..], off)?;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
