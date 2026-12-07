//! contrib/pgstattuple (pgstattuple.c, pgstatindex.c, pgstatapprox.c).

use super::funcs::{FnCx, Native, Rows};
use super::pageinspect::{
    Rel, bt_opaque, i32d, i64d, is_dead, is_new, max_off, open, open_name, rows, special_size,
    u16_at, u32_at, u64_at,
};
use errors::{Result, error, sqlstate};
use storage::{BLCKSZ, Fork, Oid, page};
use types::Datum;

const BTREE_AM_OID: Oid = 403;
const GIN_AM_OID: Oid = 2742;
const GIST_AM_OID: Oid = 783;
const HASH_AM_OID: Oid = 405;

#[derive(Default)]
struct Stat {
    table_len: u64,
    tuple_count: u64,
    tuple_len: u64,
    dead_tuple_count: u64,
    dead_tuple_len: u64,
    free_space: u64,
}

/// `%.2f` through the column's input function.
fn pct2(v: f64) -> Option<Datum> {
    let s = format!("{v:.2}");
    Some(Datum::from_f64(s.parse().unwrap_or(f64::NAN)))
}

fn build(st: &Stat) -> Result<Rows> {
    let p = |n: u64| {
        if st.table_len == 0 {
            0.0
        } else {
            100.0 * n as f64 / st.table_len as f64
        }
    };
    rows(vec![vec![
        i64d(st.table_len as i64),
        i64d(st.tuple_count as i64),
        i64d(st.tuple_len as i64),
        pct2(p(st.tuple_len)),
        i64d(st.dead_tuple_count as i64),
        i64d(st.dead_tuple_len as i64),
        pct2(p(st.dead_tuple_len)),
        i64d(st.free_space as i64),
        pct2(p(st.free_space)),
    ]])
}

/// `PageGetExactFreeSpace`.
fn exact_free(p: &[u8]) -> u64 {
    let (lo, up) = (u16_at(p, 12) as i64, u16_at(p, 14) as i64);
    (up - lo).max(0) as u64
}

fn other_temp(cx: &FnCx, r: &Rel) -> Result<()> {
    // (only our own session's temp tables resolve to a locator)
    let _ = (cx, r);
    Ok(())
}

fn pgstat_heap(cx: &FnCx, r: &Rel) -> Result<Rows> {
    if r.relkind != b'S' && r.relam != 2 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    let x = cx.env()?.xact;
    let mut st = Stat::default();
    let n = r.nblocks(Fork::Main)?;
    for blk in 0..n {
        let p = r.page(Fork::Main, blk)?;
        st.free_space += exact_free(&p[..]);
        if is_new(&p[..]) {
            continue;
        }
        for off in 1..=max_off(&p[..]) {
            let id = page::item_id(&p[..], off);
            if id.flags != page::LP_NORMAL {
                continue;
            }
            let (o, l) = (id.off as usize, id.len as usize);
            let t = storage::heap::HeapTuple::parse(p[o..o + l].to_vec(), (blk, off), id.off)?;
            if storage::heap::satisfies_dirty(&t, x)?.is_some() {
                st.tuple_len += l as u64;
                st.tuple_count += 1;
            } else {
                st.dead_tuple_len += l as u64;
                st.dead_tuple_count += 1;
            }
        }
    }
    st.table_len = n as u64 * BLCKSZ as u64;
    build(&st)
}

fn index_page(st: &mut Stat, p: &[u8], minoff: u16, maxoff: u16) {
    st.free_space += exact_free(p);
    for i in minoff..=maxoff {
        let len = page::item_id(p, i).len as u64;
        if is_dead(p, i) {
            st.dead_tuple_count += 1;
            st.dead_tuple_len += len;
        } else {
            st.tuple_count += 1;
            st.tuple_len += len;
        }
    }
}

fn pgstat_index(r: &Rel, start: u32, f: impl Fn(&mut Stat, &[u8])) -> Result<Stat> {
    let mut st = Stat::default();
    let n = r.nblocks(Fork::Main)?;
    for blk in start..n {
        let p = r.page(Fork::Main, blk)?;
        if is_new(&p[..]) {
            st.free_space += BLCKSZ as u64;
        } else {
            f(&mut st, &p[..]);
        }
    }
    st.table_len = n as u64 * BLCKSZ as u64;
    Ok(st)
}

fn pgstat_relation(cx: &FnCx, r: Rel) -> Result<Rows> {
    other_temp(cx, &r)?;
    if matches!(r.relkind, b'r' | b't' | b'm' | b'S') {
        return pgstat_heap(cx, &r);
    }
    if r.relkind == b'i' {
        not_valid(cx, &r, r.relid)?;
        let st = match r.relam {
            BTREE_AM_OID => pgstat_index(&r, 1, |st, p| {
                if special_size(p) == 16 {
                    let o = bt_opaque(p);
                    if o.flags & (4 | 16) != 0 {
                        st.free_space += BLCKSZ as u64;
                    } else if o.flags & 1 != 0 {
                        let first = if o.next == 0 { 1 } else { 2 };
                        index_page(st, p, first, max_off(p));
                    }
                }
            })?,
            HASH_AM_OID => pgstat_index(&r, 1, |st, p| {
                if special_size(p) == 16 {
                    match storage::hash::flag(p) & 0x0F {
                        storage::hash::LH_UNUSED_PAGE => st.free_space += BLCKSZ as u64,
                        storage::hash::LH_BUCKET_PAGE | storage::hash::LH_OVERFLOW_PAGE => {
                            index_page(st, p, 1, max_off(p))
                        }
                        _ => {}
                    }
                }
            })?,
            GIST_AM_OID => pgstat_index(&r, 1, |st, p| {
                if special_size(p) == 16 && u16_at(p, BLCKSZ - 4) & 1 != 0 {
                    index_page(st, p, 1, max_off(p));
                }
            })?,
            am => {
                let err = match am {
                    GIN_AM_OID => "gin index",
                    4000 => "spgist index",
                    3580 => "brin index",
                    _ => "unknown index",
                };
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "index \"%s\" (%s) is not supported",
                    r.name.as_str(),
                    err
                ));
            }
        };
        return build(&st);
    }
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "cannot get tuple-level statistics for relation \"%s\"",
        r.name.as_str()
    )
    .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]))
}

fn pgstattuple(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    pgstat_relation(cx, open_name(cx, a[0].as_ref().unwrap())?)
}

fn pgstattuplebyid(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    pgstat_relation(cx, open(cx, a[0].as_ref().unwrap().as_oid())?)
}

fn not_valid(cx: &FnCx, r: &Rel, relid: Oid) -> Result<()> {
    if cx.io.cat.index(relid).is_some_and(|i| !i.indisvalid) {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "index \"%s\" is not valid",
            r.name.as_str()
        ));
    }
    Ok(())
}

fn pgstatindex_impl(cx: &FnCx, relid: Oid) -> Result<Rows> {
    let r = open(cx, relid)?;
    if r.relkind != b'i' || r.relam != BTREE_AM_OID {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" is not a btree index",
            r.name.as_str()
        ));
    }
    not_valid(cx, &r, relid)?;
    let meta = r.page(Fork::Main, 0)?;
    let m = page::HEADER_SIZE;
    let (version, level, root) = (
        u32_at(&meta[..], m + 4),
        u32_at(&meta[..], m + 12),
        u32_at(&meta[..], m + 8),
    );
    let n = r.nblocks(Fork::Main)?;
    let (mut internal, mut leaf, mut empty, mut deleted) = (0u64, 0u64, 0u64, 0u64);
    let (mut max_avail, mut free, mut frags) = (0u64, 0u64, 0u64);
    for blk in 1..n {
        let p = r.page(Fork::Main, blk)?;
        let o = bt_opaque(&p[..]);
        if o.flags & 4 != 0 {
            deleted += 1;
        } else if o.flags & (4 | 16) != 0 {
            empty += 1;
        } else if o.flags & 1 != 0 {
            max_avail += (u16_at(&p[..], 16) as usize - page::HEADER_SIZE) as u64;
            free += exact_free(&p[..]);
            leaf += 1;
            if o.next != 0 && o.next < blk {
                frags += 1;
            }
        } else {
            internal += 1;
        }
    }
    let density = if max_avail > 0 {
        pct2(100.0 - free as f64 / max_avail as f64 * 100.0)
    } else {
        Some(Datum::from_f64(f64::NAN))
    };
    let frag = if leaf > 0 {
        pct2(frags as f64 / leaf as f64 * 100.0)
    } else {
        Some(Datum::from_f64(f64::NAN))
    };
    rows(vec![vec![
        i32d(version as i64),
        i32d(level as i64),
        i64d(((1 + leaf + internal + deleted + empty) * BLCKSZ as u64) as i64),
        i64d(root as i64),
        i64d(internal as i64),
        i64d(leaf as i64),
        i64d(empty as i64),
        i64d(deleted as i64),
        density,
        frag,
    ]])
}

fn pg_relpages_impl(r: Rel) -> Result<Option<Datum>> {
    if !matches!(r.relkind, b'r' | b'i' | b'S' | b't' | b'm') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot get page count of relation \"%s\"",
            r.name.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    }
    Ok(i64d(r.nblocks(Fork::Main)? as i64))
}

fn pgstatginindex(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let relid = a[0].as_ref().unwrap().as_oid();
    let r = open(cx, relid)?;
    if r.relkind != b'i' || r.relam != GIN_AM_OID {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" is not a GIN index",
            r.name.as_str()
        ));
    }
    not_valid(cx, &r, relid)?;
    let p = r.page(Fork::Main, 0)?;
    let m = page::HEADER_SIZE;
    rows(vec![vec![
        i32d(u32_at(&p[..], m + 48) as i64),
        i32d(u32_at(&p[..], m + 12) as i64),
        i64d(u64_at(&p[..], m + 16) as i64),
    ]])
}

fn pgstathashindex(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    use storage::hash as hs;
    let relid = a[0].as_ref().unwrap().as_oid();
    let r = open(cx, relid)?;
    if r.relkind != b'i' || r.relam != HASH_AM_OID {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" is not a hash index",
            r.name.as_str()
        ));
    }
    not_valid(cx, &r, relid)?;
    let meta = r.page(Fork::Main, 0)?;
    let version = u32_at(&meta[..], page::HEADER_SIZE + 4);
    let bsize = hs::Meta::read(&meta[..]).bsize as u64;
    let n = r.nblocks(Fork::Main)?;
    let (mut bucket, mut ovfl, mut bitmap, mut unused) = (0u64, 0u64, 0u64, 0u64);
    let (mut live, mut dead, mut free) = (0i64, 0i64, 0u64);
    for blk in 1..n {
        let p = r.page(Fork::Main, blk)?;
        let p = &p[..];
        if is_new(p) {
            unused += 1;
        } else if special_size(p) != 16 {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "index \"%s\" contains corrupted page at block %u",
                r.name.as_str(),
                blk
            ));
        } else {
            let flag = hs::flag(p);
            let ty = flag & 0x0F;
            if ty == hs::LH_BUCKET_PAGE || ty == hs::LH_OVERFLOW_PAGE {
                if ty == hs::LH_BUCKET_PAGE {
                    bucket += 1;
                } else {
                    ovfl += 1;
                }
                for off in 1..=max_off(p) {
                    if is_dead(p, off) {
                        dead += 1;
                    } else {
                        live += 1;
                    }
                }
                free += exact_free(p);
            } else if ty == hs::LH_BITMAP_PAGE {
                bitmap += 1;
            } else if ty == hs::LH_UNUSED_PAGE {
                unused += 1;
            } else {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "unexpected page type 0x%04X in HASH index \"%s\" block %u",
                    flag as u32,
                    r.name.as_str(),
                    blk
                ));
            }
        }
    }
    free += unused * bsize;
    let total = (n as u64).wrapping_sub(bitmap + 1).wrapping_mul(bsize);
    let pct = if total == 0 {
        0.0
    } else {
        100.0 * free as f64 / total as f64
    };
    rows(vec![vec![
        i32d(version as i64),
        i64d(bucket as i64),
        i64d(ovfl as i64),
        i64d(bitmap as i64),
        i64d(unused as i64),
        i64d(live),
        i64d(dead),
        Some(Datum::from_f64(pct)),
    ]])
}

fn pgstattuple_approx(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    use storage::heap::VacStatus;
    let r = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'r' | b'm' | b't') {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "relation \"%s\" is of wrong relation kind",
            r.name.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    }
    if r.relam != 2 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    // ponytail: every page is read (no all-visible shortcut through the VM
    // and FSM), so the counts are exact and scanned_percent is 100.
    let c = r.cluster;
    // GetOldestNonRemovableTransactionId(rel)
    let top = cx.env()?.xact.top_xid_if_any().unwrap_or(0);
    let oldest = (r.loc).map_or_else(
        || c.oldest_nonremovable(None, None),
        |l| c.removable_horizon(l, top),
    );
    let mut st = Stat::default();
    let n = r.nblocks(Fork::Main)?;
    for blk in 0..n {
        let p = r.page(Fork::Main, blk)?;
        let p = &p[..];
        st.free_space += exact_free(p);
        if is_new(p) || max_off(p) == 0 {
            continue;
        }
        for off in 1..=max_off(p) {
            let id = page::item_id(p, off);
            if id.flags != page::LP_NORMAL {
                continue;
            }
            let (o, l) = (id.off as usize, id.len as usize);
            let t = storage::heap::HeapTuple::parse(p[o..o + l].to_vec(), (blk, off), id.off)?;
            match storage::heap::satisfies_vacuum(&t, c, oldest)? {
                VacStatus::Live | VacStatus::DeleteInProgress => {
                    st.tuple_len += l as u64;
                    st.tuple_count += 1;
                }
                _ => {
                    st.dead_tuple_len += l as u64;
                    st.dead_tuple_count += 1;
                }
            }
        }
    }
    st.table_len = n as u64 * BLCKSZ as u64;
    let f = |v: u64| {
        if n == 0 {
            0.0
        } else {
            100.0 * v as f64 / st.table_len as f64
        }
    };
    rows(vec![vec![
        i64d(st.table_len as i64),
        Some(Datum::from_f64(if n == 0 { 0.0 } else { 100.0 })),
        i64d(st.tuple_count as i64),
        i64d(st.tuple_len as i64),
        Some(Datum::from_f64(f(st.tuple_len))),
        i64d(st.dead_tuple_count as i64),
        i64d(st.dead_tuple_len as i64),
        Some(Datum::from_f64(f(st.dead_tuple_len))),
        i64d(st.free_space as i64),
        Some(Datum::from_f64(f(st.free_space))),
    ]])
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::{Scalar, Set};
    Some(match prosrc {
        "pgstattuple" | "pgstattuple_v1_5" => Set(pgstattuple),
        "pgstattuplebyid" | "pgstattuplebyid_v1_5" => Set(pgstattuplebyid),
        "pgstatindex" | "pgstatindex_v1_5" => Set(|cx, a| {
            let id = super::regproc::input(
                cx.io,
                2205,
                &String::from_utf8_lossy(a[0].as_ref().unwrap().as_bytes()),
            )?;
            pgstatindex_impl(cx, id)
        }),
        "pgstatindexbyid" | "pgstatindexbyid_v1_5" => {
            Set(|cx, a| pgstatindex_impl(cx, a[0].as_ref().unwrap().as_oid()))
        }
        "pg_relpages" | "pg_relpages_v1_5" => {
            Scalar(|cx, a| pg_relpages_impl(open_name(cx, a[0].as_ref().unwrap())?))
        }
        "pg_relpagesbyid" | "pg_relpagesbyid_v1_5" => {
            Scalar(|cx, a| pg_relpages_impl(open(cx, a[0].as_ref().unwrap().as_oid())?))
        }
        "pgstatginindex" | "pgstatginindex_v1_5" => Set(pgstatginindex),
        "pgstathashindex" => Set(pgstathashindex),
        "pgstattuple_approx" | "pgstattuple_approx_v1_5" => Set(pgstattuple_approx),
        _ => return None,
    })
}
