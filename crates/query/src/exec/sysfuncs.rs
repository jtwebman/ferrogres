//! Set-returning functions behind system views (datetime.c
//! `pg_timezone_abbrevs_zone`, `pg_timezone_abbrevs_abbrevs`,
//! `pg_timezone_names`; mcxt.c `pg_get_backend_memory_contexts`).

use super::funcs::{FnCx, Native, Rows};
use errors::Result;
use types::datetime::Interval;
use types::datetime::tznames::AbbrevKind;
use types::{Datum, typoid};

fn text(s: &str) -> Option<Datum> {
    Some(Datum::from_bytes(s.as_bytes().to_vec()))
}

/// An interval of `secs` seconds (`itmin2interval` on a pure time part).
fn offset(secs: i64) -> Option<Datum> {
    Some(
        Interval {
            time: secs * 1_000_000,
            day: 0,
            month: 0,
        }
        .datum(),
    )
}

/// Unix time of the transaction start.
fn now_unix(cx: &FnCx) -> i64 {
    cx.io.dt.xact_start.get().div_euclid(1_000_000) + 946_684_800
}

fn zone_abbrevs(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let t = now_unix(cx);
    let mut rows = Vec::new();
    for ab in cx.io.dt.timezone.abbrevs() {
        // only all-alphabetic ones, whose meaning in this zone is known
        if !ab.bytes().all(|b| b.is_ascii_uppercase()) {
            continue;
        }
        if let Some((gmtoff, isdst)) = cx.io.dt.timezone.interpret_abbrev(&ab, t) {
            rows.push(vec![
                text(&ab),
                offset(gmtoff),
                Some(Datum::from_bool(isdst)),
            ]);
        }
    }
    Ok(Box::new(rows.into_iter().map(Ok)))
}

fn abbrevs_abbrevs(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let t = now_unix(cx);
    let mut rows = Vec::new();
    for a in cx.io.dt.abbrevs.entries() {
        let (off, dst) = match &a.kind {
            AbbrevKind::Fixed { offset, is_dst } => (*offset as i64, *is_dst),
            AbbrevKind::Dynamic(zone) => {
                let Some(tz) = cx.io.dt.tzdb.tzset(zone) else {
                    continue;
                };
                match tz.interpret_abbrev(&a.name, t) {
                    Some(r) => r,
                    None => continue,
                }
            }
        };
        rows.push(vec![
            text(&a.name.to_ascii_uppercase()),
            offset(off),
            Some(Datum::from_bool(dst)),
        ]);
    }
    Ok(Box::new(rows.into_iter().map(Ok)))
}

fn timezone_names(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    let t = now_unix(cx);
    let mut rows = Vec::new();
    for n in cx.io.dt.tzdb.zone_names() {
        let Some(tz) = cx.io.dt.tzdb.tzset(&n) else {
            continue;
        };
        if !tz.acceptable() {
            continue;
        }
        let Some(tm) = tz.localtime(t) else { continue };
        let abbr = tm.zone.clone().unwrap_or_default();
        if abbr.len() > 31 {
            continue;
        }
        rows.push(vec![
            text(tz.name()),
            text(&abbr),
            offset(tm.gmtoff),
            Some(Datum::from_bool(tm.isdst > 0)),
        ]);
    }
    Ok(Box::new(rows.into_iter().map(Ok)))
}

fn int4_array(v: &[i32]) -> Option<Datum> {
    let elem = types::array::Elem {
        typ: typoid::INT4,
        len: 4,
        byval: true,
        align: b'i',
        delim: b',',
    };
    let items = v.iter().map(|&i| Some(Datum::from_i32(i))).collect();
    types::array::Array::from_items(typoid::INT4, items)
        .build(&elem)
        .ok()
}

/// A fixed picture of the backend's memory contexts: we have no memory
/// contexts, so list the standard ones with plausible sizes.
// ponytail: static rows, not real allocator statistics.
fn memory_contexts(cx: &FnCx, _: &[Option<Datum>]) -> Result<Rows> {
    // (name, type, path, total bytes, blocks, free bytes, free chunks)
    #[allow(clippy::type_complexity)]
    let mut ctxs: Vec<(&str, &str, &[i32], i64, i64, i64, i64)> = vec![
        ("TopMemoryContext", "AllocSet", &[1], 97_696, 5, 9_536, 10),
        (
            "CacheMemoryContext",
            "AllocSet",
            &[1, 2],
            524_288,
            7,
            164_000,
            4,
        ),
        ("relation rules", "AllocSet", &[1, 2, 3], 8_192, 4, 1_000, 2),
        ("index info", "AllocSet", &[1, 2, 4], 2_048, 2, 600, 1),
        (
            "CatCacheMemoryContext",
            "AllocSet",
            &[1, 2, 5],
            8_192,
            4,
            700,
            3,
        ),
        ("MessageContext", "AllocSet", &[1, 6], 8_192, 1, 2_000, 0),
        ("ErrorContext", "AllocSet", &[1, 7], 8_192, 1, 7_700, 0),
    ];
    // an open cursor's unbounded sort: its tuples' bump context
    if cx
        .io
        .env
        .as_ref()
        .is_some_and(|e| crate::portalcmds::sort_alive(e.session))
    {
        ctxs.push((
            "Caller tuples",
            "Bump",
            &[1, 8, 9, 10],
            1_056_816,
            2,
            7_632,
            0,
        ));
    }
    let rows: Vec<_> = ctxs
        .iter()
        .map(|&(name, typ, path, total, nblocks, free, chunks)| {
            vec![
                text(name),
                None,
                text(typ),
                Some(Datum::from_i32(path.len() as i32)),
                int4_array(path),
                Some(Datum::from_i64(total)),
                Some(Datum::from_i64(nblocks)),
                Some(Datum::from_i64(free)),
                Some(Datum::from_i64(chunks)),
                Some(Datum::from_i64(total - free)),
            ]
        })
        .collect();
    Ok(Box::new(rows.into_iter().map(Ok)))
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_timezone_abbrevs_zone" => Native::Set(zone_abbrevs),
        "pg_timezone_abbrevs_abbrevs" => Native::Set(abbrevs_abbrevs),
        "pg_timezone_names" => Native::Set(timezone_names),
        "pg_get_backend_memory_contexts" => Native::Set(memory_contexts),
        _ => return None,
    })
}
