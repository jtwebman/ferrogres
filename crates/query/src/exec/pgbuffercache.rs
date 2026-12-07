//! contrib/pg_buffercache (pg_buffercache_pages.c): the pool's descriptors
//! through [`storage::bufmgr::Buffers::buffer_infos`] and friends.

use super::funcs::{FnCx, Native, Rows};
use super::pageinspect::{boold, i16d, i32d, i64d, oidd, open, rows};
use errors::{Result, error, sqlstate};
use types::Datum;

fn superuser(cx: &FnCx, f: &'static str) -> Result<()> {
    if !cx.env()?.superuser {
        return Err(errors::PgError::new(
            errors::Severity::Error,
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to use %s()",
            errors::args![f],
        ));
    }
    Ok(())
}

// matches contrib/pg_buffercache/pg_buffercache_pages.c pg_buffercache_pages
fn pages(cx: &FnCx, _a: &[Option<Datum>]) -> Result<Rows> {
    let infos = cx.env()?.xact.cluster().buffers().buffer_infos();
    let n = if cx.coldefs.is_empty() {
        9
    } else {
        cx.coldefs.len()
    };
    if !cx.coldefs.is_empty() {
        // execSRF.c tupledesc_match against the fixed row type
        let got: Vec<_> = [23, 26, 26, 26, 21, 20, 16, 21, 23][..n.min(9)]
            .iter()
            .map(|&t| storage::Attr {
                name: String::new(),
                typid: t,
                len: 0,
                byval: true,
                align: b'i',
                storage: b'p',
            })
            .collect();
        let want: Vec<_> = cx.coldefs.iter().map(|c| c.1).collect();
        super::record::tupledesc_match(cx.io, &want, &got)?;
    }
    rows(
        infos
            .into_iter()
            .enumerate()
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
fn os_pages(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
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
    let n = cx.env()?.xact.cluster().buffers().nbuffers() as i64;
    let per = storage::BLCKSZ as i64 / 4096;
    rows(
        (0..n * per)
            .map(|p| vec![i32d(p / per + 1), i64d(p), None])
            .collect(),
    )
}

fn summary(cx: &FnCx, _a: &[Option<Datum>]) -> Result<Rows> {
    let (mut used, mut unused, mut dirty, mut pinned, mut total) = (0i64, 0i64, 0i64, 0i64, 0i64);
    for b in cx.env()?.xact.cluster().buffers().buffer_infos() {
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

fn usage_counts(cx: &FnCx, _a: &[Option<Datum>]) -> Result<Rows> {
    let mut c = [[0i64; 3]; 6];
    for b in cx.env()?.xact.cluster().buffers().buffer_infos() {
        let u = &mut c[b.usage as usize];
        u[0] += 1;
        u[1] += b.dirty as i64;
        u[2] += (b.pins > 0) as i64;
    }
    rows(
        c.iter()
            .enumerate()
            .map(|(i, u)| vec![i32d(i as i64), i32d(u[0]), i32d(u[1]), i32d(u[2])])
            .collect(),
    )
}

fn bad_buffer(cx: &FnCx, d: i32) -> Result<usize> {
    if d < 1 || d as usize > cx.env()?.xact.cluster().buffers().nbuffers() {
        return Err(error!(sqlstate::INTERNAL_ERROR, "bad buffer ID: %d", d));
    }
    Ok(d as usize - 1)
}

fn evict(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    superuser(cx, "pg_buffercache_evict")?;
    let i = bad_buffer(cx, a[0].as_ref().unwrap().as_i32())?;
    let c = cx.env()?.xact.cluster();
    let (e, f) = c
        .buffers()
        .evict_buffer(&c.smgr, i)?
        .unwrap_or((false, false));
    rows(vec![vec![boold(e), boold(f)]])
}

/// The relation's shared locator, for the `_relation` functions.
fn shared_rel(cx: &FnCx, a: &[Option<Datum>], f: &'static str) -> Result<storage::RelFileLocator> {
    superuser(cx, f)?;
    let r = open(cx, a[0].as_ref().unwrap().as_oid())?;
    let Some(loc) = r.loc else {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" does not have storage",
            r.name.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    };
    if loc.backend.is_some() {
        return Err(errors::PgError::new(
            errors::Severity::Error,
            sqlstate::FEATURE_NOT_SUPPORTED,
            "relation uses local buffers, %s() is intended to be used for shared buffers only",
            errors::args![f],
        ));
    }
    Ok(loc)
}

fn evict_many(cx: &FnCx, rel: Option<storage::RelFileLocator>) -> Result<Rows> {
    let c = cx.env()?.xact.cluster();
    let (mut ev, mut fl, mut sk) = (0, 0, 0);
    for (i, b) in c.buffers().buffer_infos().iter().enumerate() {
        if b.tag.is_none_or(|t| rel.is_some_and(|r| t.0 != r)) {
            continue;
        }
        let (e, f) = c
            .buffers()
            .evict_buffer(&c.smgr, i)?
            .unwrap_or((false, false));
        if e {
            ev += 1;
        } else {
            sk += 1;
        }
        fl += f as i64;
    }
    rows(vec![vec![i32d(ev), i32d(fl), i32d(sk)]])
}

fn mark_dirty_many(cx: &FnCx, rel: Option<storage::RelFileLocator>) -> Result<Rows> {
    let c = cx.env()?.xact.cluster();
    let (mut d, mut ad, mut sk) = (0, 0, 0);
    for (i, b) in c.buffers().buffer_infos().iter().enumerate() {
        if b.tag.is_none_or(|t| rel.is_some_and(|r| t.0 != r)) {
            continue;
        }
        match c.buffers().mark_dirty_buffer(i).unwrap_or((false, false)) {
            (true, _) => d += 1,
            (_, true) => ad += 1,
            _ => sk += 1,
        }
    }
    rows(vec![vec![i32d(d), i32d(ad), i32d(sk)]])
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::Set;
    Some(match prosrc {
        "pg_buffercache_pages" => Set(pages),
        "pg_buffercache_os_pages" | "pg_buffercache_numa_pages" => Set(os_pages),
        "pg_buffercache_summary" => Set(summary),
        "pg_buffercache_usage_counts" => Set(usage_counts),
        "pg_buffercache_evict" => Set(evict),
        "pg_buffercache_evict_relation" => Set(|cx, a| {
            let l = shared_rel(cx, a, "pg_buffercache_evict_relation")?;
            evict_many(cx, Some(l))
        }),
        "pg_buffercache_evict_all" => Set(|cx, _| {
            superuser(cx, "pg_buffercache_evict_all")?;
            evict_many(cx, None)
        }),
        "pg_buffercache_mark_dirty" => Set(|cx, a| {
            superuser(cx, "pg_buffercache_mark_dirty")?;
            let i = bad_buffer(cx, a[0].as_ref().unwrap().as_i32())?;
            let r = cx.env()?.xact.cluster().buffers().mark_dirty_buffer(i);
            let (d, ad) = r.unwrap_or((false, false));
            rows(vec![vec![boold(d), boold(ad)]])
        }),
        "pg_buffercache_mark_dirty_relation" => Set(|cx, a| {
            let l = shared_rel(cx, a, "pg_buffercache_mark_dirty_relation")?;
            mark_dirty_many(cx, Some(l))
        }),
        "pg_buffercache_mark_dirty_all" => Set(|cx, _| {
            superuser(cx, "pg_buffercache_mark_dirty_all")?;
            mark_dirty_many(cx, None)
        }),
        _ => return None,
    })
}
