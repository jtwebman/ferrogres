//! contrib/pg_logicalinspect (pg_logicalinspect.c), on
//! [`Storage::logical_snapshot`](ext::storage::Storage).

use crate::inspect::{boold, i32d, i64d, rows, s, txt};
use ext::array::{Array, Elem};
use ext::{Cx, Datum, Function, Library, Registry, Result, Rows, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "pg_logicalinspect",
    register: |r: &mut Registry| {
        r.add("pg_get_logical_snapshot_meta", Function::WithCxSet(meta));
        r.add("pg_get_logical_snapshot_info", Function::WithCxSet(info));
    },
};

const XID: Elem = Elem {
    typ: 28,
    len: 4,
    byval: true,
    align: b'i',
    delim: b',',
};

// matches contrib/pg_logicalinspect/pg_logicalinspect.c parse_snapshot_filename
fn parse_snapshot_filename(name: &str) -> Result<u64> {
    let bad = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "invalid snapshot file name \"%s\"",
            name
        )
    };
    // sscanf("%X-%X.snap") followed by a round trip that only plain
    // uppercase hex passes
    let (a, rest) = name.split_once('-').ok_or_else(bad)?;
    let b = rest.strip_suffix(".snap").ok_or_else(bad)?;
    let hex = |t: &str| {
        (!t.is_empty() && t.len() <= 8 && t.bytes().all(|c| c.is_ascii_hexdigit()))
            .then(|| u32::from_str_radix(t, 16).ok())
            .flatten()
    };
    let (hi, lo) = (hex(a).ok_or_else(bad)?, hex(b).ok_or_else(bad)?);
    if format!("{hi:X}-{lo:X}.snap") != name {
        return Err(bad());
    }
    Ok((hi as u64) << 32 | lo as u64)
}

fn meta(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let lsn = parse_snapshot_filename(&s(a[0].as_ref().unwrap()))?;
    let f = cx.storage()?.logical_snapshot(lsn)?;
    rows(vec![vec![
        i32d(f.magic as i64),
        i64d(f.checksum as i64),
        i32d(f.version as i64),
    ]])
}

fn xids(v: &[u32]) -> Option<Datum> {
    (!v.is_empty()).then(|| {
        Array::from_items(28, v.iter().map(|&x| Some(Datum::from_oid(x))).collect()).encode(&XID)
    })
}

fn info(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let lsn = parse_snapshot_filename(&s(a[0].as_ref().unwrap()))?;
    let f = cx.storage()?.logical_snapshot(lsn)?;
    let xid = |x: u32| Some(Datum::from_oid(x));
    rows(vec![vec![
        txt(match f.state {
            0 => "start",
            1 => "building",
            2 => "full",
            3 => "consistent",
            _ => "unknown state",
        }),
        xid(f.xmin),
        xid(f.xmax),
        i64d(f.start_decoding_at as i64),
        i64d(f.two_phase_at as i64),
        xid(f.initial_xmin_horizon),
        boold(f.building_full_snapshot),
        boold(f.in_slot_creation),
        i64d(f.last_serialized_snapshot as i64),
        xid(f.next_phase_at),
        i32d(f.committed.len() as i64),
        xids(&f.committed),
        i32d(f.catchange.len() as i64),
        xids(&f.catchange),
    ]])
}
