//! contrib/pgstattuple (pgstattuple.c, pgstatindex.c, pgstatapprox.c).

use crate::inspect::{
    HEADER_SIZE, LP_NORMAL, bt_opaque, exact_free, i32d, i64d, is_dead, is_new, item_id, max_off,
    open, open_name, relkind_detail, rows, special_size, u16_at, u32_at, u64_at,
};
use ext::storage::{BLCKSZ, Fork, Relation, Storage, VacStatus};
use ext::{Cx, Datum, Function, Library, Oid, Registry, Result, Rows, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "pgstattuple",
    register,
};

fn register(r: &mut Registry) {
    let set: [(&'static str, ext::CxSetFn); 7] = [
        ("pgstattuple", |cx, a| {
            let (i, r) = open_name(cx, a[0].as_ref().unwrap())?;
            pgstat_relation(i, r)
        }),
        ("pgstattuplebyid", |cx, a| {
            let (i, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
            pgstat_relation(i, r)
        }),
        ("pgstatindex", |cx, a| {
            let (i, r) = open_name(cx, a[0].as_ref().unwrap())?;
            pgstatindex_impl(i, r)
        }),
        ("pgstatindexbyid", |cx, a| {
            let (i, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
            pgstatindex_impl(i, r)
        }),
        ("pgstatginindex", pgstatginindex),
        ("pgstathashindex", pgstathashindex),
        ("pgstattuple_approx", pgstattuple_approx),
    ];
    for (s, f) in set {
        r.add(s, Function::WithCxSet(f));
    }
    let scalar: [(&'static str, ext::CxFn); 2] = [
        ("pg_relpages", |cx, a| {
            let (i, r) = open_name(cx, a[0].as_ref().unwrap())?;
            pg_relpages_impl(i, r)
        }),
        ("pg_relpagesbyid", |cx, a| {
            let (i, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
            pg_relpages_impl(i, r)
        }),
    ];
    for (s, f) in scalar {
        r.add(s, Function::WithCx(f));
    }
    // the 1.5 entry points (no superuser check; the grants decide)
    for (s, f) in [
        ("pgstattuple_v1_5", "pgstattuple"),
        ("pgstattuplebyid_v1_5", "pgstattuplebyid"),
        ("pgstatindex_v1_5", "pgstatindex"),
        ("pgstatindexbyid_v1_5", "pgstatindexbyid"),
        ("pgstatginindex_v1_5", "pgstatginindex"),
        ("pgstattuple_approx_v1_5", "pgstattuple_approx"),
    ] {
        r.add(
            s,
            Function::WithCxSet(set.iter().find(|x| x.0 == f).unwrap().1),
        );
    }
    r.add("pg_relpages_v1_5", Function::WithCx(scalar[0].1));
    r.add("pg_relpagesbyid_v1_5", Function::WithCx(scalar[1].1));
}

const HEAP_TABLE_AM_OID: Oid = 2;
const BTREE_AM_OID: Oid = 403;
const GIN_AM_OID: Oid = 2742;
const GIST_AM_OID: Oid = 783;
const HASH_AM_OID: Oid = 405;

// hash.h page types (`hasho_flag & LH_PAGE_TYPE`)
const LH_UNUSED_PAGE: u16 = 0;
const LH_OVERFLOW_PAGE: u16 = 1;
const LH_BUCKET_PAGE: u16 = 2;
const LH_BITMAP_PAGE: u16 = 4;

/// `HashPageOpaqueData.hasho_flag`.
fn hash_flag(p: &[u8]) -> u16 {
    u16_at(p, BLCKSZ - 16 + 12)
}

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

// matches contrib/pgstattuple/pgstattuple.c pgstat_heap
fn pgstat_heap(i: &dyn Storage, r: &Relation) -> Result<Rows> {
    if r.relkind != b'S' && r.relam != HEAP_TABLE_AM_OID {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    let mut st = Stat::default();
    let n = i.nblocks(r, Fork::Main)?;
    for blk in 0..n {
        let p = i.read_page(r, Fork::Main, blk)?;
        let p = &p[..];
        st.free_space += exact_free(p);
        if is_new(p) {
            continue;
        }
        for off in 1..=max_off(p) {
            let id = item_id(p, off);
            if id.flags != LP_NORMAL {
                continue;
            }
            if i.heap_tuple_dirty(p, blk, off)? {
                st.tuple_len += id.len as u64;
                st.tuple_count += 1;
            } else {
                st.dead_tuple_len += id.len as u64;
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
        let len = item_id(p, i).len as u64;
        if is_dead(p, i) {
            st.dead_tuple_count += 1;
            st.dead_tuple_len += len;
        } else {
            st.tuple_count += 1;
            st.tuple_len += len;
        }
    }
}

fn pgstat_index(i: &dyn Storage, r: &Relation, f: impl Fn(&mut Stat, &[u8])) -> Result<Stat> {
    let mut st = Stat::default();
    let n = i.nblocks(r, Fork::Main)?;
    for blk in 1..n {
        let p = i.read_page(r, Fork::Main, blk)?;
        if is_new(&p[..]) {
            st.free_space += BLCKSZ as u64;
        } else {
            f(&mut st, &p[..]);
        }
    }
    st.table_len = n as u64 * BLCKSZ as u64;
    Ok(st)
}

// matches pgstattuple.c pgstat_relation
fn pgstat_relation(i: &dyn Storage, r: Relation) -> Result<Rows> {
    if matches!(r.relkind, b'r' | b't' | b'm' | b'S') {
        return pgstat_heap(i, &r);
    }
    if r.relkind == b'i' {
        not_valid(&r)?;
        let st = match r.relam {
            BTREE_AM_OID => pgstat_index(i, &r, |st, p| {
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
            HASH_AM_OID => pgstat_index(i, &r, |st, p| {
                if special_size(p) == 16 {
                    match hash_flag(p) & 0x0F {
                        LH_UNUSED_PAGE => st.free_space += BLCKSZ as u64,
                        LH_BUCKET_PAGE | LH_OVERFLOW_PAGE => index_page(st, p, 1, max_off(p)),
                        _ => {}
                    }
                }
            })?,
            GIST_AM_OID => pgstat_index(i, &r, |st, p| {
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
    .detail(relkind_detail(r.relkind), vec![]))
}

fn not_valid(r: &Relation) -> Result<()> {
    if r.index.is_some_and(|x| !x.valid) {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "index \"%s\" is not valid",
            r.name.as_str()
        ));
    }
    Ok(())
}

// matches pgstatindex.c pgstatindex_impl
fn pgstatindex_impl(i: &dyn Storage, r: Relation) -> Result<Rows> {
    if r.relkind != b'i' || r.relam != BTREE_AM_OID {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" is not a btree index",
            r.name.as_str()
        ));
    }
    not_valid(&r)?;
    let meta = i.read_page(&r, Fork::Main, 0)?;
    let m = HEADER_SIZE;
    let (version, level, root) = (
        u32_at(&meta[..], m + 4),
        u32_at(&meta[..], m + 12),
        u32_at(&meta[..], m + 8),
    );
    let n = i.nblocks(&r, Fork::Main)?;
    let (mut internal, mut leaf, mut empty, mut deleted) = (0u64, 0u64, 0u64, 0u64);
    let (mut max_avail, mut free, mut frags) = (0u64, 0u64, 0u64);
    for blk in 1..n {
        let p = i.read_page(&r, Fork::Main, blk)?;
        let p = &p[..];
        let o = bt_opaque(p);
        if o.flags & 4 != 0 {
            deleted += 1;
        } else if o.flags & (4 | 16) != 0 {
            empty += 1;
        } else if o.flags & 1 != 0 {
            max_avail += (u16_at(p, 16) as usize - HEADER_SIZE) as u64;
            free += exact_free(p);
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

fn pg_relpages_impl(i: &dyn Storage, r: Relation) -> Result<Option<Datum>> {
    if !matches!(r.relkind, b'r' | b'i' | b'S' | b't' | b'm') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot get page count of relation \"%s\"",
            r.name.as_str()
        )
        .detail(relkind_detail(r.relkind), vec![]));
    }
    Ok(i64d(i.nblocks(&r, Fork::Main)? as i64))
}

fn pgstatginindex(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let (i, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if r.relkind != b'i' || r.relam != GIN_AM_OID {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" is not a GIN index",
            r.name.as_str()
        ));
    }
    not_valid(&r)?;
    let p = i.read_page(&r, Fork::Main, 0)?;
    let m = HEADER_SIZE;
    rows(vec![vec![
        i32d(u32_at(&p[..], m + 48) as i64),
        i32d(u32_at(&p[..], m + 12) as i64),
        i64d(u64_at(&p[..], m + 16) as i64),
    ]])
}

// matches pgstatindex.c pgstathashindex
fn pgstathashindex(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let (i, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if r.relkind != b'i' || r.relam != HASH_AM_OID {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" is not a hash index",
            r.name.as_str()
        ));
    }
    not_valid(&r)?;
    let meta = i.read_page(&r, Fork::Main, 0)?;
    let version = u32_at(&meta[..], HEADER_SIZE + 4);
    // HashMetaPageData.hashm_bsize
    let bsize = u16_at(&meta[..], HEADER_SIZE + 18) as u64;
    let n = i.nblocks(&r, Fork::Main)?;
    let (mut bucket, mut ovfl, mut bitmap, mut unused) = (0u64, 0u64, 0u64, 0u64);
    let (mut live, mut dead, mut free) = (0i64, 0i64, 0u64);
    for blk in 1..n {
        let p = i.read_page(&r, Fork::Main, blk)?;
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
            let flag = hash_flag(p);
            let ty = flag & 0x0F;
            if ty == LH_BUCKET_PAGE || ty == LH_OVERFLOW_PAGE {
                if ty == LH_BUCKET_PAGE {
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
            } else if ty == LH_BITMAP_PAGE {
                bitmap += 1;
            } else if ty == LH_UNUSED_PAGE {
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

// matches pgstatapprox.c pgstattuple_approx_internal
fn pgstattuple_approx(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let (i, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'r' | b'm' | b't') {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "relation \"%s\" is of wrong relation kind",
            r.name.as_str()
        )
        .detail(relkind_detail(r.relkind), vec![]));
    }
    if r.relam != HEAP_TABLE_AM_OID {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    // ponytail: every page is read (no all-visible shortcut through the VM
    // and FSM), so the counts are exact and scanned_percent is 100.
    let oldest = i.oldest_nonremovable(&r, false)?;
    let mut st = Stat::default();
    let n = i.nblocks(&r, Fork::Main)?;
    for blk in 0..n {
        let p = i.read_page(&r, Fork::Main, blk)?;
        let p = &p[..];
        st.free_space += exact_free(p);
        if is_new(p) || max_off(p) == 0 {
            continue;
        }
        for off in 1..=max_off(p) {
            let id = item_id(p, off);
            if id.flags != LP_NORMAL {
                continue;
            }
            match i.heap_tuple_vacuum(p, blk, off, oldest)? {
                VacStatus::Live | VacStatus::DeleteInProgress => {
                    st.tuple_len += id.len as u64;
                    st.tuple_count += 1;
                }
                _ => {
                    st.dead_tuple_len += id.len as u64;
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
