//! contrib/pg_visibility (pg_visibility.c).

use super::funcs::{FnCx, Native, Rows};
use super::pageinspect::{Rel, boold, i64d, is_new, max_off, open, rows, tid, u16_at, u32_at};
use errors::{Result, error, sqlstate};
use storage::{BLCKSZ, Fork, page};
use types::Datum;

const VM_ALL_VISIBLE: u8 = 1;
const VM_ALL_FROZEN: u8 = 2;
const PER_PAGE: u32 = (BLCKSZ - page::HEADER_SIZE) as u32 * 4;

/// `check_relation_relkind`: `RELKIND_HAS_TABLE_AM`.
fn open_table<'a>(cx: &'a FnCx, a: &[Option<Datum>]) -> Result<Rel<'a>> {
    let r = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'r' | b'm' | b't') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" is of wrong relation kind",
            r.name.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    }
    Ok(r)
}

/// `visibilitymap_get_status`.
pub(super) fn vm_status(r: &Rel, blk: u32) -> Result<u8> {
    let (map_blk, rest) = (blk / PER_PAGE, blk % PER_PAGE);
    if map_blk >= r.nblocks(Fork::Vm)? {
        return Ok(0);
    }
    let p = r.page(Fork::Vm, map_blk)?;
    Ok((p[page::HEADER_SIZE + rest as usize / 4] >> ((rest % 4) * 2)) & 3)
}

fn check_blk(blk: i64) -> Result<u32> {
    if !(0..=0xFFFF_FFFE).contains(&blk) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid block number"
        ));
    }
    Ok(blk as u32)
}

fn visibility_map(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let r = open_table(cx, a)?;
    let blk = check_blk(a[1].as_ref().unwrap().as_i64())?;
    let m = vm_status(&r, blk)?;
    rows(vec![vec![
        boold(m & VM_ALL_VISIBLE != 0),
        boold(m & VM_ALL_FROZEN != 0),
    ]])
}

fn visibility(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let r = open_table(cx, a)?;
    let blk = check_blk(a[1].as_ref().unwrap().as_i64())?;
    let m = vm_status(&r, blk)?;
    let pd = if blk < r.nblocks(Fork::Main)? {
        u16_at(&r.page(Fork::Main, blk)?[..], 10) & page::PD_ALL_VISIBLE != 0
    } else {
        false
    };
    rows(vec![vec![
        boold(m & VM_ALL_VISIBLE != 0),
        boold(m & VM_ALL_FROZEN != 0),
        boold(pd),
    ]])
}

fn collect(cx: &FnCx, a: &[Option<Datum>], pd: bool) -> Result<Rows> {
    let r = open_table(cx, a)?;
    let mut out = Vec::new();
    for blk in 0..r.nblocks(Fork::Main)? {
        let m = vm_status(&r, blk)?;
        let mut row = vec![
            i64d(blk as i64),
            boold(m & VM_ALL_VISIBLE != 0),
            boold(m & VM_ALL_FROZEN != 0),
        ];
        if pd {
            let p = r.page(Fork::Main, blk)?;
            row.push(boold(u16_at(&p[..], 10) & page::PD_ALL_VISIBLE != 0));
        }
        out.push(row);
    }
    rows(out)
}

fn summary(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let r = open_table(cx, a)?;
    let (v, f) = storage::heapam::visibilitymap_count(r.cluster, r.loc.unwrap())?;
    rows(vec![vec![i64d(v as i64), i64d(f as i64)]])
}

/// `heap_tuple_needs_eventual_freeze`.
fn needs_eventual_freeze(t: &[u8]) -> bool {
    let (xmin, xmax, infomask) = (u32_at(t, 0), u32_at(t, 4), u16_at(t, 20));
    let normal = |x: u32| x >= 3;
    let xmin = if infomask & 0x0300 == 0x0300 { 2 } else { xmin };
    if normal(xmin) {
        return true;
    }
    if infomask & 0x0800 == 0 {
        if infomask & 0x1000 != 0 {
            if xmax != 0 {
                return true;
            }
        } else if normal(xmax) {
            return true;
        }
    }
    if infomask & 0xC000 != 0 {
        // HEAP_MOVED: xvac shares t_cid's place
        if normal(u32_at(t, 8)) {
            return true;
        }
    }
    false
}

fn corrupt_items(cx: &FnCx, a: &[Option<Datum>], visible: bool) -> Result<Rows> {
    use storage::heap::{HeapTuple, VacStatus};
    let r = open_table(cx, a)?;
    let c = r.cluster;
    // GetStrictOldestNonRemovableTransactionId: a temporary relation's
    // horizon is only ours (the one on-access pruning set the VM with)
    let loc = r.loc.unwrap();
    let top = cx.env()?.xact.top_xid_if_any().unwrap_or(0);
    let horizon = || c.removable_horizon(loc, top);
    let mut oldest = if visible { horizon() } else { 0 };
    let mut out = Vec::new();
    for blk in 0..r.nblocks(Fork::Main)? {
        let m = vm_status(&r, blk)?;
        let check_frozen = !visible && m & VM_ALL_FROZEN != 0;
        let check_visible = visible && m & VM_ALL_VISIBLE != 0;
        if !check_visible && !check_frozen {
            continue;
        }
        let p = r.page(Fork::Main, blk)?;
        let p = &p[..];
        if is_new(p) {
            continue;
        }
        for off in 1..=max_off(p) {
            let id = page::item_id(p, off);
            if id.flags == page::LP_UNUSED || id.flags == page::LP_REDIRECT {
                continue;
            }
            let t = Some(tid(blk, off));
            if id.flags == page::LP_DEAD {
                out.push(vec![t]);
                continue;
            }
            let (o, l) = (id.off as usize, id.len as usize);
            let raw = &p[o..o + l];
            let ht = HeapTuple::parse(raw.to_vec(), (blk, off), id.off)?;
            let all_visible = |ox| -> Result<bool> {
                Ok(matches!(
                    storage::heap::satisfies_vacuum(&ht, c, ox)?,
                    VacStatus::Live
                ) && storage::xact::xid_precedes(u32_at(raw, 0), ox))
            };
            if check_visible && !all_visible(oldest)? {
                let again = horizon();
                if !storage::xact::xid_precedes(oldest, again) {
                    out.push(vec![t.clone()]);
                } else {
                    oldest = again;
                    if !all_visible(oldest)? {
                        out.push(vec![t.clone()]);
                    }
                }
            }
            if check_frozen && needs_eventual_freeze(raw) {
                out.push(vec![t]);
            }
        }
    }
    rows(out)
}

fn truncate_vm(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let r = open_table(cx, a)?;
    storage::vacuumlazy::truncate_visibility_map(cx.env()?.xact, r.loc.unwrap())?;
    Ok(Some(Datum::ByVal(0)))
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::{Scalar, Set};
    Some(match prosrc {
        "pg_visibility_map" => Set(visibility_map),
        "pg_visibility" => Set(visibility),
        "pg_visibility_map_rel" => Set(|cx, a| collect(cx, a, false)),
        "pg_visibility_rel" => Set(|cx, a| collect(cx, a, true)),
        "pg_visibility_map_summary" => Set(summary),
        "pg_check_frozen" => Set(|cx, a| corrupt_items(cx, a, false)),
        "pg_check_visible" => Set(|cx, a| corrupt_items(cx, a, true)),
        "pg_truncate_visibility_map" => Scalar(truncate_vm),
        _ => return None,
    })
}
