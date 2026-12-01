//! `pg_size_pretty` and `pg_size_bytes`; matches the pure parts of
//! src/backend/utils/adt/dbsize.c.

use crate::{
    Result, int8_numeric, is_space, numeric_abs, numeric_add, numeric_cmp, numeric_div_trunc,
    numeric_in, numeric_int8, numeric_mul, numeric_out, numeric_sub,
};
use errors::{error, sqlstate};
use std::cmp::Ordering;

/// (name, limit, half-round, unit bits)
const UNITS: [(&str, i64, bool, u32); 6] = [
    ("bytes", 10 * 1024, false, 0),
    ("kB", 20 * 1024 - 1, true, 10),
    ("MB", 20 * 1024 - 1, true, 20),
    ("GB", 20 * 1024 - 1, true, 30),
    ("TB", 20 * 1024 - 1, true, 40),
    ("PB", 20 * 1024 - 1, true, 50),
];

/// Bits to divide by between unit `i` and `i + 1`.
fn shift(i: usize) -> u32 {
    let (a, b) = (UNITS[i], UNITS[i + 1]);
    b.3 - a.3 - b.2 as u32 + a.2 as u32
}

pub fn pg_size_pretty(mut size: i64) -> Vec<u8> {
    for (i, &(name, limit, round, _)) in UNITS.iter().enumerate() {
        if i + 1 == UNITS.len() || size.unsigned_abs() < limit as u64 {
            if round {
                size = (size + if size < 0 { -1 } else { 1 }) / 2;
            }
            return format!("{size} {name}").into_bytes();
        }
        size /= 1i64 << shift(i);
    }
    unreachable!()
}

pub fn pg_size_pretty_numeric(size: &[u8]) -> Result<Vec<u8>> {
    let mut size = size.to_vec();
    for (i, &(name, limit, round, _)) in UNITS.iter().enumerate() {
        if i + 1 == UNITS.len()
            || numeric_cmp(&numeric_abs(&size), &int8_numeric(limit)) == Ordering::Less
        {
            if round {
                let one = int8_numeric(1);
                let d = if numeric_cmp(&size, &int8_numeric(0)) != Ordering::Less {
                    numeric_add(&size, &one)?
                } else {
                    numeric_sub(&size, &one)?
                };
                size = numeric_div_trunc(&d, &int8_numeric(2))?;
            }
            return Ok(format!("{} {name}", numeric_out(&size)).into_bytes());
        }
        size = numeric_div_trunc(&size, &int8_numeric(1i64 << shift(i)))?;
    }
    unreachable!()
}

pub fn pg_size_bytes(arg: &[u8]) -> Result<i64> {
    let s = String::from_utf8_lossy(arg);
    let b = s.as_bytes();
    let invalid = || {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid size: \"%s\"",
            s.to_string()
        )
    };
    let mut start = 0;
    while start < b.len() && is_space(b[start]) {
        start += 1;
    }
    let mut end = start;
    if matches!(b.get(end), Some(b'-' | b'+')) {
        end += 1;
    }
    let digits = |end: &mut usize| {
        let s = *end;
        while b.get(*end).is_some_and(u8::is_ascii_digit) {
            *end += 1;
        }
        *end > s
    };
    let mut have = digits(&mut end);
    if b.get(end) == Some(&b'.') {
        end += 1;
        have |= digits(&mut end);
    }
    if !have {
        return Err(invalid());
    }
    // Optional exponent, kept only if strtol would accept digits after it.
    if matches!(b.get(end), Some(b'e' | b'E')) {
        let mut e = end + 1;
        while b.get(e).is_some_and(|&c| is_space(c)) {
            e += 1;
        }
        if matches!(b.get(e), Some(b'-' | b'+')) {
            e += 1;
        }
        if digits(&mut e) {
            end = e;
        }
    }
    let mut num = numeric_in(&s[start..end], -1)?;
    let unit = s[end..].trim_matches(|c: char| c.is_ascii() && is_space(c as u8));
    if !unit.is_empty() {
        let found = UNITS
            .iter()
            .find(|u| u.0.eq_ignore_ascii_case(unit))
            .or_else(|| unit.eq_ignore_ascii_case("B").then_some(&UNITS[0]));
        let Some(&(_, _, _, bits)) = found else {
            return Err(invalid()
                .detail("Invalid size unit: \"%s\".", errors::args![unit])
                .hint(
                    "Valid units are \"bytes\", \"B\", \"kB\", \"MB\", \"GB\", \"TB\", and \"PB\".",
                    vec![],
                ));
        };
        if bits > 0 {
            num = numeric_mul(&int8_numeric(1i64 << bits), &num)?;
        }
    }
    numeric_int8(&num)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(pg_size_pretty(10239), b"10239 bytes");
        assert_eq!(pg_size_pretty(10240), b"10 kB");
        assert_eq!(pg_size_pretty(-10240), b"-10 kB");
        assert_eq!(pg_size_bytes(b" 1.5 GB ").unwrap(), 1610612736);
        assert_eq!(pg_size_bytes(b"1e2").unwrap(), 100);
        assert!(pg_size_bytes(b"1 XB").is_err());
    }
}
