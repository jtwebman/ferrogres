//! `tid` (ItemPointerData); matches src/backend/utils/adt/tid.c.
//!
//! A datum is 6 bytes: `bi_hi`, `bi_lo`, `ip_posid`, each a native
//! (little-endian) u16, like the C struct.

use crate::{Result, getarray, is_space};
use errors::{error, sqlstate};
use std::cmp::Ordering;

pub fn tid_bytes(block: u32, off: u16) -> [u8; 6] {
    let mut b = [0u8; 6];
    b[0..2].copy_from_slice(&((block >> 16) as u16).to_le_bytes());
    b[2..4].copy_from_slice(&(block as u16).to_le_bytes());
    b[4..6].copy_from_slice(&off.to_le_bytes());
    b
}

/// (block, offset) of a tid datum.
pub fn tid_parts(b: &[u8]) -> (u32, u16) {
    let w = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    (((w(0) as u32) << 16) | w(2) as u32, w(4))
}

/// C `strtoul(s, &end, 10)`: (value, bytes consumed, ERANGE).
fn strtoul10(s: &[u8]) -> (u64, usize, bool) {
    let mut i = 0;
    while s.get(i).copied().is_some_and(is_space) {
        i += 1;
    }
    let neg = s.get(i) == Some(&b'-');
    if matches!(s.get(i), Some(b'-' | b'+')) {
        i += 1;
    }
    let first = i;
    let (mut v, mut erange) = (0u64, false);
    while let Some(d) = s.get(i).and_then(|c| (*c as char).to_digit(10)) {
        match v.checked_mul(10).and_then(|v| v.checked_add(d as u64)) {
            Some(n) => v = n,
            None => erange = true,
        }
        i += 1;
    }
    if i == first {
        // nothing converted: macOS sets errno (EINVAL), glibc does not
        return (0, 0, cfg!(not(target_os = "linux")));
    }
    if erange {
        return (u64::MAX, i, true);
    }
    (if neg { v.wrapping_neg() } else { v }, i, false)
}

pub fn tidin(s: &str) -> Result<[u8; 6]> {
    let bad = || {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", "tid", s
        )
    };
    let b = s.as_bytes();
    let mut coord = [0usize; 2];
    let mut n = 0;
    for (p, &c) in b.iter().enumerate() {
        if n >= 2 || c == b')' {
            break;
        }
        if c == b',' || (c == b'(' && n == 0) {
            coord[n] = p + 1;
            n += 1;
        }
    }
    if n < 2 {
        return Err(bad());
    }
    let (cvt, used, erange) = strtoul10(&b[coord[0]..]);
    if erange || b.get(coord[0] + used) != Some(&b',') {
        return Err(bad());
    }
    let block = cvt as u32;
    if cvt != block as u64 && cvt != block as i32 as i64 as u64 {
        return Err(bad());
    }
    let (cvt, used, erange) = strtoul10(&b[coord[1]..]);
    if erange || b.get(coord[1] + used) != Some(&b')') || cvt > u16::MAX as u64 {
        return Err(bad());
    }
    Ok(tid_bytes(block, cvt as u16))
}

pub fn tidout(b: &[u8]) -> String {
    let (blk, off) = tid_parts(b);
    format!("({blk},{off})")
}

/// 4-byte block, 2-byte offset (`pq_getmsgint`).
pub fn tidrecv(buf: &mut &[u8]) -> Result<[u8; 6]> {
    let blk = u32::from_be_bytes(getarray(buf)?);
    let off = u16::from_be_bytes(getarray(buf)?);
    Ok(tid_bytes(blk, off))
}

pub fn tidsend(b: &[u8]) -> Vec<u8> {
    let (blk, off) = tid_parts(b);
    let mut v = blk.to_be_bytes().to_vec();
    v.extend(off.to_be_bytes());
    v
}

/// `ItemPointerCompare`.
pub fn tidcmp(a: &[u8], b: &[u8]) -> Ordering {
    tid_parts(a).cmp(&tid_parts(b))
}
