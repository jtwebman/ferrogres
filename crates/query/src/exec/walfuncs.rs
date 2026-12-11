//! WAL file name functions (src/backend/access/transam/xlogfuncs.c:
//! `pg_split_walfile_name`, `pg_walfile_name`, `pg_walfile_name_offset`)
//! and the `pg_control_*` functions (src/backend/utils/misc/pg_controldata.c),
//! the latter from the control file read at startup.

use super::funcs::{FnCx, Native, Rows};
use errors::{Result, error, sqlstate};
use types::Datum;

fn text(s: String) -> Option<Datum> {
    Some(Datum::from_bytes(s.into_bytes()))
}

fn one(row: Vec<Option<Datum>>) -> Result<Rows> {
    Ok(Box::new(std::iter::once(Ok(row))))
}

/// `XLogFileName`.
fn file_name(tli: u32, segno: u64, seg_size: u64) -> String {
    let per_id = 0x1_0000_0000 / seg_size;
    format!("{:08X}{:08X}{:08X}", tli, segno / per_id, segno % per_id)
}

fn seg_geometry(cx: &FnCx) -> Result<(u64, u32)> {
    cx.env()?.xact.cluster().wal_geometry()
}

fn split_walfile_name(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let Some(name) = &a[0] else {
        return one(vec![None, None]);
    };
    let fname = String::from_utf8_lossy(name.as_bytes()).into_owned();
    let up = fname.to_ascii_uppercase();
    // IsXLogFileName
    if up.len() != 24
        || !up
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
    {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid WAL file name \"%s\"",
            fname.as_str()
        ));
    }
    let (seg_size, _) = seg_geometry(cx)?;
    let hex = |r: std::ops::Range<usize>| u64::from_str_radix(&up[r], 16).unwrap();
    let (tli, log, seg) = (hex(0..8), hex(8..16), hex(16..24));
    let segno = log * (0x1_0000_0000 / seg_size) + seg;
    one(vec![
        Some(Datum::from_bytes(types::numeric_in(
            &segno.to_string(),
            -1,
        )?)),
        Some(Datum::from_i64(tli as i64)),
    ])
}

fn walfile_name(
    cx: &FnCx,
    a: &[Option<Datum>],
    offset: bool,
) -> Result<Option<Vec<Option<Datum>>>> {
    let lsn = a[0].as_ref().unwrap().as_i64() as u64;
    let (seg_size, tli) = seg_geometry(cx)?;
    let name = file_name(tli, lsn / seg_size, seg_size);
    Ok(Some(if offset {
        vec![text(name), Some(Datum::from_i32((lsn % seg_size) as i32))]
    } else {
        vec![text(name)]
    }))
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_split_walfile_name" => Native::Set(split_walfile_name),
        // xlogfuncs.c pg_current_wal_insert_lsn, pg_current_wal_flush_lsn
        "pg_current_wal_insert_lsn" => Native::Scalar(|cx, _| {
            let lsn = cx.env()?.xact.cluster().insert_lsn()?;
            Ok(Some(Datum::from_i64(lsn as i64)))
        }),
        "pg_current_wal_flush_lsn" => Native::Scalar(|cx, _| {
            let lsn = cx.env()?.xact.cluster().wal_flush_info()?.0;
            Ok(Some(Datum::from_i64(lsn as i64)))
        }),
        "pg_walfile_name" => {
            Native::Scalar(|cx, a| Ok(walfile_name(cx, a, false)?.and_then(|mut r| r.remove(0))))
        }
        "pg_walfile_name_offset" => Native::Set(|cx, a| match walfile_name(cx, a, true)? {
            Some(r) => one(r),
            None => Ok(Box::new(std::iter::empty())),
        }),
        "pg_control_system" => Native::Set(|cx, _| {
            let c = &cx.env()?.xact.cluster().control;
            one(vec![
                Some(Datum::from_i32(c.pg_control_version as i32)),
                Some(Datum::from_i32(c.catalog_version_no as i32)),
                Some(Datum::from_i64(c.system_identifier as i64)),
                Some(Datum::from_i64(file_mtime(cx, "global/pg_control"))),
            ])
        }),
        "pg_control_checkpoint" => Native::Set(|cx, _| {
            let env = cx.env()?;
            let c = &env.xact.cluster().control;
            let (seg_size, _) = seg_geometry(cx)?;
            let xid = |x: u32| Some(Datum::from_i32(x as i32));
            one(vec![
                Some(Datum::from_i64(c.checkpoint as i64)),
                Some(Datum::from_i64(c.redo as i64)),
                text(file_name(c.timeline, c.redo / seg_size, seg_size)),
                Some(Datum::from_i32(c.timeline as i32)),
                Some(Datum::from_i32(c.timeline as i32)),
                Some(Datum::from_bool(env.guc.guc().bool("full_page_writes"))),
                Some(Datum::from_bool(false)),
                text(format!("{}:{}", c.next_xid >> 32, c.next_xid as u32)),
                Some(Datum::from_oid(c.next_oid)),
                xid(c.next_multi),
                Some(Datum::from_i64(c.next_multi_offset as i64)),
                xid(c.oldest_xid),
                Some(Datum::from_oid(c.oldest_xid_db)),
                xid(c.oldest_active_xid),
                xid(c.oldest_multi),
                Some(Datum::from_oid(c.oldest_multi_db)),
                xid(0),
                xid(0),
                Some(Datum::from_i64(file_mtime(cx, "global/pg_control"))),
            ])
        }),
        "pg_control_recovery" => Native::Set(|_, _| {
            one(vec![
                Some(Datum::from_i64(0)),
                Some(Datum::from_i32(0)),
                Some(Datum::from_i64(0)),
                Some(Datum::from_i64(0)),
                Some(Datum::from_bool(false)),
            ])
        }),
        "pg_control_init" => Native::Set(|cx, _| {
            let (seg_size, _) = seg_geometry(cx)?;
            let c = &cx.env()?.xact.cluster().control;
            let i = |v: i32| Some(Datum::from_i32(v));
            one(vec![
                i(8),
                i(8192),
                i(131072),
                i(8192),
                i(seg_size as i32),
                i(64),
                i(32),
                i(1996),
                i(2048),
                Some(Datum::from_bool(true)),
                i(c.data_checksum_version as i32),
                Some(Datum::from_bool(c.default_char_signedness)),
            ])
        }),
        _ => return None,
    })
}

/// A file's modification time as a timestamptz (microseconds since 2000).
pub(super) fn to_timestamptz(t: std::time::SystemTime) -> i64 {
    let d = t.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (d.as_secs() as i64 - 946_684_800) * 1_000_000 + d.subsec_micros() as i64
}

fn file_mtime(cx: &FnCx, rel: &str) -> i64 {
    cx.env()
        .ok()
        .and_then(|e| {
            std::fs::metadata(e.xact.cluster().smgr.root().join(rel))
                .and_then(|m| m.modified())
                .ok()
        })
        .map_or(0, to_timestamptz)
}
