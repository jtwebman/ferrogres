//! `money` (by-value i64 cents); matches src/backend/utils/adt/cash.c, with
//! the `lc_monetary` locale's symbols (C: 2 fraction digits, `.` decimal
//! point, `,` groups of 3, `$` currency symbol, `-` sign before the symbol).

use crate::int::division_by_zero;
use crate::locale::Locale;
use crate::{Result, is_space};
use errors::{error, sqlstate};

fn out_of_range() -> errors::PgError {
    error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "money out of range")
}

/// The locale's symbols after cash.c's defaults.
struct Syms<'a> {
    fpoint: i64,
    dsymbol: u8,
    ssymbol: &'a [u8],
    csymbol: &'a [u8],
}

fn syms(l: &Locale) -> Syms<'_> {
    let m = &l.mon;
    // we restrict dsymbol to be a single byte, but not the other symbols
    let dsymbol = if m.mon_decimal_point.len() == 1 {
        m.mon_decimal_point[0]
    } else {
        b'.'
    };
    Syms {
        fpoint: l.frac_digits() as i64,
        dsymbol,
        ssymbol: if m.mon_thousands_sep.is_empty() {
            if dsymbol != b',' { b"," } else { b"." }
        } else {
            &m.mon_thousands_sep
        },
        csymbol: if m.currency_symbol.is_empty() {
            b"$"
        } else {
            &m.currency_symbol
        },
    }
}

/// The scale factor, 10^frac_digits.
fn scale(l: &Locale) -> i64 {
    10i64.pow(l.frac_digits() as u32)
}

/// `cash_in`.
pub fn cash_in(str: &str, loc: &Locale) -> Result<i64> {
    let range = || {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "value \"%s\" is out of range for type %s", str, "money"
        )
    };
    let Syms {
        fpoint,
        dsymbol,
        ssymbol,
        csymbol,
    } = syms(loc);
    let psymbol: &[u8] = if loc.mon.positive_sign.is_empty() {
        b"+"
    } else {
        &loc.mon.positive_sign
    };
    let nsymbol: &[u8] = if loc.mon.negative_sign.is_empty() {
        b"-"
    } else {
        &loc.mon.negative_sign
    };
    let s = str.as_bytes();
    let at = |i: usize| s.get(i).copied().unwrap_or(0);
    let starts = |i: usize, p: &[u8]| s.get(i..).is_some_and(|r| r.starts_with(p));
    let mut i = 0;
    let skip_space = |i: &mut usize| {
        while is_space(at(*i)) {
            *i += 1;
        }
    };
    let (mut value, mut dec, mut sgn, mut seen_dot) = (0i64, 0i64, 1, false);
    skip_space(&mut i);
    if starts(i, csymbol) {
        i += csymbol.len();
    }
    skip_space(&mut i);
    // a leading minus or paren signifies a negative number
    if starts(i, nsymbol) {
        sgn = -1;
        i += nsymbol.len();
    } else if at(i) == b'(' {
        sgn = -1;
        i += 1;
    } else if starts(i, psymbol) {
        i += psymbol.len();
    }
    // allow whitespace and currency symbol after the sign, too
    skip_space(&mut i);
    if starts(i, csymbol) {
        i += csymbol.len();
    }
    skip_space(&mut i);
    // the absolute value is built negative (for the most negative number)
    while i < s.len() {
        let c = s[i];
        if c.is_ascii_digit() && (!seen_dot || dec < fpoint) {
            value = value
                .checked_mul(10)
                .and_then(|v| v.checked_sub((c - b'0') as i64))
                .ok_or_else(range)?;
            if seen_dot {
                dec += 1;
            }
        } else if c == dsymbol && !seen_dot {
            seen_dot = true;
        } else if starts(i, ssymbol) {
            i += ssymbol.len() - 1;
        } else {
            break;
        }
        i += 1;
    }
    // round off
    if at(i).is_ascii_digit() && at(i) >= b'5' {
        value = value.checked_sub(1).ok_or_else(range)?;
    }
    while dec < fpoint {
        value = value.checked_mul(10).ok_or_else(range)?;
        dec += 1;
    }
    while at(i).is_ascii_digit() {
        i += 1;
    }
    while i < s.len() {
        if is_space(s[i]) || s[i] == b')' {
            i += 1;
        } else if starts(i, nsymbol) {
            sgn = -1;
            i += nsymbol.len();
        } else if starts(i, psymbol) {
            i += psymbol.len();
        } else if starts(i, csymbol) {
            i += csymbol.len();
        } else {
            return Err(error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "invalid input syntax for type %s: \"%s\"", "money", str
            ));
        }
    }
    if sgn > 0 {
        value.checked_neg().ok_or_else(range)
    } else {
        Ok(value)
    }
}

/// `cash_out`.
pub fn cash_out(value: i64, loc: &Locale) -> String {
    let Syms {
        fpoint: points,
        dsymbol,
        ssymbol,
        csymbol,
    } = syms(loc);
    let m = &loc.mon;
    // as with frac_digits, range-check mon_grouping
    let mon_group = match m.mon_grouping.first().map_or(0, |&g| g as i8 as i64) {
        g if (1..=6).contains(&g) => g,
        _ => 3,
    };
    let (signsymbol, sign_posn, cs_precedes, sep_by_space): (&[u8], _, _, _) = if value < 0 {
        (
            if m.negative_sign.is_empty() {
                b"-"
            } else {
                &m.negative_sign
            },
            m.n_sign_posn,
            m.n_cs_precedes,
            m.n_sep_by_space,
        )
    } else {
        (
            &m.positive_sign,
            m.p_sign_posn,
            m.p_cs_precedes,
            m.p_sep_by_space,
        )
    };
    let mut u = value.unsigned_abs();
    // built right to left
    let mut digits: Vec<u8> = vec![];
    let mut pos = points;
    loop {
        if points != 0 && pos == 0 {
            digits.push(dsymbol);
        } else if pos < 0 && pos % mon_group == 0 {
            digits.extend(ssymbol.iter().rev());
        }
        digits.push(b'0' + (u % 10) as u8);
        u /= 10;
        pos -= 1;
        if u == 0 && pos < 0 {
            break;
        }
    }
    digits.reverse();
    let num: &[u8] = &digits;
    let sp = |n: i32| -> &'static [u8] {
        if sep_by_space == n { b" " } else { b"" }
    };
    let cat = |parts: &[&[u8]]| String::from_utf8_lossy(&parts.concat()).into_owned();
    match (sign_posn, cs_precedes != 0) {
        (0, true) => cat(&[b"(", csymbol, sp(1), num, b")"]),
        (0, false) => cat(&[b"(", num, sp(1), csymbol, b")"]),
        (2, true) => cat(&[csymbol, sp(1), num, sp(2), signsymbol]),
        (2, false) => cat(&[num, sp(1), csymbol, sp(2), signsymbol]),
        (3, true) => cat(&[signsymbol, sp(2), csymbol, sp(1), num]),
        (3, false) => cat(&[num, sp(1), signsymbol, sp(2), csymbol]),
        (4, true) => cat(&[csymbol, sp(2), signsymbol, sp(1), num]),
        (4, false) => cat(&[num, sp(1), csymbol, sp(2), signsymbol]),
        // 1 and anything else
        (_, true) => cat(&[signsymbol, sp(2), csymbol, sp(1), num]),
        (_, false) => cat(&[signsymbol, sp(2), num, sp(1), csymbol]),
    }
}

pub fn cash_pl(a: i64, b: i64) -> Result<i64> {
    a.checked_add(b).ok_or_else(out_of_range)
}
pub fn cash_mi(a: i64, b: i64) -> Result<i64> {
    a.checked_sub(b).ok_or_else(out_of_range)
}

/// `cash_div_cash`.
pub fn cash_div_cash(a: i64, b: i64) -> Result<f64> {
    if b == 0 {
        return Err(division_by_zero());
    }
    Ok(a as f64 / b as f64)
}

fn from_float(res: f64) -> Result<i64> {
    // FLOAT8_FITS_IN_INT64
    if res.is_nan() || !(-9223372036854775808.0..9223372036854775808.0).contains(&res) {
        return Err(out_of_range());
    }
    Ok(res as i64)
}

/// `cash_mul_float8` (via float8_mul's overflow checks).
pub fn cash_mul_flt8(c: i64, f: f64) -> Result<i64> {
    from_float(crate::float8mul(c as f64, f)?.round_ties_even())
}
/// `cash_div_float8`.
pub fn cash_div_flt8(c: i64, f: f64) -> Result<i64> {
    from_float(crate::float8div(c as f64, f)?.round_ties_even())
}

pub fn cash_mul_int8(c: i64, i: i64) -> Result<i64> {
    c.checked_mul(i).ok_or_else(out_of_range)
}

/// `cash_div_int64`.
pub fn cash_div_int8(c: i64, i: i64) -> Result<i64> {
    if i == 0 {
        return Err(division_by_zero());
    }
    if i == -1 {
        return c.checked_neg().ok_or_else(out_of_range);
    }
    Ok(c / i)
}

/// `append_num_word`: 0..=999 in words.
fn num_word(buf: &mut String, value: i64) {
    const SMALL: [&str; 28] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twenty",
        "thirty",
        "forty",
        "fifty",
        "sixty",
        "seventy",
        "eighty",
        "ninety",
    ];
    let small = |i: i64| SMALL[i as usize];
    let big = |i: i64| SMALL[i as usize + 18];
    let tu = value % 100;
    if value <= 20 {
        buf.push_str(small(value));
        return;
    }
    if tu == 0 {
        buf.push_str(&format!("{} hundred", small(value / 100)));
        return;
    }
    let hundred = if value > 99 {
        format!("{} hundred ", small(value / 100))
    } else {
        String::new()
    };
    let tail = if value % 10 == 0 && tu > 10 {
        big(tu / 10).to_string()
    } else if tu < 20 {
        let and = if value > 99 { "and " } else { "" };
        format!("{and}{}", small(tu))
    } else {
        format!("{} {}", big(tu / 10), small(tu % 10))
    };
    buf.push_str(&hundred);
    buf.push_str(&tail);
}

/// `cash_words`.
pub fn cash_words(value: i64) -> String {
    let mut buf = String::new();
    if value < 0 {
        buf.push_str("minus ");
    }
    let val = value.unsigned_abs();
    let dollars = val / 100;
    let m0 = (val % 100) as i64;
    let parts = [
        (100_000_000_000_000_000u64, " quadrillion "),
        (100_000_000_000_000, " trillion "),
        (100_000_000_000, " billion "),
        (100_000_000, " million "),
        (100_000, " thousand "),
    ];
    for (div, word) in parts {
        let m = (val / div % 1000) as i64;
        if m != 0 {
            num_word(&mut buf, m);
            buf.push_str(word);
        }
    }
    let m1 = (val / 100 % 1000) as i64;
    if m1 != 0 {
        num_word(&mut buf, m1);
    }
    if dollars == 0 {
        buf.push_str("zero");
    }
    buf.push_str(if dollars == 1 {
        " dollar and "
    } else {
        " dollars and "
    });
    num_word(&mut buf, m0);
    buf.push_str(if m0 == 1 { " cent" } else { " cents" });
    let mut b = buf.into_bytes();
    b[0] = b[0].to_ascii_uppercase();
    String::from_utf8(b).unwrap()
}

/// `cash_numeric`.
pub fn cash_numeric(c: i64, loc: &Locale) -> Result<Vec<u8>> {
    let fpoint = loc.frac_digits();
    if fpoint == 0 {
        return Ok(crate::int8_numeric(c));
    }
    let scale = crate::numeric_round(&crate::int8_numeric(scale(loc)), fpoint)?;
    let q = crate::numeric_div(&crate::int8_numeric(c), &scale)?;
    crate::numeric_round(&q, fpoint)
}

/// `numeric_cash`.
pub fn numeric_cash(n: &[u8], loc: &Locale) -> Result<i64> {
    crate::numeric_int8(&crate::numeric_mul(n, &crate::int8_numeric(scale(loc)))?)
}

/// `int4_cash` / `int8_cash`.
pub fn int8_cash(v: i64, loc: &Locale) -> Result<i64> {
    v.checked_mul(scale(loc))
        .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range"))
}
