//! contrib/pg_buffercache (pg_buffercache_pages.c): the pool's buffer
//! descriptors, evict and mark-dirty.

use crate::inspect::{boold, i16d, i32d, i64d, no_storage, oidd, open, rows};
use ext::storage::{BLCKSZ, Locator, Storage};
use ext::{Cx, Datum, Function, Library, Registry, Result, Rows, args, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "pg_buffercache",
    register,
};

fn register(r: &mut Registry) {
    for (s, f) in [
        ("pg_buffercache_pages", pages as ext::CxSetFn),
        ("pg_buffercache_os_pages", os_pages),
        ("pg_buffercache_numa_pages", os_pages),
        ("pg_buffercache_summary", summary),
        ("pg_buffercache_usage_counts", usage_counts),
        ("pg_buffercache_evict", evict),
        ("pg_buffercache_evict_relation", |cx, a| {
            let l = shared_rel(cx, a, "pg_buffercache_evict_relation")?;
            evict_many(cx, Some(l))
        }),
        ("pg_buffercache_evict_all", |cx, _| {
            superuser(cx, "pg_buffercache_evict_all")?;
            evict_many(cx, None)
        }),
        ("pg_buffercache_mark_dirty", mark_dirty),
        ("pg_buffercache_mark_dirty_relation", |cx, a| {
            let l = shared_rel(cx, a, "pg_buffercache_mark_dirty_relation")?;
            mark_dirty_many(cx, Some(l))
        }),
        ("pg_buffercache_mark_dirty_all", |cx, _| {
            superuser(cx, "pg_buffercache_mark_dirty_all")?;
            mark_dirty_many(cx, None)
        }),
    ] {
        r.add(s, Function::WithCxSet(f));
    }
}

fn superuser(cx: &dyn Cx, f: &'static str) -> Result<()> {
    if !cx.superuser() {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to use %s()", f
        ));
    }
    Ok(())
}

// matches contrib/pg_buffercache/pg_buffercache_pages.c pg_buffercache_pages
fn pages(cx: &dyn Cx, _a: &[Option<Datum>]) -> Result<Rows> {
    const TYPES: [ext::Oid; 9] = [23, 26, 26, 26, 21, 20, 16, 21, 23];
    let infos = cx.storage()?.buffers()?;
    let cols = cx.result_columns()?;
    let n = cols.len();
    if !(8..=9).contains(&n) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "incorrect number of output arguments"
        ));
    }
    // execSRF.c tupledesc_match against the fixed row type
    if let Some((i, c)) = (cols.iter().enumerate()).find(|(i, c)| c.typid != TYPES[*i]) {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "function return row and query-specified return row do not match"
        )
        .detail(
            "Returned type %s at ordinal position %d, but query expects %s.",
            args![
                cx.format_type(TYPES[i], -1),
                (i + 1) as i32,
                cx.format_type(c.typid, -1)
            ],
        ));
    }
    rows(
        (infos.into_iter().enumerate())
            .map(|(i, b)| {
                let mut row = vec![i32d(i as i64 + 1)];
                match b.tag {
                    Some((r, f, blk)) => row.extend([
                        oidd(r.rel),
                        oidd(r.spc),
                        oidd(r.db),
                        i16d(f as u16),
                        i64d(blk as i64),
                        boold(b.dirty),
                        i16d(b.usage as u16),
                        i32d(b.pins as i64),
                    ]),
                    None => row.extend(std::iter::repeat_n(None, 8)),
                }
                row.truncate(n);
                row
            })
            .collect(),
    )
}

// matches pg_buffercache_pages.c pg_buffercache_os_pages_internal
fn os_pages(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let numa = a
        .first()
        .and_then(|d| d.as_ref())
        .is_some_and(|d| d.as_bool());
    if numa {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "libnuma initialization failed or NUMA is not supported on this platform"
        ));
    }
    // ponytail: 4kB OS pages numbered from the first buffer's.
    let n = cx.storage()?.buffers()?.len() as i64;
    let per = BLCKSZ as i64 / 4096;
    rows(
        (0..n * per)
            .map(|p| vec![i32d(p / per + 1), i64d(p), None])
            .collect(),
    )
}

fn summary(cx: &dyn Cx, _a: &[Option<Datum>]) -> Result<Rows> {
    let (mut used, mut unused, mut dirty, mut pinned, mut total) = (0i64, 0i64, 0i64, 0i64, 0i64);
    for b in cx.storage()?.buffers()? {
        if b.tag.is_some() {
            used += 1;
            total += b.usage as i64;
            dirty += b.dirty as i64;
            pinned += (b.pins > 0) as i64;
        } else {
            unused += 1;
        }
    }
    rows(vec![vec![
        i32d(used),
        i32d(unused),
        i32d(dirty),
        i32d(pinned),
        (used > 0).then(|| Datum::from_f64(total as f64 / used as f64)),
    ]])
}

fn usage_counts(cx: &dyn Cx, _a: &[Option<Datum>]) -> Result<Rows> {
    let mut c = [[0i64; 3]; 6];
    for b in cx.storage()?.buffers()? {
        let u = &mut c[b.usage as usize];
        u[0] += 1;
        u[1] += b.dirty as i64;
        u[2] += (b.pins > 0) as i64;
    }
    rows(
        (c.iter().enumerate())
            .map(|(i, u)| vec![i32d(i as i64), i32d(u[0]), i32d(u[1]), i32d(u[2])])
            .collect(),
    )
}

/// The buffer argument as a 0-based index.
fn buffer_arg(i: &dyn Storage, a: &[Option<Datum>]) -> Result<usize> {
    let d = a[0].as_ref().unwrap().as_i32();
    if d < 1 || d as usize > i.buffers()?.len() {
        return Err(error!(sqlstate::INTERNAL_ERROR, "bad buffer ID: %d", d));
    }
    Ok(d as usize - 1)
}

fn evict(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    superuser(cx, "pg_buffercache_evict")?;
    let i = cx.storage()?;
    let (e, f) = i.evict_buffer(buffer_arg(i, a)?)?.unwrap_or((false, false));
    rows(vec![vec![boold(e), boold(f)]])
}

fn mark_dirty(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    superuser(cx, "pg_buffercache_mark_dirty")?;
    let i = cx.storage()?;
    let (d, ad) = (i.mark_buffer_dirty(buffer_arg(i, a)?)?).unwrap_or((false, false));
    rows(vec![vec![boold(d), boold(ad)]])
}

/// The relation's shared locator, for the `_relation` functions.
fn shared_rel(cx: &dyn Cx, a: &[Option<Datum>], f: &'static str) -> Result<Locator> {
    superuser(cx, f)?;
    let (_, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
    let loc = r.locator.ok_or_else(|| no_storage(&r))?;
    if loc.backend.is_some() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "relation uses local buffers, %s() is intended to be used for shared buffers only", f
        ));
    }
    Ok(loc)
}

/// The buffers holding a block of `rel` (any relation's for `None`).
fn held(i: &dyn Storage, rel: Option<Locator>) -> Result<Vec<usize>> {
    Ok((i.buffers()?.iter().enumerate())
        .filter(|(_, b)| b.tag.is_some_and(|t| rel.is_none_or(|r| t.0 == r)))
        .map(|(n, _)| n)
        .collect())
}

fn evict_many(cx: &dyn Cx, rel: Option<Locator>) -> Result<Rows> {
    let i = cx.storage()?;
    let (mut ev, mut fl, mut sk) = (0, 0, 0);
    for n in held(i, rel)? {
        let (e, f) = i.evict_buffer(n)?.unwrap_or((false, false));
        if e {
            ev += 1;
        } else {
            sk += 1;
        }
        fl += f as i64;
    }
    rows(vec![vec![i32d(ev), i32d(fl), i32d(sk)]])
}

fn mark_dirty_many(cx: &dyn Cx, rel: Option<Locator>) -> Result<Rows> {
    let i = cx.storage()?;
    let (mut d, mut ad, mut sk) = (0, 0, 0);
    for n in held(i, rel)? {
        match i.mark_buffer_dirty(n)?.unwrap_or((false, false)) {
            (true, _) => d += 1,
            (_, true) => ad += 1,
            _ => sk += 1,
        }
    }
    rows(vec![vec![i32d(d), i32d(ad), i32d(sk)]])
}
