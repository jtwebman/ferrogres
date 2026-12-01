//! Value parsing and display with units; matches guc.c `parse_int`,
//! `parse_real`, `convert_to_base_unit`, `convert_*_from_base_unit`,
//! `get_config_unit_name` and `ShowGUCOption`'s number formatting.

use crate::*;

const BLCKSZ: f64 = 8192.0;
const XLOG_BLCKSZ: f64 = 8192.0;

pub(crate) const MEMORY_UNITS_HINT: &str =
    "Valid units for this parameter are \"B\", \"kB\", \"MB\", \"GB\", and \"TB\".";
pub(crate) const TIME_UNITS_HINT: &str =
    "Valid units for this parameter are \"us\", \"ms\", \"s\", \"min\", \"h\", and \"d\".";

const K: f64 = 1024.0;

/// (unit, base unit, multiplier); per base unit from greatest to smallest.
const MEMORY_UNITS: &[(&str, u32, f64)] = &[
    ("TB", GUC_UNIT_BYTE, K * K * K * K),
    ("GB", GUC_UNIT_BYTE, K * K * K),
    ("MB", GUC_UNIT_BYTE, K * K),
    ("kB", GUC_UNIT_BYTE, K),
    ("B", GUC_UNIT_BYTE, 1.0),
    ("TB", GUC_UNIT_KB, K * K * K),
    ("GB", GUC_UNIT_KB, K * K),
    ("MB", GUC_UNIT_KB, K),
    ("kB", GUC_UNIT_KB, 1.0),
    ("B", GUC_UNIT_KB, 1.0 / K),
    ("TB", GUC_UNIT_MB, K * K),
    ("GB", GUC_UNIT_MB, K),
    ("MB", GUC_UNIT_MB, 1.0),
    ("kB", GUC_UNIT_MB, 1.0 / K),
    ("B", GUC_UNIT_MB, 1.0 / (K * K)),
    ("TB", GUC_UNIT_BLOCKS, (K * K * K) / (BLCKSZ / K)),
    ("GB", GUC_UNIT_BLOCKS, (K * K) / (BLCKSZ / K)),
    ("MB", GUC_UNIT_BLOCKS, K / (BLCKSZ / K)),
    ("kB", GUC_UNIT_BLOCKS, 1.0 / (BLCKSZ / K)),
    ("B", GUC_UNIT_BLOCKS, 1.0 / BLCKSZ),
    ("TB", GUC_UNIT_XBLOCKS, (K * K * K) / (XLOG_BLCKSZ / K)),
    ("GB", GUC_UNIT_XBLOCKS, (K * K) / (XLOG_BLCKSZ / K)),
    ("MB", GUC_UNIT_XBLOCKS, K / (XLOG_BLCKSZ / K)),
    ("kB", GUC_UNIT_XBLOCKS, 1.0 / (XLOG_BLCKSZ / K)),
    ("B", GUC_UNIT_XBLOCKS, 1.0 / XLOG_BLCKSZ),
];

const TIME_UNITS: &[(&str, u32, f64)] = &[
    ("d", GUC_UNIT_MS, 1000.0 * 60.0 * 60.0 * 24.0),
    ("h", GUC_UNIT_MS, 1000.0 * 60.0 * 60.0),
    ("min", GUC_UNIT_MS, 1000.0 * 60.0),
    ("s", GUC_UNIT_MS, 1000.0),
    ("ms", GUC_UNIT_MS, 1.0),
    ("us", GUC_UNIT_MS, 1.0 / 1000.0),
    ("d", GUC_UNIT_S, 60.0 * 60.0 * 24.0),
    ("h", GUC_UNIT_S, 60.0 * 60.0),
    ("min", GUC_UNIT_S, 60.0),
    ("s", GUC_UNIT_S, 1.0),
    ("ms", GUC_UNIT_S, 1.0 / 1000.0),
    ("us", GUC_UNIT_S, 1.0 / (1000.0 * 1000.0)),
    ("d", GUC_UNIT_MIN, 60.0 * 24.0),
    ("h", GUC_UNIT_MIN, 60.0),
    ("min", GUC_UNIT_MIN, 1.0),
    ("s", GUC_UNIT_MIN, 1.0 / 60.0),
    ("ms", GUC_UNIT_MIN, 1.0 / (1000.0 * 60.0)),
    ("us", GUC_UNIT_MIN, 1.0 / (1000.0 * 1000.0 * 60.0)),
];

fn table(base: u32) -> &'static [(&'static str, u32, f64)] {
    if base & GUC_UNIT_MEMORY != 0 {
        MEMORY_UNITS
    } else {
        TIME_UNITS
    }
}

/// C `isspace` in the C locale.
pub(crate) fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

fn skip_space(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && is_space(b[i]) {
        i += 1;
    }
    i
}

/// `convert_to_base_unit`. `unit` may have trailing spaces.
fn convert_to_base_unit(value: f64, unit: &[u8], base: u32) -> Option<f64> {
    let mut n = 0;
    while n < unit.len() && !is_space(unit[n]) && n < 3 {
        n += 1;
    }
    if skip_space(unit, n) != unit.len() {
        return None; // unit too long, or garbage after it
    }
    let u = &unit[..n];
    let t = table(base);
    let i = t.iter().position(|e| e.1 == base && e.0.as_bytes() == u)?;
    let mut v = value * t[i].2;
    // Round "30.1GB" to the nearest multiple of the next smaller unit.
    if let Some(next) = t.get(i + 1).filter(|e| e.1 == base) {
        v = (v / next.2).round_ties_even() * next.2;
    }
    Some(v)
}

/// glibc `strtol(s, &end, 0)`: (value, bytes consumed, overflowed).
/// Consumed is 0 when there are no digits.
fn strtol(b: &[u8]) -> (i64, usize, bool) {
    let mut i = skip_space(b, 0);
    let neg = match b.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let radix = if b.get(i) == Some(&b'0')
        && matches!(b.get(i + 1), Some(b'x' | b'X'))
        && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
    {
        i += 2;
        16
    } else if b.get(i) == Some(&b'0') {
        8
    } else {
        10
    };
    let start = i;
    let mut v: i128 = 0;
    let mut over = false;
    while let Some(d) = b.get(i).and_then(|&c| (c as char).to_digit(radix)) {
        v = v * radix as i128 + d as i128;
        if v > i64::MAX as i128 + 1 {
            over = true;
            v = i64::MAX as i128 + 1;
        }
        i += 1;
    }
    if i == start {
        return (0, 0, false);
    }
    let v = if neg { -v } else { v };
    if v > i64::MAX as i128 || v < i64::MIN as i128 {
        over = true;
    }
    (v.clamp(i64::MIN as i128, i64::MAX as i128) as i64, i, over)
}

/// glibc `strtod`: (value, bytes consumed (0 = none), ERANGE).
pub(crate) fn strtod(b: &[u8]) -> (f64, usize, bool) {
    let ws = skip_space(b, 0);
    let n = types::strtod_prefix(&b[ws..]);
    if n == 0 {
        return (0.0, 0, false);
    }
    let tok = std::str::from_utf8(&b[ws..ws + n]).unwrap();
    let unsigned = tok.trim_start_matches(['+', '-']);
    if unsigned.starts_with(['n', 'N']) {
        return (f64::NAN, ws + n, false);
    }
    let v: f64 = tok.parse().unwrap_or(0.0);
    let special = unsigned.starts_with(['i', 'I']);
    let mantissa = tok.split(['e', 'E']).next().unwrap();
    let erange = !special
        && (v.is_infinite() || (v == 0.0 && mantissa.bytes().any(|c| matches!(c, b'1'..=b'9'))));
    (v, ws + n, erange)
}

/// Units part of a number: Ok(value in base units) or Err(hint).
fn apply_unit(val: f64, rest: &[u8], flags: u32) -> Result<f64, Option<&'static str>> {
    let rest = &rest[skip_space(rest, 0)..];
    if rest.is_empty() {
        return Ok(val);
    }
    if flags & GUC_UNIT == 0 {
        return Err(None); // this setting does not accept a unit
    }
    convert_to_base_unit(val, rest, flags & GUC_UNIT).ok_or(Some(if flags & GUC_UNIT_MEMORY != 0 {
        MEMORY_UNITS_HINT
    } else {
        TIME_UNITS_HINT
    }))
}

/// guc.c `parse_int`: decimal, octal, hex or float syntax, optional unit,
/// rounded to an integer. `Err` carries the HINT msgid, if any.
pub fn parse_int(value: &str, flags: u32) -> Result<i32, Option<&'static str>> {
    let b = value.as_bytes();
    let (iv, mut end, over) = strtol(b);
    let mut val = iv as f64;
    if over || matches!(b.get(end), Some(b'.' | b'e' | b'E')) {
        let (v, e, erange) = strtod(b);
        if erange {
            return Err(None);
        }
        val = v;
        end = e;
    }
    if end == 0 || val.is_nan() {
        return Err(None);
    }
    let val = apply_unit(val, &b[end..], flags)?.round_ties_even();
    if val > i32::MAX as f64 || val < i32::MIN as f64 {
        return Err(Some("Value exceeds integer range."));
    }
    Ok(val as i32)
}

/// guc.c `parse_real`.
pub fn parse_real(value: &str, flags: u32) -> Result<f64, Option<&'static str>> {
    let b = value.as_bytes();
    let (val, end, erange) = strtod(b);
    if end == 0 || erange || val.is_nan() {
        return Err(None);
    }
    apply_unit(val, &b[end..], flags)
}

/// `get_config_unit_name`.
pub fn unit_name(flags: u32) -> Option<&'static str> {
    match flags & GUC_UNIT {
        0 => None,
        GUC_UNIT_BYTE => Some("B"),
        GUC_UNIT_KB => Some("kB"),
        GUC_UNIT_MB => Some("MB"),
        GUC_UNIT_BLOCKS | GUC_UNIT_XBLOCKS => Some("8kB"),
        GUC_UNIT_MS => Some("ms"),
        GUC_UNIT_S => Some("s"),
        GUC_UNIT_MIN => Some("min"),
        u => panic!("unrecognized GUC units value: {u}"),
    }
}

/// `ShowGUCOption` for an integer: the greatest unit that divides evenly.
pub(crate) fn show_int(v: i32, flags: u32, use_units: bool) -> String {
    let base = flags & GUC_UNIT;
    if !(use_units && v > 0 && base != 0) {
        return v.to_string();
    }
    let v = v as i64;
    for &(unit, b, mult) in table(base) {
        if b == base && (mult <= 1.0 || v % (mult as i64) == 0) {
            return format!("{}{unit}", (v as f64 / mult).round_ties_even() as i64);
        }
    }
    unreachable!()
}

/// `ShowGUCOption` for a real: like ints, but accept a unit within 1e-8 of
/// an integer, else the smallest unit.
pub(crate) fn show_real(v: f64, flags: u32, use_units: bool) -> String {
    let base = flags & GUC_UNIT;
    let (mut val, mut u) = (v, "");
    if use_units && v > 0.0 && base != 0 {
        for &(unit, b, mult) in table(base) {
            if b == base {
                val = v / mult;
                u = unit;
                if val > 0.0 && ((val.round_ties_even() / val) - 1.0).abs() <= 1e-8 {
                    break;
                }
            }
        }
    }
    format!("{}{u}", errors::fmt_g(val, 6))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ints() {
        let kb = GUC_UNIT_KB;
        assert_eq!(parse_int("42", 0), Ok(42));
        assert_eq!(parse_int("  0x1F", 0), Ok(31));
        assert_eq!(parse_int("010", 0), Ok(8));
        assert_eq!(parse_int("1.5", 0), Ok(2));
        assert_eq!(parse_int("2.5", 0), Ok(2)); // rint: ties to even
        assert_eq!(parse_int("1e3", 0), Ok(1000));
        assert_eq!(parse_int("08", 0), Err(None));
        assert_eq!(parse_int("abc", 0), Err(None));
        assert_eq!(parse_int("", 0), Err(None));
        assert_eq!(parse_int("inf", 0), Err(None));
        assert_eq!(
            parse_int("1e10", 0),
            Err(Some("Value exceeds integer range."))
        );
        assert_eq!(parse_int("1MB", kb), Ok(1024));
        assert_eq!(parse_int("1 MB  ", kb), Ok(1024));
        assert_eq!(parse_int("1.5MB", kb), Ok(1536));
        assert_eq!(parse_int("30.1GB", kb), Ok(31561728)); // rounded to whole MB
        assert_eq!(parse_int("1mb", kb), Err(Some(MEMORY_UNITS_HINT)));
        assert_eq!(parse_int("1MB", 0), Err(None));
        assert_eq!(parse_int("1min", GUC_UNIT_S), Ok(60));
        assert_eq!(parse_int("100us", GUC_UNIT_MS), Ok(0));
        assert_eq!(parse_int("1x", GUC_UNIT_S), Err(Some(TIME_UNITS_HINT)));
        assert_eq!(parse_int("128MB", GUC_UNIT_BLOCKS), Ok(16384));
        assert_eq!(
            parse_int("99999999999999999999", 0),
            Err(Some("Value exceeds integer range."))
        );
    }

    #[test]
    fn reals() {
        assert_eq!(parse_real("80.1", GUC_UNIT_MS), Ok(80.1));
        assert_eq!(parse_real("900us", GUC_UNIT_MS), Ok(0.9));
        assert_eq!(parse_real("NaN", 0), Err(None));
        assert_eq!(parse_real("1e400", 0), Err(None));
        assert_eq!(parse_real("inf", 0), Ok(f64::INFINITY));
        assert_eq!(parse_real("10s", GUC_UNIT_MS), Ok(10000.0));
    }

    #[test]
    fn show() {
        assert_eq!(show_int(1024, GUC_UNIT_KB, true), "1MB");
        assert_eq!(show_int(1025, GUC_UNIT_KB, true), "1025kB");
        assert_eq!(show_int(16384, GUC_UNIT_BLOCKS, true), "128MB");
        assert_eq!(show_int(1, GUC_UNIT_BLOCKS, true), "8kB");
        assert_eq!(show_int(-1, GUC_UNIT_BLOCKS, true), "-1");
        assert_eq!(show_int(0, GUC_UNIT_MS, true), "0");
        assert_eq!(show_int(60000, GUC_UNIT_MS, true), "1min");
        assert_eq!(show_int(86400, GUC_UNIT_S, true), "1d");
        assert_eq!(show_int(16384, GUC_UNIT_BLOCKS, false), "16384");
        assert_eq!(show_real(80.1, GUC_UNIT_MS, true), "80100us");
        assert_eq!(show_real(40.0, GUC_UNIT_MS, true), "40ms");
        assert_eq!(show_real(0.9, GUC_UNIT_MS, true), "900us");
        assert_eq!(show_real(0.0, GUC_UNIT_MS, true), "0");
        assert_eq!(show_real(0.01, 0, true), "0.01");
        assert_eq!(show_real(f64::MAX, 0, true), "1.79769e+308");
    }
}
