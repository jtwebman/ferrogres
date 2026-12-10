//! contrib/pg_visibility (pg_visibility.c).

use crate::inspect::{
    HEADER_SIZE, LP_DEAD, LP_REDIRECT, LP_UNUSED, PD_ALL_VISIBLE, boold, i64d, is_new, item_id,
    max_off, open, pd_flags, relkind_detail, rows, tid, u16_at, u32_at, xid_precedes,
};
use ext::storage::{BLCKSZ, Fork, Relation, Storage, VacStatus};
use ext::{Cx, Datum, Function, Library, Registry, Result, Rows, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "pg_visibility",
    register,
};

fn register(r: &mut Registry) {
    for (s, f) in [
        ("pg_visibility_map", visibility_map as ext::CxSetFn),
        ("pg_visibility", visibility),
        ("pg_visibility_map_rel", |cx, a| collect(cx, a, false)),
        ("pg_visibility_rel", |cx, a| collect(cx, a, true)),
        ("pg_visibility_map_summary", summary),
        ("pg_check_frozen", |cx, a| corrupt_items(cx, a, false)),
        ("pg_check_visible", |cx, a| corrupt_items(cx, a, true)),
    ] {
        r.add(s, Function::WithCxSet(f));
    }
    r.add("pg_truncate_visibility_map", Function::WithCx(truncate_vm));
}

const VM_ALL_VISIBLE: u8 = 1;
const VM_ALL_FROZEN: u8 = 2;
/// Heap blocks per map page.
const PER_PAGE: u32 = (BLCKSZ - HEADER_SIZE) as u32 * 4;

/// `check_relation_relkind`: `RELKIND_HAS_TABLE_AM`.
fn open_table<'a>(cx: &'a dyn Cx, a: &[Option<Datum>]) -> Result<(&'a dyn Storage, Relation)> {
    let (i, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'r' | b'm' | b't') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" is of wrong relation kind",
            r.name.as_str()
        )
        .detail(relkind_detail(r.relkind), vec![]));
    }
    Ok((i, r))
}

/// `visibilitymap_get_status`.
fn vm_status(i: &dyn Storage, r: &Relation, blk: u32) -> Result<u8> {
    let (map_blk, rest) = (blk / PER_PAGE, blk % PER_PAGE);
    if map_blk >= i.nblocks(r, Fork::Vm)? {
        return Ok(0);
    }
    let p = i.read_page(r, Fork::Vm, map_blk)?;
    Ok((p[HEADER_SIZE + rest as usize / 4] >> ((rest % 4) * 2)) & 3)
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

fn visibility_map(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let (i, r) = open_table(cx, a)?;
    let blk = check_blk(a[1].as_ref().unwrap().as_i64())?;
    let m = vm_status(i, &r, blk)?;
    rows(vec![vec![
        boold(m & VM_ALL_VISIBLE != 0),
        boold(m & VM_ALL_FROZEN != 0),
    ]])
}

fn visibility(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let (i, r) = open_table(cx, a)?;
    let blk = check_blk(a[1].as_ref().unwrap().as_i64())?;
    let m = vm_status(i, &r, blk)?;
    let pd = blk < i.nblocks(&r, Fork::Main)?
        && pd_flags(&i.read_page(&r, Fork::Main, blk)?[..]) & PD_ALL_VISIBLE != 0;
    rows(vec![vec![
        boold(m & VM_ALL_VISIBLE != 0),
        boold(m & VM_ALL_FROZEN != 0),
        boold(pd),
    ]])
}

fn collect(cx: &dyn Cx, a: &[Option<Datum>], pd: bool) -> Result<Rows> {
    let (i, r) = open_table(cx, a)?;
    let mut out = Vec::new();
    for blk in 0..i.nblocks(&r, Fork::Main)? {
        let m = vm_status(i, &r, blk)?;
        let mut row = vec![
            i64d(blk as i64),
            boold(m & VM_ALL_VISIBLE != 0),
            boold(m & VM_ALL_FROZEN != 0),
        ];
        if pd {
            let p = i.read_page(&r, Fork::Main, blk)?;
            row.push(boold(pd_flags(&p[..]) & PD_ALL_VISIBLE != 0));
        }
        out.push(row);
    }
    rows(out)
}

fn summary(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let (i, r) = open_table(cx, a)?;
    let (v, f) = i.vm_count(&r)?;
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
    // HEAP_MOVED: xvac shares t_cid's place
    infomask & 0xC000 != 0 && normal(u32_at(t, 8))
}

// matches contrib/pg_visibility/pg_visibility.c collect_corrupt_items
fn corrupt_items(cx: &dyn Cx, a: &[Option<Datum>], visible: bool) -> Result<Rows> {
    let (i, r) = open_table(cx, a)?;
    let horizon = || i.oldest_nonremovable(&r, true);
    let mut oldest = if visible { horizon()? } else { 0 };
    let mut out = Vec::new();
    for blk in 0..i.nblocks(&r, Fork::Main)? {
        let m = vm_status(i, &r, blk)?;
        let check_frozen = !visible && m & VM_ALL_FROZEN != 0;
        let check_visible = visible && m & VM_ALL_VISIBLE != 0;
        if !check_visible && !check_frozen {
            continue;
        }
        let p = i.read_page(&r, Fork::Main, blk)?;
        let p = &p[..];
        if is_new(p) {
            continue;
        }
        for off in 1..=max_off(p) {
            let id = item_id(p, off);
            if id.flags == LP_UNUSED || id.flags == LP_REDIRECT {
                continue;
            }
            let t = Some(tid(blk, off));
            if id.flags == LP_DEAD {
                out.push(vec![t]);
                continue;
            }
            let o = id.off as usize;
            let raw = &p[o..o + id.len as usize];
            let all_visible = |ox| -> Result<bool> {
                Ok(i.heap_tuple_vacuum(p, blk, off, ox)? == VacStatus::Live
                    && xid_precedes(u32_at(raw, 0), ox))
            };
            if check_visible && !all_visible(oldest)? {
                let again = horizon()?;
                if !xid_precedes(oldest, again) {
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

fn truncate_vm(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (i, r) = open_table(cx, a)?;
    i.truncate_vm(&r)?;
    Ok(Some(Datum::from_word(0)))
}
