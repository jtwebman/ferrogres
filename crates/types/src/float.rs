//! `real` and `double precision`; matches src/backend/utils/adt/float.c,
//! src/include/utils/float.h, src/common/{d2s.c,f2s.c} (output format) and
//! glibc's strtod/strtof (input syntax).

use std::cmp::Ordering;
use std::str::FromStr;

use crate::int::division_by_zero;
use crate::{PgError, Result, getarray, is_space};
use errors::{error, sqlstate};

trait Float: FromStr + Copy {
    fn is_inf(self) -> bool;
    fn is_zero(self) -> bool;
    const NAN: Self;
    /// Significand bits (with the implicit one) and the least normal
    /// binary exponent, for hex-float rounding.
    const MANT: i64;
    const EMIN: i64;
    /// From an f64 that is exactly representable (or too big: inf).
    fn from_f64(v: f64) -> Self;
}
impl Float for f32 {
    fn is_inf(self) -> bool {
        self.is_infinite()
    }
    fn is_zero(self) -> bool {
        self == 0.0
    }
    const NAN: f32 = f32::NAN;
    const MANT: i64 = 24;
    const EMIN: i64 = -126;
    fn from_f64(v: f64) -> f32 {
        v as f32
    }
}
impl Float for f64 {
    fn is_inf(self) -> bool {
        self.is_infinite()
    }
    fn is_zero(self) -> bool {
        self == 0.0
    }
    const NAN: f64 = f64::NAN;
    const MANT: i64 = 53;
    const EMIN: i64 = -1022;
    fn from_f64(v: f64) -> f64 {
        v
    }
}

/// Length of a C99 hex float (`0x`, hex digits with an optional point, an
/// optional `p` exponent) at the start of `b`, or 0.
fn hex_prefix(b: &[u8]) -> usize {
    if !(b.len() > 2 && b[0] == b'0' && matches!(b[1], b'x' | b'X')) {
        return 0;
    }
    let hexdigits = |i: &mut usize| {
        let st = *i;
        while b.get(*i).is_some_and(u8::is_ascii_hexdigit) {
            *i += 1;
        }
        *i - st
    };
    let mut i = 2;
    let mut n = hexdigits(&mut i);
    if b.get(i) == Some(&b'.') {
        i += 1;
        n += hexdigits(&mut i);
    }
    if n == 0 {
        return 0;
    }
    if matches!(b.get(i), Some(b'p' | b'P')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let st = j;
        while b.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if j > st {
            i = j;
        }
    }
    i
}

/// The value of an unsigned hex float token (as `hex_prefix` took it),
/// rounded to nearest-even at `T`'s precision like strtod/strtof, as an
/// f64 that `T::from_f64` converts exactly (inf on overflow).
fn hex_value<T: Float>(tok: &[u8]) -> f64 {
    let b = &tok[2..];
    let pend = b
        .iter()
        .position(|c| matches!(c, b'p' | b'P'))
        .unwrap_or(b.len());
    let mut exp: i64 = 0;
    if pend < b.len() {
        let e = &b[pend + 1..];
        let (neg, digits) = match e.first() {
            Some(b'-') => (true, &e[1..]),
            Some(b'+') => (false, &e[1..]),
            _ => (false, e),
        };
        for &d in digits {
            exp = (exp * 10 + (d - b'0') as i64).min(1 << 40);
        }
        if neg {
            exp = -exp;
        }
    }
    // The first 16 significant digits in a u64, the rest as a sticky bit.
    let (mut m, mut kept, mut sticky, mut point) = (0u64, 0, false, false);
    for &c in &b[..pend] {
        if c == b'.' {
            point = true;
            continue;
        }
        let d = (c as char).to_digit(16).unwrap() as u64;
        if point {
            exp -= 4;
        }
        if kept == 0 && d == 0 {
            continue;
        }
        if kept < 16 {
            m = m << 4 | d;
            kept += 1;
        } else {
            sticky |= d != 0;
            exp += 4;
        }
    }
    if m == 0 {
        return 0.0;
    }
    let lz = m.leading_zeros() as i64;
    m <<= lz;
    exp -= lz;
    // value = m * 2^exp with m's top bit at 2^(63 + exp); keep p bits
    let top = 63 + exp;
    let p = T::MANT - (T::EMIN - top).max(0);
    if p < -1 {
        return 0.0;
    }
    let s = (64 - p) as u32;
    let (q, rem, half) = (
        (m as u128) >> s,
        (m as u128) & ((1u128 << s) - 1),
        1u128 << (s - 1),
    );
    let up = rem > half || (rem == half && (sticky || q & 1 == 1));
    ldexp((q + up as u128) as f64, exp + s as i64)
}

/// `v * 2^k`, exact when the result is representable (inf on overflow).
fn ldexp(mut v: f64, mut k: i64) -> f64 {
    let pow = |e: i64| f64::from_bits(((e + 1023) as u64) << 52);
    while k > 1000 && v.is_finite() {
        v *= pow(1000);
        k -= 1000;
    }
    while k < -1000 {
        v *= pow(-1000);
        k += 1000;
    }
    if k > 1000 { v } else { v * pow(k) }
}

/// An unsigned hex float at the start of `b` for other strtod users:
/// (value, bytes consumed, ERANGE).
pub(crate) fn strtod_hex(b: &[u8]) -> Option<(f64, usize, bool)> {
    let n = hex_prefix(b);
    if n == 0 {
        return None;
    }
    let v = hex_value::<f64>(&b[..n]);
    let digits = b[2..n].split(|c| matches!(c, b'p' | b'P')).next().unwrap();
    let nonzero = digits.iter().any(|c| c.is_ascii_hexdigit() && *c != b'0');
    Some((v, n, v.is_infinite() || (v == 0.0 && nonzero)))
}

/// Length of the longest prefix macOS `strtod` accepts (0 if none): sign,
/// then `inf`/`infinity`/`nan`/`nan(chars)`, a hex float (`0x1.8p3`), or
/// decimal digits with optional point and exponent.
pub fn strtod_prefix(b: &[u8]) -> usize {
    let mut i = matches!(b.first(), Some(b'+' | b'-')) as usize;
    let rest = &b[i..];
    let hex = hex_prefix(rest);
    if hex > 0 {
        return i + hex;
    }
    let starts =
        |w: &str| rest.len() >= w.len() && rest[..w.len()].eq_ignore_ascii_case(w.as_bytes());
    if starts("infinity") {
        return i + 8;
    }
    if starts("inf") {
        return i + 3;
    }
    if starts("nan") {
        let j = i + 3;
        if b.get(j) == Some(&b'(') {
            let k = b[j + 1..]
                .iter()
                .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_')
                .count();
            if b.get(j + 1 + k) == Some(&b')') {
                return j + 2 + k;
            }
        }
        return j;
    }
    let digits = |i: &mut usize| {
        let start = *i;
        while b.get(*i).is_some_and(u8::is_ascii_digit) {
            *i += 1;
        }
        *i - start
    };
    let mut n = digits(&mut i);
    if b.get(i) == Some(&b'.') {
        i += 1;
        n += digits(&mut i);
    }
    if n == 0 {
        return 0;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        if digits(&mut j) > 0 {
            i = j;
        }
    }
    i
}

/// `float8in_internal` / `float4in_internal`.
fn float_in<T: Float>(orig: &str, typname: &str, out_of_range: fn(&str) -> PgError) -> Result<T> {
    let (v, end) = float_in_prefix(orig, typname, orig, out_of_range)?;
    if end != orig.len() {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", typname, orig
        ));
    }
    Ok(v)
}

/// `float8in_internal(num, &endptr, type_name, orig_string)`: the float8 at
/// the start of `s` (after blanks) and the offset where it ends, trailing
/// blanks skipped. Syntax errors name `typname` and quote `orig`.
pub fn float8in_internal(s: &str, typname: &str, orig: &str) -> Result<(f64, usize)> {
    float_in_prefix(s, typname, orig, |n| {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "\"%s\" is out of range for type double precision", n
        )
    })
}

fn float_in_prefix<T: Float>(
    s: &str,
    typname: &str,
    orig: &str,
    out_of_range: fn(&str) -> PgError,
) -> Result<(T, usize)> {
    let invalid = || {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", typname, orig
        )
    };
    let blank = |c: char| c.is_ascii() && is_space(c as u8);
    let num = s.trim_start_matches(blank);
    let end = strtod_prefix(num.as_bytes());
    if end == 0 {
        return Err(invalid());
    }
    let tok = &num[..end];
    let unsigned = tok.trim_start_matches(['+', '-']);
    let val = if unsigned.starts_with(['n', 'N']) {
        T::NAN
    } else if hex_prefix(unsigned.as_bytes()) > 0 {
        let v = hex_value::<T>(unsigned.as_bytes());
        let v = T::from_f64(if tok.starts_with('-') { -v } else { v });
        // strtod's ERANGE as below
        let digits = unsigned[2..].split(['p', 'P']).next().unwrap();
        if v.is_inf() || (v.is_zero() && digits.bytes().any(|c| c.is_ascii_hexdigit() && c != b'0'))
        {
            return Err(out_of_range(tok));
        }
        v
    } else {
        let v: T = tok.parse().map_err(|_| invalid())?;
        let special = unsigned.starts_with(['i', 'I']);
        let mantissa = tok.split(['e', 'E']).next().unwrap();
        // strtod's ERANGE: overflow to infinity, or a nonzero input that
        // rounded to zero. (Subnormal results are fine.)
        if !special
            && (v.is_inf() || (v.is_zero() && mantissa.bytes().any(|c| matches!(c, b'1'..=b'9'))))
        {
            return Err(out_of_range(tok));
        }
        v
    };
    let rest = num[end..].trim_start_matches(blank);
    Ok((val, s.len() - rest.len()))
}

pub fn float4in(s: &str) -> Result<f32> {
    float_in(s, "real", |n| {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "\"%s\" is out of range for type real", n
        )
    })
}

pub fn float8in(s: &str) -> Result<f64> {
    float_in(s, "double precision", |n| {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "\"%s\" is out of range for type double precision", n
        )
    })
}

/// What the shortest-output search needs from f32/f64.
trait Bits: Float + std::fmt::LowerExp + PartialEq {
    const MAX_DIGITS: usize;
    /// `(m, e, narrow_below)`: the value is `m * 2^e`; `narrow_below` when
    /// the gap to the next lower float is half the gap above (a power of 2).
    fn decompose(self) -> (u64, i32, bool);
}
impl Bits for f32 {
    const MAX_DIGITS: usize = 9;
    fn decompose(self) -> (u64, i32, bool) {
        let b = self.to_bits();
        let (frac, exp) = ((b & 0x7F_FFFF) as u64, ((b >> 23) & 0xFF) as i32);
        if exp == 0 {
            (frac, -149, false)
        } else {
            (frac | 1 << 23, exp - 150, frac == 0 && exp > 1)
        }
    }
}
impl Bits for f64 {
    const MAX_DIGITS: usize = 17;
    fn decompose(self) -> (u64, i32, bool) {
        let b = self.to_bits();
        let (frac, exp) = (b & 0xF_FFFF_FFFF_FFFF, ((b >> 52) & 0x7FF) as i32);
        if exp == 0 {
            (frac, -1074, false)
        } else {
            (frac | 1 << 52, exp - 1075, frac == 0 && exp > 1)
        }
    }
}

/// Whether `d * 10^e10 == n * 2^e2` exactly, for odd `n`.
fn dec_eq_bin(d: u64, e10: i32, n: u64, e2: i32) -> bool {
    if d == 0 {
        return false;
    }
    let (mut d, mut twos, mut fives) = (d, 0, 0);
    while d % 2 == 0 {
        d /= 2;
        twos += 1;
    }
    while d % 5 == 0 {
        d /= 5;
        fives += 1;
    }
    // d * 2^(twos+e10) * 5^(fives+e10), d coprime to 10.
    if twos + e10 != e2 || fives + e10 < 0 {
        return false;
    }
    let mut x = d as u128;
    for _ in 0..fives + e10 {
        x *= 5;
        if x > n as u128 {
            return false;
        }
    }
    x == n as u128
}

/// `d * 10^e10` rounds to `v` and is not exactly on either rounding
/// boundary: Postgres' Ryu (`STRICTLY_SHORTEST 0`, src/common/ryu_common.h)
/// never accepts a boundary, even where round-half-even would.
fn strictly_inside<T: Bits>(v: T, d: u64, e10: i32) -> bool {
    if format!("{d}e{e10}").parse::<T>().ok() != Some(v) {
        return false;
    }
    let (m, e2, narrow) = v.decompose();
    let below = if narrow {
        dec_eq_bin(d, e10, 4 * m - 1, e2 - 2)
    } else {
        dec_eq_bin(d, e10, 2 * m - 1, e2 - 1)
    };
    !below && !dec_eq_bin(d, e10, 2 * m + 1, e2 - 1)
}

/// Rust's `{:e}` / `{:.Ne}` output as `(digits, exponent of the last digit)`.
fn parse_sci(s: &str) -> (u64, i32) {
    let (mant, exp) = s.split_once('e').unwrap();
    let digits: String = mant.chars().filter(|&c| c != '.').collect();
    (
        digits.parse().unwrap(),
        exp.parse::<i32>().unwrap() - (digits.len() as i32 - 1),
    )
}

/// Shortest digits that round-trip, as Postgres' Ryu picks them, for a
/// finite positive `v`: `(digits without trailing zeros, exponent of last digit)`.
/// Rust's shortest output gives the minimum length (nothing shorter rounds
/// to `v`), but it may sit on a boundary or break a tie the other way; so
/// from that length up take the correctly rounded (half-even) value, or its
/// neighbor, that is strictly inside, as Ryu does.
/// (Checked against libpgcommon on 6M random floats and doubles.)
// ponytail: a few format/parse round trips per value (~1us); port Ryu if float output shows up in profiles.
fn shortest_digits<T: Bits>(v: T) -> (u64, i32) {
    let len = parse_sci(&format!("{v:e}")).0.to_string().len();
    let (mut d, mut e) = parse_sci(&format!("{:.*e}", T::MAX_DIGITS - 1, v));
    'search: for p in len..=T::MAX_DIGITS {
        let (c, ce) = parse_sci(&format!("{:.*e}", p - 1, v));
        for cand in [c, c + 1, c - 1] {
            if strictly_inside(v, cand, ce) {
                (d, e) = (cand, ce);
                break 'search;
            }
        }
    }
    while d % 10 == 0 && d != 0 {
        d /= 10;
        e += 1;
    }
    (d, e)
}

/// Shortest output laid out like src/common/d2s.c `to_chars`: fixed
/// notation when the decimal exponent is in `-4..fixed_below`, else
/// `d.ddde+XX`. `v` is finite.
fn shortest<T: Bits>(v: T, neg: bool, fixed_below: i32) -> String {
    let (digits, exp) = if v.is_zero() {
        ("0".to_string(), 0)
    } else {
        let (d, e) = shortest_digits(v);
        let digits = d.to_string();
        let exp = e + digits.len() as i32 - 1;
        (digits, exp)
    };
    let mut out = String::with_capacity(24);
    if neg {
        out.push('-');
    }
    if (-4..fixed_below).contains(&exp) {
        if exp < 0 {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', (-exp - 1) as usize));
            out.push_str(&digits);
        } else {
            let int_len = exp as usize + 1;
            if digits.len() <= int_len {
                out.push_str(&digits);
                out.extend(std::iter::repeat_n('0', int_len - digits.len()));
            } else {
                out.push_str(&digits[..int_len]);
                out.push('.');
                out.push_str(&digits[int_len..]);
            }
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push_str(&format!(
            "e{}{:02}",
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        ));
    }
    out
}

/// `pg_strfromd`: C `%.*g` with precision clamped to 1..=32, plus
/// NaN/Infinity spelled the Postgres way.
fn strfromd(v: f64, precision: i32) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    let sign = if v.is_sign_negative() { "-" } else { "" };
    let a = v.abs();
    if a.is_infinite() {
        return format!("{sign}Infinity");
    }
    let p = precision.clamp(1, 32);
    let e = format!("{:.*e}", (p - 1) as usize, a);
    let (mant, x) = e.split_once('e').unwrap();
    let x: i32 = x.parse().unwrap();
    let trim = |s: &str| {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if x < -4 || x >= p {
        // macOS libc (gdtoa) keeps the trailing zeros when an integer below
        // 1e15 ties and rounds down with at most 14 digits: the quick path
        // gives up on the tie and the "small integer" path doesn't strip
        // (`%.4g` of 10005 is "1.000e+04").
        let keep = cfg!(target_os = "macos") && p <= 14 && a < 1e15 && a.fract() == 0.0 && {
            let exact = format!("{a:.0}");
            let (head, tail) = exact.split_at(p as usize);
            tail.starts_with('5')
                && tail[1..].bytes().all(|c| c == b'0')
                && mant.replace('.', "") == head
        };
        format!(
            "{sign}{}e{}{:02}",
            if keep { mant.to_string() } else { trim(mant) },
            if x < 0 { '-' } else { '+' },
            x.abs()
        )
    } else {
        format!("{sign}{}", trim(&format!("{:.*}", (p - 1 - x) as usize, a)))
    }
}

fn special(v: f64) -> Option<&'static str> {
    if v.is_nan() {
        Some("NaN")
    } else if v.is_infinite() {
        Some(if v > 0.0 { "Infinity" } else { "-Infinity" })
    } else {
        None
    }
}

/// `float4out`; `extra_float_digits` > 0 means shortest exact output.
pub fn float4out(v: f32, extra_float_digits: i32) -> String {
    if extra_float_digits > 0 {
        special(v as f64).map_or_else(|| shortest(v.abs(), v.is_sign_negative(), 6), String::from)
    } else {
        strfromd(v as f64, 6 + extra_float_digits)
    }
}

/// `float8out_internal`.
pub fn float8out(v: f64, extra_float_digits: i32) -> String {
    if extra_float_digits > 0 {
        special(v).map_or_else(|| shortest(v.abs(), v.is_sign_negative(), 15), String::from)
    } else {
        strfromd(v, 15 + extra_float_digits)
    }
}

pub fn float4recv(buf: &mut &[u8]) -> Result<f32> {
    getarray(buf).map(f32::from_be_bytes)
}
pub fn float8recv(buf: &mut &[u8]) -> Result<f64> {
    getarray(buf).map(f64::from_be_bytes)
}
pub fn float4send(v: f32) -> Vec<u8> {
    v.to_be_bytes().into()
}
pub fn float8send(v: f64) -> Vec<u8> {
    v.to_be_bytes().into()
}

fn overflow() -> PgError {
    error!(
        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
        "value out of range: overflow"
    )
}
fn underflow() -> PgError {
    error!(
        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
        "value out of range: underflow"
    )
}

/// The checked operators of src/include/utils/float.h.
macro_rules! float_ops {
    ($t:ty; $pl:ident $mi:ident $mul:ident $div:ident) => {
        pub fn $pl(a: $t, b: $t) -> Result<$t> {
            let r = a + b;
            if r.is_infinite() && !a.is_infinite() && !b.is_infinite() {
                return Err(overflow());
            }
            Ok(r)
        }
        pub fn $mi(a: $t, b: $t) -> Result<$t> {
            let r = a - b;
            if r.is_infinite() && !a.is_infinite() && !b.is_infinite() {
                return Err(overflow());
            }
            Ok(r)
        }
        pub fn $mul(a: $t, b: $t) -> Result<$t> {
            let r = a * b;
            if r.is_infinite() && !a.is_infinite() && !b.is_infinite() {
                return Err(overflow());
            }
            if r == 0.0 && a != 0.0 && b != 0.0 {
                return Err(underflow());
            }
            Ok(r)
        }
        pub fn $div(a: $t, b: $t) -> Result<$t> {
            if b == 0.0 && !a.is_nan() {
                return Err(division_by_zero());
            }
            let r = a / b;
            if r.is_infinite() && !a.is_infinite() {
                return Err(overflow());
            }
            if r == 0.0 && a != 0.0 && !b.is_infinite() {
                return Err(underflow());
            }
            Ok(r)
        }
    };
}

float_ops!(f32; float4pl float4mi float4mul float4div);
float_ops!(f64; float8pl float8mi float8mul float8div);

macro_rules! float48_ops {
    ($a:ty, $b:ty; $pl:ident $mi:ident $mul:ident $div:ident) => {
        pub fn $pl(a: $a, b: $b) -> Result<f64> {
            float8pl(a as f64, b as f64)
        }
        pub fn $mi(a: $a, b: $b) -> Result<f64> {
            float8mi(a as f64, b as f64)
        }
        pub fn $mul(a: $a, b: $b) -> Result<f64> {
            float8mul(a as f64, b as f64)
        }
        pub fn $div(a: $a, b: $b) -> Result<f64> {
            float8div(a as f64, b as f64)
        }
    };
}

float48_ops!(f32, f64; float48pl float48mi float48mul float48div);
float48_ops!(f64, f32; float84pl float84mi float84mul float84div);

/// NaN-aware total order: all NaNs are equal and sort above everything else
/// (`float8_eq`, `float8_lt`, ... and `btfloat8cmp`). `-0 == 0`.
pub fn float8_cmp(a: f64, b: f64) -> Ordering {
    match (a.is_nan(), b.is_nan()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ => a.partial_cmp(&b).unwrap(),
    }
}

/// Same order for float4 (widening is exact, so mixed compares use this too).
pub fn float4_cmp(a: f32, b: f32) -> Ordering {
    float8_cmp(a as f64, b as f64)
}

pub fn float8larger(a: f64, b: f64) -> f64 {
    if float8_cmp(a, b) == Ordering::Greater {
        a
    } else {
        b
    }
}
pub fn float8smaller(a: f64, b: f64) -> f64 {
    if float8_cmp(a, b) == Ordering::Less {
        a
    } else {
        b
    }
}
pub fn float4larger(a: f32, b: f32) -> f32 {
    if float4_cmp(a, b) == Ordering::Greater {
        a
    } else {
        b
    }
}
pub fn float4smaller(a: f32, b: f32) -> f32 {
    if float4_cmp(a, b) == Ordering::Less {
        a
    } else {
        b
    }
}

// Casts.

pub fn dtof(v: f64) -> Result<f32> {
    let r = v as f32;
    if r.is_infinite() && !v.is_infinite() {
        return Err(overflow());
    }
    if r == 0.0 && v != 0.0 {
        return Err(underflow());
    }
    Ok(r)
}

/// Round half to even (C `rint`), then range check like `FLOAT8_FITS_IN_INT*`.
fn float_to_int(v: f64, min: f64, oor: fn() -> PgError) -> Result<f64> {
    let r = v.round_ties_even();
    if r.is_nan() || !(r >= min && r < -min) {
        return Err(oor());
    }
    Ok(r)
}
fn smallint_oor() -> PgError {
    error!(
        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
        "smallint out of range"
    )
}
fn integer_oor() -> PgError {
    error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range")
}
fn bigint_oor() -> PgError {
    error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range")
}

pub fn dtoi2(v: f64) -> Result<i16> {
    float_to_int(v, i16::MIN as f64, smallint_oor).map(|r| r as i16)
}
pub fn dtoi4(v: f64) -> Result<i32> {
    float_to_int(v, i32::MIN as f64, integer_oor).map(|r| r as i32)
}
pub fn dtoi8(v: f64) -> Result<i64> {
    float_to_int(v, i64::MIN as f64, bigint_oor).map(|r| r as i64)
}
// float4 -> int: rint in float4 then the same check; widening to f64 is exact.
pub fn ftoi2(v: f32) -> Result<i16> {
    dtoi2(v.round_ties_even() as f64)
}
pub fn ftoi4(v: f32) -> Result<i32> {
    dtoi4(v.round_ties_even() as f64)
}
pub fn ftoi8(v: f32) -> Result<i64> {
    dtoi8(v.round_ties_even() as f64)
}

// Rounding and friends.

pub fn dround(v: f64) -> f64 {
    v.round_ties_even()
}
pub fn dtrunc(v: f64) -> f64 {
    v.trunc()
}
pub fn dsign(v: f64) -> f64 {
    if v > 0.0 {
        1.0
    } else if v < 0.0 {
        -1.0
    } else {
        0.0
    }
}
pub fn dsqrt(v: f64) -> Result<f64> {
    if v < 0.0 {
        return Err(error!(
            sqlstate::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
            "cannot take square root of a negative number"
        ));
    }
    Ok(v.sqrt())
}
pub fn dcbrt(v: f64) -> f64 {
    v.cbrt()
}

/// `derf`
pub fn derf(v: f64) -> Result<f64> {
    let r = crate::libm::erf(v);
    if r.is_infinite() {
        return Err(overflow());
    }
    Ok(r)
}
/// `derfc`
pub fn derfc(v: f64) -> Result<f64> {
    let r = crate::libm::erfc(v);
    if r.is_infinite() {
        return Err(overflow());
    }
    Ok(r)
}
/// `dgamma`: tgamma with the overflow/underflow reporting of float.c.
pub fn dgamma(v: f64) -> Result<f64> {
    if v.is_nan() {
        return Ok(v);
    }
    if v.is_infinite() {
        return if v < 0.0 { Err(overflow()) } else { Ok(v) };
    }
    let r = crate::libm::tgamma(v);
    if r.is_infinite() || r.is_nan() {
        return Err(if r != 0.0 { overflow() } else { underflow() });
    }
    if r == 0.0 {
        return Err(underflow());
    }
    Ok(r)
}
/// `dlgamma`
pub fn dlgamma(v: f64) -> Result<f64> {
    let r = crate::libm::lgamma(v);
    if r.is_infinite() && !v.is_infinite() {
        return Err(overflow());
    }
    Ok(r)
}

// Aggregate support over float8[] transition states (float.c
// float8_accum .. float8_regr_intercept): N, Sx, Sxx (and Sy, Syy, Sxy,
// commonX, commonY for the two-variable aggregates).

const F8: crate::array::Elem = crate::array::Elem {
    typ: crate::typoid::FLOAT8,
    len: 8,
    byval: true,
    align: b'd',
    delim: b',',
};

/// `check_float8_array`
fn check_float8_array<const N: usize>(b: &[u8], caller: &str) -> Result<[f64; N]> {
    let bad = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "%s: expected %d-element float8 array", caller, N as i32
        )
    };
    let a = crate::array::Array::decode(b, &F8)?;
    if a.ndim() != 1 || a.dims[0] != N as i32 || a.elemtype != crate::typoid::FLOAT8 {
        return Err(bad());
    }
    let mut out = [0.0; N];
    for (o, v) in out.iter_mut().zip(&a.items) {
        *o = v.as_ref().ok_or_else(bad)?.as_f64();
    }
    Ok(out)
}

fn float8_array<const N: usize>(v: [f64; N]) -> Result<Vec<u8>> {
    let items = v.iter().map(|&x| Some(crate::Datum::from_f64(x))).collect();
    let d = crate::array::Array::from_items(crate::typoid::FLOAT8, items).build(&F8)?;
    Ok(d.as_bytes().to_vec())
}

/// `float8_accum` / `float4_accum` (Youngs-Cramer).
pub fn float8_accum(t: &[u8], x: f64) -> Result<Vec<u8>> {
    let [n0, sx0, mut sxx] = check_float8_array::<3>(t, "float8_accum")?;
    let n = n0 + 1.0;
    let sx = sx0 + x;
    if n0 > 0.0 {
        // `x * N - Sx` is one fused multiply-subtract in stock's build
        // (clang contracts it on arm64), hence mul_add; also below.
        let tmp = x.mul_add(n, -sx);
        sxx += tmp * tmp / (n * n0);
        if sx.is_infinite() || sxx.is_infinite() {
            if !sx0.is_infinite() && !x.is_infinite() {
                return Err(overflow());
            }
            sxx = f64::NAN;
        }
    } else if x.is_nan() || x.is_infinite() {
        sxx = f64::NAN;
    }
    float8_array([n, sx, sxx])
}

/// `float8_combine`
pub fn float8_combine(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let [n1, sx1, sxx1] = check_float8_array::<3>(a, "float8_combine")?;
    let [n2, sx2, sxx2] = check_float8_array::<3>(b, "float8_combine")?;
    if n1 == 0.0 {
        return float8_array([n2, sx2, sxx2]);
    }
    if n2 == 0.0 {
        return float8_array([n1, sx1, sxx1]);
    }
    let n = n1 + n2;
    let sx = float8pl(sx1, sx2)?;
    let tmp = sx1 / n1 - sx2 / n2;
    let sxx = sxx1 + sxx2 + n1 * n2 * tmp * tmp / n;
    if sxx.is_infinite() && !sxx1.is_infinite() && !sxx2.is_infinite() {
        return Err(overflow());
    }
    float8_array([n, sx, sxx])
}

/// The one-variable finals over a 3-element state, by `prosrc`:
/// `float8_avg`, `float8_var_pop/samp`, `float8_stddev_pop/samp`.
pub fn float8_moment(t: &[u8], which: &str) -> Result<Option<f64>> {
    let [n, sx, sxx] = check_float8_array::<3>(t, which)?;
    Ok(match which {
        "float8_avg" => (n != 0.0).then(|| sx / n),
        "float8_var_pop" => (n != 0.0).then(|| sxx / n),
        "float8_var_samp" => (n > 1.0).then(|| sxx / (n - 1.0)),
        "float8_stddev_pop" => (n != 0.0).then(|| (sxx / n).sqrt()),
        _ => (n > 1.0).then(|| (sxx / (n - 1.0)).sqrt()),
    })
}

/// `float8_regr_accum`
pub fn float8_regr_accum(t: &[u8], y: f64, x: f64) -> Result<Vec<u8>> {
    let v = check_float8_array::<8>(t, "float8_regr_accum")?;
    let [n0, sx0, mut sxx, sy0, mut syy, mut sxy, mut cx, mut cy] = v;
    let n = n0 + 1.0;
    let sx = sx0 + x;
    let sy = sy0 + y;
    if n0 > 0.0 {
        if x != cx || x.is_nan() {
            cx = f64::NAN;
        }
        if y != cy || y.is_nan() {
            cy = f64::NAN;
        }
        let tmpx = x.mul_add(n, -sx);
        let tmpy = y.mul_add(n, -sy);
        let scale = 1.0 / (n * n0);
        if cx.is_nan() {
            sxx = (tmpx * tmpx).mul_add(scale, sxx);
        }
        if cy.is_nan() {
            syy = (tmpy * tmpy).mul_add(scale, syy);
        }
        if cx.is_nan() && cy.is_nan() {
            sxy = (tmpx * tmpy).mul_add(scale, sxy);
        } else if x.is_nan() || x.is_infinite() || y.is_nan() || y.is_infinite() {
            sxy = f64::NAN;
        }
        if [sx, sxx, sy, syy, sxy].iter().any(|v| v.is_infinite()) {
            if ((sx.is_infinite() || sxx.is_infinite()) && !sx0.is_infinite() && !x.is_infinite())
                || ((sy.is_infinite() || syy.is_infinite())
                    && !sy0.is_infinite()
                    && !y.is_infinite())
                || (sxy.is_infinite()
                    && !sx0.is_infinite()
                    && !x.is_infinite()
                    && !sy0.is_infinite()
                    && !y.is_infinite())
            {
                return Err(overflow());
            }
            for v in [&mut sxx, &mut syy, &mut sxy] {
                if v.is_infinite() {
                    *v = f64::NAN;
                }
            }
        }
    } else {
        if x.is_nan() || x.is_infinite() {
            sxx = f64::NAN;
            sxy = f64::NAN;
        }
        if y.is_nan() || y.is_infinite() {
            syy = f64::NAN;
            sxy = f64::NAN;
        }
        cx = x;
        cy = y;
    }
    float8_array([n, sx, sxx, sy, syy, sxy, cx, cy])
}

/// `float8_regr_combine`
pub fn float8_regr_combine(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let s1 = check_float8_array::<8>(a, "float8_regr_combine")?;
    let s2 = check_float8_array::<8>(b, "float8_regr_combine")?;
    if s1[0] == 0.0 {
        return float8_array(s2);
    }
    if s2[0] == 0.0 {
        return float8_array(s1);
    }
    let [n1, sx1, sxx1, sy1, syy1, sxy1, cx1, cy1] = s1;
    let [n2, sx2, sxx2, sy2, syy2, sxy2, cx2, cy2] = s2;
    let n = n1 + n2;
    let sx = sx1 + sx2;
    let sy = sy1 + sy2;
    let eq = |a: f64, b: f64| float8_cmp(a, b) == Ordering::Equal;
    let cx = if eq(cx1, cx2) { cx1 } else { f64::NAN };
    let cy = if eq(cy1, cy2) { cy1 } else { f64::NAN };
    let tmp1 = sx1 / n1 - sx2 / n2;
    let tmp2 = sy1 / n1 - sy2 / n2;
    let mut sxx = sxx1 + sxx2;
    if cx.is_nan() {
        sxx += n1 * n2 * tmp1 * tmp1 / n;
    }
    let mut syy = syy1 + syy2;
    if cy.is_nan() {
        syy += n1 * n2 * tmp2 * tmp2 / n;
    }
    let mut sxy = sxy1 + sxy2;
    if cx.is_nan() && cy.is_nan() {
        sxy += n1 * n2 * tmp1 * tmp2 / n;
    } else if sx.is_nan() || sx.is_infinite() || sy.is_nan() || sy.is_infinite() {
        sxy = f64::NAN;
    }
    if [sx, sxx, sy, syy, sxy].iter().any(|v| v.is_infinite()) {
        if ((sx.is_infinite() || sxx.is_infinite()) && !sx1.is_infinite() && !sx2.is_infinite())
            || ((sy.is_infinite() || syy.is_infinite()) && !sy1.is_infinite() && !sy2.is_infinite())
            || (sxy.is_infinite()
                && !sx1.is_infinite()
                && !sx2.is_infinite()
                && !sy1.is_infinite()
                && !sy2.is_infinite())
        {
            return Err(overflow());
        }
        for v in [&mut sxx, &mut syy, &mut sxy] {
            if v.is_infinite() {
                *v = f64::NAN;
            }
        }
    }
    float8_array([n, sx, sxx, sy, syy, sxy, cx, cy])
}

/// The two-variable finals (`float8_regr_sxx` .. `float8_corr`), by
/// `prosrc`.
pub fn float8_regr_final(t: &[u8], which: &str) -> Result<Option<f64>> {
    let [n, sx, sxx, sy, syy, sxy, cx, cy] = check_float8_array::<8>(t, which)?;
    if n < 1.0 {
        return Ok(None);
    }
    Ok(match which {
        "float8_regr_sxx" => Some(sxx),
        "float8_regr_syy" => Some(syy),
        "float8_regr_sxy" => Some(sxy),
        "float8_regr_avgx" => Some(if cx.is_nan() { sx / n } else { cx }),
        "float8_regr_avgy" => Some(if cy.is_nan() { sy / n } else { cy }),
        "float8_covar_pop" => Some(sxy / n),
        "float8_covar_samp" => (n >= 2.0).then(|| sxy / (n - 1.0)),
        "float8_corr" => {
            if sxx == 0.0 || syy == 0.0 {
                return Ok(None);
            }
            let p = sxx * syy;
            let sq = if p == 0.0 || p.is_infinite() {
                sxx.sqrt() * syy.sqrt()
            } else {
                p.sqrt()
            };
            Some((sxy / sq).clamp(-1.0, 1.0))
        }
        "float8_regr_r2" => {
            if sxx == 0.0 {
                return Ok(None);
            }
            if syy == 0.0 {
                return Ok(Some(1.0));
            }
            let num = sxy * sxy;
            let den = sxx * syy;
            let r = if num == 0.0 || num.is_infinite() || den == 0.0 || den.is_infinite() {
                let s = sxy / (sxx.sqrt() * syy.sqrt());
                s * s
            } else {
                num / den
            };
            Some(if r > 1.0 { 1.0 } else { r })
        }
        "float8_regr_slope" => (sxx != 0.0).then(|| sxy / sxx),
        _ => {
            // float8_regr_intercept
            if sxx == 0.0 {
                return Ok(None);
            }
            let mut dy = sx * sxy / sxx;
            if (dy == 0.0 || dy.is_infinite())
                && ![sx, sxy, sxx].iter().any(|v| v.is_infinite() || v.is_nan())
            {
                // rescaled, against spurious underflow/overflow
                let (m_sx, e_sx) = frexp(sx);
                let (m_sxy, e_sxy) = frexp(sxy);
                let (m_sxx, e_sxx) = frexp(sxx);
                dy = ldexp(m_sx * m_sxy / m_sxx, (e_sx + e_sxy - e_sxx).into());
            }
            Some((sy - dy) / n)
        }
    })
}

/// C `frexp`: `x = m * 2^e`, `0.5 <= |m| < 1`.
fn frexp(x: f64) -> (f64, i32) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let (x, adj) = if x.abs() < f64::MIN_POSITIVE {
        (x * 2f64.powi(54), -54)
    } else {
        (x, 0)
    };
    let bits = x.to_bits();
    let e = ((bits >> 52) & 0x7ff) as i32 - 1022;
    let m = f64::from_bits((bits & !(0x7ff << 52)) | (1022 << 52));
    (m, e + adj)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(r: Result<impl std::fmt::Debug>) -> String {
        r.unwrap_err().message.render()
    }

    #[test]
    fn input() {
        assert_eq!(float8in("  1004.30  ").unwrap(), 1004.3);
        assert_eq!(float8in("-INFINiTY").unwrap(), f64::NEG_INFINITY);
        assert!(float8in(" nan(123) ").unwrap().is_nan());
        assert_eq!(
            float8in("1e").unwrap_err().message.render(),
            "invalid input syntax for type double precision: \"1e\""
        );
        assert_eq!(float8in("1.e+5").unwrap(), 1e5);
        assert_eq!(
            msg(float8in(" -10e-400")),
            "\"-10e-400\" is out of range for type double precision"
        );
        assert_eq!(float8in("0e-400").unwrap(), 0.0);
        assert_eq!(float8in("4.9e-324").unwrap(), 5e-324);
        assert_eq!(
            msg(float4in("10e-70")),
            "\"10e-70\" is out of range for type real"
        );
        assert_eq!(float4in("7038531e-32").unwrap().to_bits(), 0x15ae43fd);
        assert_eq!(
            msg(float4in("infinit")),
            "invalid input syntax for type real: \"infinit\""
        );
    }

    #[test]
    fn output() {
        assert_eq!(float8out(1e20, 1), "1e+20");
        assert_eq!(float8out(1e15, 1), "1e+15");
        assert_eq!(float8out(123456789012345.0, 1), "123456789012345");
        assert_eq!(float8out(1e-4, 1), "0.0001");
        assert_eq!(float8out(1e-5, 1), "1e-05");
        assert_eq!(float8out(-0.0, 1), "-0");
        assert_eq!(float8out(1.2345678901234e200, 1), "1.2345678901234e+200");
        assert_eq!(float8out(f64::NAN, 0), "NaN");
        assert_eq!(float8out(-0.0, 0), "-0");
        assert_eq!(float8out(1004.3, 0), "1004.3");
        assert_eq!(float8out(1.2345678901234e-200, 0), "1.2345678901234e-200");
        assert_eq!(float8out(0.1, 3), "0.1");
        assert_eq!(float8out(0.1, -14), "0.1");
        assert_eq!(float8out(1.0 / 3.0, 0), "0.333333333333333");
        assert_eq!(float8out(123456.0, -14), "1e+05");
        assert_eq!(float4out(1e6, 1), "1e+06");
        assert_eq!(float4out(123456.0, 1), "123456");
        assert_eq!(float4out(1.2345679e-20, 0), "1.23457e-20");
        assert_eq!(float4out(f32::NEG_INFINITY, 0), "-Infinity");
        // macOS %g: a tie rounding down keeps its zeros
        let tie = if cfg!(target_os = "macos") {
            "7.56313444370e+12"
        } else {
            "7.5631344437e+12"
        };
        assert_eq!(float8out(7563134443705.0, -3), tie);
        assert_eq!(float8out(19995.0, -11), "2e+04");
    }

    #[test]
    fn ops() {
        assert_eq!(msg(float8mul(1e200, 1e200)), "value out of range: overflow");
        assert_eq!(
            msg(float8mul(1e-200, 1e-200)),
            "value out of range: underflow"
        );
        assert_eq!(msg(float8div(1.0, 0.0)), "division by zero");
        assert!(float8div(f64::NAN, 0.0).unwrap().is_nan());
        assert_eq!(float8div(42.0, f64::INFINITY).unwrap(), 0.0);
        assert!(float8div(f64::INFINITY, f64::INFINITY).unwrap().is_nan());
        assert_eq!(msg(float4pl(3e38, 3e38)), "value out of range: overflow");
        assert_eq!(float8_cmp(f64::NAN, f64::INFINITY), Ordering::Greater);
        assert_eq!(float8_cmp(-0.0, 0.0), Ordering::Equal);
        assert_eq!(msg(dtof(1e300)), "value out of range: overflow");
        assert_eq!(dtoi4(-2147483648.4).unwrap(), i32::MIN);
        assert_eq!(msg(dtoi4(2147483647.5)), "integer out of range");
        assert_eq!(dtoi2(32767.4).unwrap(), 32767);
        assert_eq!(msg(ftoi2(32767.6)), "smallint out of range");
        assert_eq!(dtoi8(-9223372036854775808.0).unwrap(), i64::MIN);
        assert_eq!(msg(dtoi8(9223372036854775807.0)), "bigint out of range");
        assert_eq!(msg(ftoi8(f32::NAN)), "bigint out of range");
        assert_eq!(dround(2.5), 2.0);
        assert_eq!(
            msg(dsqrt(-1.0)),
            "cannot take square root of a negative number"
        );
    }
}
