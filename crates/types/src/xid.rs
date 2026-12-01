//! `xid`, `xid8`, `cid`, `oid8` and `pg_snapshot` (also `txid_snapshot`);
//! matches src/backend/utils/adt/{xid.c,oid8.c,xid8funcs.c}. The functions
//! that need the transaction system (`pg_current_xact_id`, `age`,
//! `pg_xact_status`, `pg_current_snapshot`) are not here.
//!
//! xid and cid are by-value u32, xid8 and oid8 by-value u64. A pg_snapshot
//! datum is `nxip: u32, xmin: u64, xmax: u64, xip: [u64; nxip]` (native
//! little-endian, no padding: the varlena header made the C struct's
//! 8-byte alignment).

use crate::int::{uint32in_subr, uint64in_subr};
use crate::{Result, getarray, is_space};
use errors::{error, sqlstate};

pub fn xidin(s: &str) -> Result<u32> {
    uint32in_subr(s, "xid")
}
pub fn cidin(s: &str) -> Result<u32> {
    uint32in_subr(s, "cid")
}
pub fn xid8in(s: &str) -> Result<u64> {
    uint64in_subr(s, "xid8")
}
pub fn oid8in(s: &str) -> Result<u64> {
    uint64in_subr(s, "oid8")
}
/// xid/cid recv: `pq_getmsgint(4)`.
pub fn u32recv(buf: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(getarray(buf)?))
}
/// xid8/oid8 recv: `pq_getmsgint64`.
pub fn u64recv(buf: &mut &[u8]) -> Result<u64> {
    Ok(u64::from_be_bytes(getarray(buf)?))
}

/// The low 32 bits are a valid xid (`FullTransactionIdIsValid`).
fn fxid_valid(v: u64) -> bool {
    v as u32 != 0
}

/// A pg_snapshot's parts.
pub struct Snapshot {
    pub xmin: u64,
    pub xmax: u64,
    pub xip: Vec<u64>,
}

impl Snapshot {
    pub fn from_bytes(b: &[u8]) -> Snapshot {
        let n = u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
        let u = |i: usize| u64::from_le_bytes(b[4 + 8 * i..12 + 8 * i].try_into().unwrap());
        Snapshot {
            xmin: u(0),
            xmax: u(1),
            xip: (0..n).map(|i| u(i + 2)).collect(),
        }
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = (self.xip.len() as u32).to_le_bytes().to_vec();
        for v in [self.xmin, self.xmax].iter().chain(&self.xip) {
            b.extend(v.to_le_bytes());
        }
        b
    }
}

/// C `strtoull(s, &end, 10)`: blanks, sign, digits (saturating; ERANGE is
/// ignored by the caller); no digits leaves `end` at the start.
fn strtou64_10(s: &[u8]) -> (u64, usize) {
    let mut i = 0;
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    let neg = s.get(i) == Some(&b'-');
    if matches!(s.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let st = i;
    let mut v: u64 = 0;
    let mut over = false;
    while i < s.len() && s[i].is_ascii_digit() {
        match v
            .checked_mul(10)
            .and_then(|v| v.checked_add((s[i] - b'0') as u64))
        {
            Some(x) => v = x,
            None => over = true,
        }
        i += 1;
    }
    if i == st {
        return (0, 0);
    }
    if over {
        return (u64::MAX, i);
    }
    (if neg { v.wrapping_neg() } else { v }, i)
}

/// `pg_snapshot_in` (`parse_snapshot`): `xmin:xmax:xip,...`.
pub fn pg_snapshot_in(str: &str) -> Result<Vec<u8>> {
    let bad = || {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", "pg_snapshot", str
        )
    };
    let s = str.as_bytes();
    let (xmin, e) = strtou64_10(s);
    if s.get(e) != Some(&b':') {
        return Err(bad());
    }
    let mut p = e + 1;
    let (xmax, e) = strtou64_10(&s[p..]);
    if s.get(p + e) != Some(&b':') {
        return Err(bad());
    }
    p += e + 1;
    if !fxid_valid(xmin) || !fxid_valid(xmax) || xmax < xmin {
        return Err(bad());
    }
    let mut snap = Snapshot {
        xmin,
        xmax,
        xip: vec![],
    };
    let mut last = 0u64;
    while p < s.len() {
        let (val, e) = strtou64_10(&s[p..]);
        p += e;
        if val < xmin || val >= xmax || val < last {
            return Err(bad());
        }
        if val != last {
            snap.xip.push(val);
        }
        last = val;
        if s.get(p) == Some(&b',') {
            p += 1;
        } else if p < s.len() {
            return Err(bad());
        }
    }
    Ok(snap.to_bytes())
}

pub fn pg_snapshot_out(b: &[u8]) -> String {
    let s = Snapshot::from_bytes(b);
    let xip: Vec<String> = s.xip.iter().map(u64::to_string).collect();
    format!("{}:{}:{}", s.xmin, s.xmax, xip.join(","))
}

pub fn pg_snapshot_recv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    let bad = || {
        error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid external pg_snapshot data"
        )
    };
    let nxip = i32::from_be_bytes(getarray(buf)?);
    // PG_SNAPSHOT_MAX_NXIP: (MaxAllocSize - offsetof(xip)) / 8
    if !(0..=((0x3fff_ffff - 24) / 8)).contains(&nxip) {
        return Err(bad());
    }
    let xmin = u64recv(buf)?;
    let xmax = u64recv(buf)?;
    if !fxid_valid(xmin) || !fxid_valid(xmax) || xmax < xmin {
        return Err(bad());
    }
    let mut snap = Snapshot {
        xmin,
        xmax,
        xip: vec![],
    };
    let mut last = 0u64;
    for _ in 0..nxip {
        let cur = u64recv(buf)?;
        if cur < last || cur < xmin || xmax < cur {
            return Err(bad());
        }
        if cur != last {
            snap.xip.push(cur);
        }
        last = cur;
    }
    Ok(snap.to_bytes())
}

pub fn pg_snapshot_send(b: &[u8]) -> Vec<u8> {
    let s = Snapshot::from_bytes(b);
    let mut out = (s.xip.len() as u32).to_be_bytes().to_vec();
    for v in [s.xmin, s.xmax].iter().chain(&s.xip) {
        out.extend(v.to_be_bytes());
    }
    out
}

/// `pg_visible_in_snapshot` (`is_visible_fxid`).
pub fn pg_visible_in_snapshot(value: u64, snap: &[u8]) -> bool {
    let s = Snapshot::from_bytes(snap);
    if value < s.xmin {
        true
    } else if value >= s.xmax {
        false
    } else {
        !s.xip.contains(&value)
    }
}

pub fn pg_snapshot_xmin(snap: &[u8]) -> u64 {
    Snapshot::from_bytes(snap).xmin
}
pub fn pg_snapshot_xmax(snap: &[u8]) -> u64 {
    Snapshot::from_bytes(snap).xmax
}
/// `pg_snapshot_xip`'s rows (an SRF).
pub fn pg_snapshot_xip(snap: &[u8]) -> Vec<u64> {
    Snapshot::from_bytes(snap).xip
}
