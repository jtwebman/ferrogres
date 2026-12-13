//! contrib/pg_walinspect (pg_walinspect.c), on the WAL reading of
//! [`Storage`](ext::storage::Storage).

use crate::inspect::{i16d, i64d, rows, txt};
use ext::storage::{Fork, Storage, WalRecord};
use ext::{Cx, Datum, Function, Library, Registry, Result, Rows, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "pg_walinspect",
    register,
};

fn register(r: &mut Registry) {
    for (s, f) in [
        ("pg_get_wal_record_info", record_info as ext::CxSetFn),
        ("pg_get_wal_records_info", records_info),
        ("pg_get_wal_records_info_till_end_of_wal", |cx, a| {
            let end = till_end(cx, a)?;
            records_info_to(cx, a, end)
        }),
        ("pg_get_wal_stats", |cx, a| {
            let end = validate(cx, a)?;
            stats(cx, a, end, a[2].as_ref().unwrap().as_bool())
        }),
        ("pg_get_wal_stats_till_end_of_wal", |cx, a| {
            let end = till_end(cx, a)?;
            stats(cx, a, end, a[1].as_ref().unwrap().as_bool())
        }),
        ("pg_get_wal_block_info", block_info),
    ] {
        r.add(s, Function::WithCxSet(f));
    }
}

fn hi(l: u64) -> u32 {
    (l >> 32) as u32
}
fn lo(l: u64) -> u32 {
    l as u32
}

fn lsn(a: &[Option<Datum>], i: usize) -> u64 {
    a[i].as_ref().unwrap().as_i64() as u64
}

fn lsnd(v: u64) -> Option<Datum> {
    i64d(v as i64)
}

fn i32d(v: u32) -> Option<Datum> {
    Some(Datum::from_i32(v as i32))
}

fn f64d(v: f64) -> Option<Datum> {
    Some(Datum::from_f64(v))
}

fn current_lsn_detail() -> &'static str {
    "Current WAL LSN on the database system is at %X/%08X."
}

/// `ValidateInputLSNs`: the end LSN, capped at the current LSN.
fn validate(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<u64> {
    let (start, end) = (lsn(a, 0), lsn(a, 1));
    let curr = cx.storage()?.wal_flush_lsn()?;
    if start > curr {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "WAL start LSN must be less than current LSN"
        )
        .detail(current_lsn_detail(), ext::args![hi(curr), lo(curr)]));
    }
    if start > end {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "WAL start LSN must be less than end LSN"
        ));
    }
    Ok(end.min(curr))
}

/// The `_till_end_of_wal` variants: the current LSN, if the start isn't past it.
fn till_end(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<u64> {
    let curr = cx.storage()?.wal_flush_lsn()?;
    if lsn(a, 0) > curr {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "WAL start LSN must be less than current LSN"
        )
        .detail(current_lsn_detail(), ext::args![hi(curr), lo(curr)]));
    }
    Ok(curr)
}

fn identify(i: &dyn Storage, r: &WalRecord) -> String {
    match i.wal_identify(r.rmid, r.info) {
        Some(s) => s.to_string(),
        None => format!("UNKNOWN ({:x})", r.info & 0xF0),
    }
}

fn rm_name(i: &dyn Storage, rmid: u8) -> String {
    i.wal_rm_name(rmid).unwrap_or("").to_string()
}

fn fork_name(f: Fork) -> &'static str {
    match f {
        Fork::Main => "main",
        Fork::Fsm => "fsm",
        Fork::Vm => "vm",
        Fork::Init => "init",
    }
}

/// `XLogRecGetBlockRefInfo` (not pretty, detailed format): the text and the
/// FPI length.
fn block_ref(r: &WalRecord) -> (String, u32) {
    let mut s = String::new();
    let mut fpi = 0;
    for (n, b) in r.blocks.iter().enumerate() {
        if n > 0 {
            s.push(' ');
        }
        s += &format!(
            "blkref #{}: rel {}/{}/{} fork {} blk {}",
            b.id,
            b.locator.spc,
            b.locator.db,
            b.locator.rel,
            fork_name(b.fork),
            b.blk
        );
        if let Some(i) = &b.image {
            fpi += i.len;
            let w = if i.apply { "" } else { " for WAL verification" };
            s += &format!(
                " (FPW{w}); hole: offset: {}, length: {}",
                i.hole_offset, i.hole_length
            );
            if i.info & 0x1C != 0 {
                let m = if i.info & 0x04 != 0 {
                    "pglz"
                } else if i.info & 0x08 != 0 {
                    "lz4"
                } else if i.info & 0x10 != 0 {
                    "zstd"
                } else {
                    "unknown"
                };
                let saved = 8192 - i.hole_length - i.len;
                s += &format!(", compression saved: {saved}, method: {m}");
            }
        }
    }
    (s, fpi)
}

/// `GetWALRecordInfo`.
fn record_row(i: &dyn Storage, r: &WalRecord) -> Vec<Option<Datum>> {
    let (refs, fpi) = if r.blocks.is_empty() {
        (None, 0)
    } else {
        let (s, f) = block_ref(r);
        (Some(s), f)
    };
    vec![
        lsnd(r.start),
        lsnd(r.end),
        lsnd(r.prev),
        i32d(r.xid),
        txt(rm_name(i, r.rmid)),
        txt(identify(i, r)),
        i32d(r.total_len),
        i32d(r.main_len),
        i32d(fpi),
        if r.desc.is_empty() {
            None
        } else {
            txt(&r.desc)
        },
        refs.and_then(txt),
    ]
}

// matches pg_walinspect.c pg_get_wal_record_info
fn record_info(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let i = cx.storage()?;
    let start = lsn(a, 0);
    let curr = i.wal_flush_lsn()?;
    if start > curr {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "WAL input LSN must be less than current LSN"
        )
        .detail(current_lsn_detail(), ext::args![hi(curr), lo(curr)]));
    }
    let r = i.wal_records(start, u64::MAX, false)?;
    let Some(r) = r.first() else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "could not read WAL at %X/%08X",
            hi(start),
            lo(start)
        ));
    };
    rows(vec![record_row(i, r)])
}

fn records_info(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let end = validate(cx, a)?;
    records_info_to(cx, a, end)
}

fn records_info_to(cx: &dyn Cx, a: &[Option<Datum>], end: u64) -> Result<Rows> {
    let i = cx.storage()?;
    let recs = i.wal_records(lsn(a, 0), end, false)?;
    rows(recs.iter().map(|r| record_row(i, r)).collect())
}

// matches pg_walinspect.c pg_get_wal_block_info, GetWALBlockInfo
fn block_info(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let end = validate(cx, a)?;
    let show_data = a[2].as_ref().unwrap().as_bool();
    let i = cx.storage()?;
    let mut out = Vec::new();
    for r in i.wal_records(lsn(a, 0), end, show_data)? {
        let (rm, ty) = (rm_name(i, r.rmid), identify(i, &r));
        for b in &r.blocks {
            let flags = b.image.as_ref().map(|im| {
                let mut f = Vec::new();
                if im.info & 0x01 != 0 {
                    f.push("HAS_HOLE");
                }
                if im.apply {
                    f.push("APPLY");
                }
                if im.info & 0x04 != 0 {
                    f.push("COMPRESS_PGLZ");
                }
                if im.info & 0x08 != 0 {
                    f.push("COMPRESS_LZ4");
                }
                if im.info & 0x10 != 0 {
                    f.push("COMPRESS_ZSTD");
                }
                f
            });
            let fpi_info = match flags {
                Some(f) => Some(ext::util::text_array(
                    f.into_iter().map(|s| Some(s.as_bytes().to_vec())).collect(),
                )?),
                None => None,
            };
            out.push(vec![
                lsnd(r.start),
                lsnd(r.end),
                lsnd(r.prev),
                i16d(b.id as u16),
                Some(Datum::from_oid(b.locator.spc)),
                Some(Datum::from_oid(b.locator.db)),
                Some(Datum::from_oid(b.locator.rel)),
                i16d(b.fork as u16),
                i64d(b.blk as i64),
                i32d(r.xid),
                txt(&rm),
                txt(&ty),
                i32d(r.total_len),
                i32d(r.main_len),
                i32d(b.data_len),
                i32d(b.image.as_ref().map_or(0, |im| im.len)),
                fpi_info,
                if r.desc.is_empty() {
                    None
                } else {
                    txt(&r.desc)
                },
                if show_data {
                    b.data.clone().map(Datum::from_bytes)
                } else {
                    None
                },
                if show_data {
                    b.image
                        .as_ref()
                        .and_then(|im| im.page.clone())
                        .map(Datum::from_bytes)
                } else {
                    None
                },
            ]);
        }
    }
    rows(out)
}

/// `FillXLogStatsRow`.
#[allow(clippy::too_many_arguments)]
fn stats_row(
    name: String,
    n: u64,
    total_count: u64,
    rec_len: u64,
    total_rec_len: u64,
    fpi_len: u64,
    total_fpi_len: u64,
    tot_len: u64,
    total_len: u64,
) -> Vec<Option<Datum>> {
    let pct = |v: u64, t: u64| {
        if t != 0 {
            100.0 * v as f64 / t as f64
        } else {
            0.0
        }
    };
    vec![
        txt(name),
        i64d(n as i64),
        f64d(pct(n, total_count)),
        i64d(rec_len as i64),
        f64d(pct(rec_len, total_rec_len)),
        i64d(fpi_len as i64),
        f64d(pct(fpi_len, total_fpi_len)),
        i64d(tot_len as i64),
        f64d(pct(tot_len, total_len)),
    ]
}

/// `RM_MAX_BUILTIN_ID`.
const RM_BUILTIN: usize = 22;

// matches pg_walinspect.c GetWalStats, GetXLogSummaryStats; xlogstats.c XLogRecStoreStats
fn stats(cx: &dyn Cx, a: &[Option<Datum>], end: u64, per_record: bool) -> Result<Rows> {
    let i = cx.storage()?;
    // (count, rec_len, fpi_len) per rmgr and per (rmgr, record type)
    let mut rm = [(0u64, 0u64, 0u64); RM_BUILTIN];
    let mut rec = vec![[(0u64, 0u64, 0u64); 16]; RM_BUILTIN];
    for r in i.wal_records(lsn(a, 0), end, false)? {
        let fpi: u64 = r
            .blocks
            .iter()
            .filter_map(|b| b.image.as_ref())
            .map(|im| im.len as u64)
            .sum();
        let len = r.total_len as u64 - fpi;
        let mut id = (r.info >> 4) as usize;
        if r.rmid == 1 {
            id &= 0x07;
        }
        // (custom resource managers aren't listed)
        let Some(m) = rm.get_mut(r.rmid as usize) else {
            continue;
        };
        for e in [m, &mut rec[r.rmid as usize][id]] {
            e.0 += 1;
            e.1 += len;
            e.2 += fpi;
        }
    }
    let total_count: u64 = rm.iter().map(|e| e.0).sum();
    let total_rec_len: u64 = rm.iter().map(|e| e.1).sum();
    let total_fpi_len: u64 = rm.iter().map(|e| e.2).sum();
    let total_len = total_rec_len + total_fpi_len;
    let mut out = Vec::new();
    for ri in 0..RM_BUILTIN {
        let name = rm_name(i, ri as u8);
        let row = |name: String, e: (u64, u64, u64)| {
            stats_row(
                name,
                e.0,
                total_count,
                e.1,
                total_rec_len,
                e.2,
                total_fpi_len,
                e.1 + e.2,
                total_len,
            )
        };
        if per_record {
            for (rj, e) in rec[ri].iter().enumerate() {
                if e.0 == 0 {
                    continue;
                }
                let id = match i.wal_identify(ri as u8, (rj << 4) as u8) {
                    Some(s) => s.to_string(),
                    None => format!("UNKNOWN ({:x})", rj << 4),
                };
                out.push(row(format!("{name}/{id}"), *e));
            }
        } else {
            out.push(row(name, rm[ri]));
        }
    }

    rows(out)
}
