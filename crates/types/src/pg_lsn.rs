//! `pg_lsn` (by-value u64); matches src/backend/utils/adt/pg_lsn.c.

use crate::{Result, numeric_add, numeric_in, numeric_pg_lsn, numeric_sub};
use errors::{error, sqlstate};

/// `pg_lsn_in_safe`: `XXXXXXXX/XXXXXXXX`, 1 to 8 hex digits each.
pub fn pg_lsn_in(s: &str) -> Result<u64> {
    let b = s.as_bytes();
    let hex = |b: &[u8]| b.iter().take_while(|c| c.is_ascii_hexdigit()).count();
    let len1 = hex(b);
    let ok1 = (1..=8).contains(&len1) && b.get(len1) == Some(&b'/');
    let len2 = if ok1 { hex(&b[len1 + 1..]) } else { 0 };
    if !ok1 || !(1..=8).contains(&len2) || len1 + 1 + len2 != b.len() {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", "pg_lsn", s
        ));
    }
    let id = u64::from_str_radix(&s[..len1], 16).unwrap();
    let off = u64::from_str_radix(&s[len1 + 1..], 16).unwrap();
    Ok(id << 32 | off)
}

pub fn pg_lsn_out(v: u64) -> String {
    format!("{:X}/{:08X}", v >> 32, v as u32)
}

/// `pg_lsn_mi`: the difference as numeric.
pub fn pg_lsn_mi(a: u64, b: u64) -> Vec<u8> {
    let s = if a < b {
        format!("-{}", b - a)
    } else {
        (a - b).to_string()
    };
    numeric_in(&s, -1).unwrap()
}

fn is_nan(n: &[u8]) -> bool {
    crate::numeric_out(n) == "NaN"
}

pub fn pg_lsn_pli(lsn: u64, nbytes: &[u8]) -> Result<u64> {
    if is_nan(nbytes) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot add NaN to pg_lsn"
        ));
    }
    let num = numeric_in(&lsn.to_string(), -1)?;
    numeric_pg_lsn(&numeric_add(&num, nbytes)?)
}

pub fn pg_lsn_mii(lsn: u64, nbytes: &[u8]) -> Result<u64> {
    if is_nan(nbytes) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot subtract NaN from pg_lsn"
        ));
    }
    let num = numeric_in(&lsn.to_string(), -1)?;
    numeric_pg_lsn(&numeric_sub(&num, nbytes)?)
}
