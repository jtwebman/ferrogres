//! contrib/amcheck (verify_common.c, verify_nbtree.c, verify_gin.c, verify_heapam.c).
//!
//! ponytail: structural checks only (page and line pointer sanity, btree
//! sibling/level links); no key-order, heapallindexed, rootdescend, posting
//! tree or tuple-header/visibility checks. Valid relations pass like stock;
//! upgrade by porting the invariants from the C files.

use super::funcs::{FnCx, Native, Rows};
use super::pageinspect::{Rel, bt_opaque, i64d, item, max_off, open, rows, s, txt};
use errors::{Result, args, error, sqlstate};
use storage::{BLCKSZ, Fork, page};
use types::Datum;

const BTREE_AM_OID: u32 = 403;
const GIN_AM_OID: u32 = 2742;
const BTP_LEAF: u16 = 1;
const BTP_DELETED: u16 = 4;
const BTP_META: u16 = 8;

fn am_name(am: u32) -> &'static str {
    match am {
        403 => "btree",
        405 => "hash",
        783 => "gist",
        2742 => "gin",
        3580 => "brin",
        4000 => "spgist",
        _ => "unknown",
    }
}

/// `amcheck_index_mainfork_expected` and the checks before it in verify_common.c.
fn open_index<'a>(cx: &'a FnCx, a: &[Option<Datum>], am: u32) -> Result<Rel<'a>> {
    let r = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'i' | b'I') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not an index",
            r.name.as_str()
        ));
    }
    if r.relkind == b'I' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "expected index as targets for verification"
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    }
    if r.relam != am {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "expected \"%s\" index as targets for verification",
            am_name(am)
        )
        .detail(
            "Relation \"%s\" is a %s index.",
            args![r.name.as_str(), am_name(r.relam)],
        ));
    }
    Ok(r)
}

/// Line pointers must stay inside the page (`PageGetItemIdCareful`).
fn check_items(r: &Rel, p: &[u8], blk: u32) -> Result<()> {
    for n in 1..=max_off(p) {
        let id = page::item_id(p, n);
        if id.off as usize + id.len as usize > BLCKSZ {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "line pointer points past end of tuple space in index \"%s\"",
                r.name.as_str()
            )
            .detail(
                "Index tid=(%u,%u) lp_off=%u, lp_len=%u lp_flags=%u.",
                args![blk, n as u32, id.off as u32, id.len as u32, id.flags as u32],
            ));
        }
    }
    Ok(())
}

fn bt_check(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let r = open_index(cx, a, BTREE_AM_OID)?;
    let n = r.nblocks(Fork::Main)?;
    if n == 0 {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" lacks a main relation fork",
            r.name.as_str()
        ));
    }
    let meta = storage::nbtree::read_meta(&r.page(Fork::Main, 0)?[..], &r.name)?;
    // Walk each level from the leftmost page, checking the sibling chain
    // (bt_check_level_from_leftmost).
    let (mut blk, mut level) = (meta.root, meta.level);
    loop {
        let first = blk;
        let (mut prev, mut seen, mut down) = (0u32, 0u32, None);
        loop {
            if blk >= n {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "block %u fell off the end of index \"%s\"",
                    blk,
                    r.name.as_str()
                ));
            }
            let p = r.page(Fork::Main, blk)?;
            let o = bt_opaque(&p[..]);
            if o.flags & (BTP_DELETED | BTP_META) == 0 {
                if o.level != level {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "invalid %s page level %u for block %u in index \"%s\"",
                        if level == 0 { "leaf" } else { "internal" },
                        o.level,
                        blk,
                        r.name.as_str()
                    ));
                }
                if blk == first && o.prev != 0 {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "block %u is not leftmost in index \"%s\"",
                        blk,
                        r.name.as_str()
                    ));
                }
                if blk != first && o.prev != prev {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "left link/right link pair in index \"%s\" not in agreement",
                        r.name.as_str()
                    )
                    .detail(
                        "Block=%u left block=%u left link from block=%u.",
                        args![blk, o.prev, prev],
                    ));
                }
                check_items(&r, &p[..], blk)?;
                let m = max_off(&p[..]);
                if down.is_none() && o.flags & BTP_LEAF == 0 && m > 0 {
                    // first data item (skip the high key unless rightmost)
                    let it = item(&p[..], if o.next != 0 { 2.min(m) } else { 1 })?;
                    if it.len() >= 4 {
                        down = Some(u32::from_le_bytes([it[2], it[3], it[0], it[1]]));
                    }
                }
            }
            seen += 1;
            if seen > n {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "circular link chain found in block %u of index \"%s\"",
                    blk,
                    r.name.as_str()
                ));
            }
            if o.next == 0 {
                break;
            }
            prev = blk;
            blk = o.next;
        }
        match down {
            Some(d) if level > 0 => {
                blk = d;
                level -= 1;
            }
            _ => break,
        }
    }
    Ok(None)
}

fn gin_check(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let r = open_index(cx, a, GIN_AM_OID)?;
    for blk in 1..r.nblocks(Fork::Main)? {
        let p = r.page(Fork::Main, blk)?;
        if page::is_new(&p[..]) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "index \"%s\" contains unexpected zero page at block %u",
                r.name.as_str(),
                blk
            ));
        }
        check_items(&r, &p[..], blk)?;
    }
    Ok(None)
}

fn verify_heapam(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    for (i, what) in ["relation", "on_error_stop", "check_toast", "skip"]
        .iter()
        .enumerate()
    {
        if a[i].is_none() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "%s cannot be null", *what
            ));
        }
    }
    let skip = s(a[3].as_ref().unwrap()).to_ascii_lowercase();
    if !matches!(skip.as_str(), "all-visible" | "all-frozen" | "none") {
        return Err(
            error!(sqlstate::INVALID_PARAMETER_VALUE, "invalid skip option").hint(
                "Valid skip options are \"all-visible\", \"all-frozen\", and \"none\".",
                vec![],
            ),
        );
    }
    let r = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'r' | b'm' | b't' | b'S') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot check relation \"%s\"",
            r.name.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    }
    let n = r.nblocks(Fork::Main)?;
    if n == 0 {
        return rows(vec![]);
    }
    let range = |i: usize, what: &str, dflt: u32| -> Result<u32> {
        match &a[i] {
            None => Ok(dflt),
            Some(d) => {
                let v = d.as_i64();
                if v < 0 || v >= n as i64 {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "%s block number must be between 0 and %u",
                        what,
                        n - 1
                    ));
                }
                Ok(v as u32)
            }
        }
    };
    let (first, last) = (range(4, "starting", 0)?, range(5, "ending", n - 1)?);
    let stop = a[1].as_ref().unwrap().as_bool();
    let mut out = vec![];
    let _ring = storage::bufmgr::bulkread_ring();
    'blocks: for blk in first..=last {
        let p = r.page(Fork::Main, blk)?;
        if page::is_new(&p[..]) {
            continue;
        }
        for off in 1..=max_off(&p[..]) {
            let id = page::item_id(&p[..], off);
            if id.flags != page::LP_NORMAL {
                continue;
            }
            let msg = if id.off as usize + id.len as usize > BLCKSZ {
                Some(format!(
                    "line pointer points past end of tuple space (lp_off={}, lp_len={})",
                    id.off, id.len
                ))
            } else if id.len < 23 {
                Some(format!(
                    "line pointer length {} is less than the minimum tuple header size 23",
                    id.len
                ))
            } else {
                None
            };
            if let Some(m) = msg {
                out.push(vec![i64d(blk as i64), i64d(off as i64), None, txt(m)]);
                if stop {
                    break 'blocks;
                }
            }
        }
    }
    rows(out)
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::{Scalar, Set};
    Some(match prosrc {
        "bt_index_check" | "bt_index_parent_check" => Scalar(bt_check),
        "gin_index_check" => Scalar(gin_check),
        "verify_heapam" => Set(verify_heapam),
        _ => return None,
    })
}
