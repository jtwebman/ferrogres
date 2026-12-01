//! `money` (by-value i64 cents); matches src/backend/utils/adt/cash.c in the
//! C locale (`lc_monetary = C`): 2 fraction digits, `.` decimal point, `,`
//! groups of 3, `$` currency symbol, `-` sign before the symbol.

use crate::int::division_by_zero;
use crate::{Result, is_space};
use errors::{error, sqlstate};

/// PGLC_localeconv() values for the C locale, after cash.c's defaults.
const FPOINT: i64 = 2;
const SCALE: i64 = 100;

fn out_of_range() -> errors::PgError {
    error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "money out of range")
}

/// `cash_in`.
pub fn cash_in(str: &str) -> Result<i64> {
    let range = || {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "value \"%s\" is out of range for type %s", str, "money"
        )
    };
    let s = str.as_bytes();
    let at = |i: usize| s.get(i).copied().unwrap_or(0);
    let mut i = 0;
    let skip_space = |i: &mut usize| {
        while is_space(at(*i)) {
            *i += 1;
        }
    };
    let (mut value, mut dec, mut sgn, mut seen_dot) = (0i64, 0i64, 1, false);
    skip_space(&mut i);
    if at(i) == b'$' {
        i += 1;
    }
    skip_space(&mut i);
    if at(i) == b'-' || at(i) == b'(' {
        sgn = -1;
        i += 1;
    } else if at(i) == b'+' {
        i += 1;
    }
    skip_space(&mut i);
    if at(i) == b'$' {
        i += 1;
    }
    skip_space(&mut i);
    // the absolute value is built negative (for the most negative number)
    while i < s.len() {
        let c = s[i];
        if c.is_ascii_digit() && (!seen_dot || dec < FPOINT) {
            value = value
                .checked_mul(10)
                .and_then(|v| v.checked_sub((c - b'0') as i64))
                .ok_or_else(range)?;
            if seen_dot {
                dec += 1;
            }
        } else if c == b'.' && !seen_dot {
            seen_dot = true;
        } else if c != b',' {
            break;
        }
        i += 1;
    }
    // round off
    if at(i).is_ascii_digit() && at(i) >= b'5' {
        value = value.checked_sub(1).ok_or_else(range)?;
    }
    while dec < FPOINT {
        value = value.checked_mul(10).ok_or_else(range)?;
        dec += 1;
    }
    while at(i).is_ascii_digit() {
        i += 1;
    }
    while i < s.len() {
        match s[i] {
            c if is_space(c) || c == b')' || c == b'+' || c == b'$' => {}
            b'-' => sgn = -1,
            _ => {
                return Err(error!(
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    "invalid input syntax for type %s: \"%s\"", "money", str
                ));
            }
        }
        i += 1;
    }
    if sgn > 0 {
        value.checked_neg().ok_or_else(range)
    } else {
        Ok(value)
    }
}

/// `cash_out`.
pub fn cash_out(value: i64) -> String {
    let mut u = value.unsigned_abs();
    let mut digits: Vec<u8> = vec![];
    let mut pos = FPOINT;
    loop {
        if pos == 0 {
            digits.push(b'.');
        } else if pos < 0 && pos % 3 == 0 {
            digits.push(b',');
        }
        digits.push(b'0' + (u % 10) as u8);
        u /= 10;
        pos -= 1;
        if u == 0 && pos < 0 {
            break;
        }
    }
    digits.reverse();
    let num = String::from_utf8(digits).unwrap();
    if value < 0 {
        format!("-${num}")
    } else {
        format!("${num}")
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
pub fn cash_numeric(c: i64) -> Result<Vec<u8>> {
    let scale = crate::numeric_round(&crate::int8_numeric(SCALE), FPOINT as i32)?;
    let q = crate::numeric_div(&crate::int8_numeric(c), &scale)?;
    crate::numeric_round(&q, FPOINT as i32)
}

/// `numeric_cash`.
pub fn numeric_cash(n: &[u8]) -> Result<i64> {
    crate::numeric_int8(&crate::numeric_mul(n, &crate::int8_numeric(SCALE))?)
}

/// `int4_cash` / `int8_cash`.
pub fn int8_cash(v: i64) -> Result<i64> {
    v.checked_mul(SCALE).ok_or_else(|| {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "bigint out of range"
        )
    })
}
