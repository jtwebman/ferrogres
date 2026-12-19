//! `numeric`: arbitrary precision decimal (src/backend/utils/adt/numeric.c).
//!
//! A numeric [`Datum`](crate::Datum) holds the on-disk bytes minus the
//! varlena header, exactly as stock stores them (little-endian):
//!
//! - NumericShort: `u16 header` (`0x8000` | sign `0x2000` | dscale `<<7`,
//!   6 bits | weight, 7 bits two's complement), then `i16` digits.
//! - NumericLong: `u16 sign|dscale` (`0x0000`/`0x4000`, 14-bit dscale),
//!   `i16 weight`, then `i16` digits.
//! - Special: `u16` `0xC000` NaN, `0xD000` +Inf, `0xF000` -Inf.
//!
//! Digits are base 10000, leading and trailing zero digits stripped. The
//! SQL-callable functions take and return these bytes (`&[u8]` / `Vec<u8>`)
//! and are named after their `pg_proc.prosrc`. Arithmetic happens on the
//! unpacked [`var`] form.

mod agg;
mod var;

use std::cmp::Ordering;

use errors::{args, error, sqlstate};

use crate::hashfn::{hash_bytes, hash_bytes_extended};
use crate::{Result, getbytes, is_space};
pub use agg::*;
use var::*;

pub const NUMERIC_MAX_PRECISION: i32 = 1000;
pub const NUMERIC_MIN_SCALE: i32 = -1000;
pub const NUMERIC_MAX_SCALE: i32 = 1000;

const NUMERIC_SHORT: u16 = 0x8000;
const NUMERIC_SHORT_SIGN_MASK: u16 = 0x2000;
const NUMERIC_SHORT_DSCALE_MASK: u16 = 0x1F80;
const NUMERIC_SHORT_DSCALE_SHIFT: u16 = 7;
const NUMERIC_SHORT_DSCALE_MAX: i32 =
    (NUMERIC_SHORT_DSCALE_MASK >> NUMERIC_SHORT_DSCALE_SHIFT) as i32;
const NUMERIC_SHORT_WEIGHT_SIGN_MASK: u16 = 0x0040;
const NUMERIC_SHORT_WEIGHT_MASK: u16 = 0x003F;
const NUMERIC_DSCALE_MASK: u16 = 0x3FFF;
const NUMERIC_INF_SIGN_MASK: u16 = 0x2000;
const VARHDRSZ: i32 = 4;

/// Read access to a packed numeric (the `NUMERIC_*` macros).
#[derive(Clone, Copy)]
struct Num<'a>(&'a [u8]);

impl<'a> Num<'a> {
    fn header(self) -> u16 {
        u16::from_le_bytes([self.0[0], self.0[1]])
    }
    fn header_is_short(self) -> bool {
        self.header() & 0x8000 != 0
    }
    fn is_short(self) -> bool {
        self.header() & 0xC000 == NUMERIC_SHORT
    }
    fn is_special(self) -> bool {
        self.header() & 0xC000 == 0xC000
    }
    fn is_nan(self) -> bool {
        self.header() == NUMERIC_NAN
    }
    fn is_pinf(self) -> bool {
        self.header() == NUMERIC_PINF
    }
    fn is_ninf(self) -> bool {
        self.header() == NUMERIC_NINF
    }
    fn is_inf(self) -> bool {
        self.header() & !NUMERIC_INF_SIGN_MASK == NUMERIC_PINF
    }
    fn sign(self) -> u16 {
        let h = self.header();
        if self.is_short() {
            if h & NUMERIC_SHORT_SIGN_MASK != 0 {
                NUMERIC_NEG
            } else {
                NUMERIC_POS
            }
        } else if self.is_special() {
            h & 0xF000
        } else {
            h & 0xC000
        }
    }
    fn dscale(self) -> i32 {
        let h = self.header();
        if self.header_is_short() {
            ((h & NUMERIC_SHORT_DSCALE_MASK) >> NUMERIC_SHORT_DSCALE_SHIFT) as i32
        } else {
            (h & NUMERIC_DSCALE_MASK) as i32
        }
    }
    fn weight(self) -> i32 {
        let h = self.header();
        if self.header_is_short() {
            let w = (h & NUMERIC_SHORT_WEIGHT_MASK) as i32;
            if h & NUMERIC_SHORT_WEIGHT_SIGN_MASK != 0 {
                w | !(NUMERIC_SHORT_WEIGHT_MASK as i32)
            } else {
                w
            }
        } else {
            i16::from_le_bytes([self.0[2], self.0[3]]) as i32
        }
    }
    fn digit_bytes(self) -> &'a [u8] {
        &self.0[if self.header_is_short() { 2 } else { 4 }..]
    }
    fn digit_iter(self) -> impl ExactSizeIterator<Item = i16> + 'a {
        let b = self.digit_bytes().as_chunks::<2>().0;
        b.iter().map(|c| i16::from_le_bytes(*c))
    }
    fn digits(self) -> Vec<i16> {
        self.digit_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect()
    }
    /// `init_var_from_num` / `set_var_from_num`
    fn var(self) -> Var {
        Var {
            weight: self.weight(),
            sign: self.sign(),
            dscale: self.dscale(),
            digits: self.digits(),
        }
    }
}

fn num(b: &[u8]) -> Num<'_> {
    Num(b)
}

fn can_be_short(scale: i32, weight: i32) -> bool {
    scale <= NUMERIC_SHORT_DSCALE_MAX
        && weight <= NUMERIC_SHORT_WEIGHT_MASK as i32
        && weight >= -(NUMERIC_SHORT_WEIGHT_MASK as i32 + 1)
}

/// `make_result`: pack a var (strips zero digits, checks the int16 fields).
fn make_result(var: &Var) -> Result<Vec<u8>> {
    if var.is_special() {
        return Ok(var.sign.to_le_bytes().to_vec());
    }
    let lead = var.digits.iter().take_while(|&&d| d == 0).count();
    let mut digits = &var.digits[lead..];
    while let [rest @ .., 0] = digits {
        digits = rest;
    }
    pack(var.sign, var.weight - lead as i32, var.dscale, digits)
}

/// The packed form of a finite value with stripped `digits`, built on
/// the stack for the usual sizes (`T`: `Vec<u8>` or a datum's `Arc<[u8]>`).
fn pack<T: for<'b> From<&'b [u8]>>(
    mut sign: u16,
    mut weight: i32,
    dscale: i32,
    digits: &[i16],
) -> Result<T> {
    if digits.is_empty() {
        weight = 0;
        sign = NUMERIC_POS;
    }
    let mut stack = [0u8; 4 + 2 * 12];
    let mut heap = Vec::new();
    let out: &mut [u8] = if digits.len() <= 12 {
        &mut stack
    } else {
        heap.resize(4 + 2 * digits.len(), 0);
        &mut heap
    };
    let mut len = if can_be_short(dscale, weight) {
        let h = if sign == NUMERIC_NEG {
            NUMERIC_SHORT | NUMERIC_SHORT_SIGN_MASK
        } else {
            NUMERIC_SHORT
        } | ((dscale as u16) << NUMERIC_SHORT_DSCALE_SHIFT)
            | if weight < 0 {
                NUMERIC_SHORT_WEIGHT_SIGN_MASK
            } else {
                0
            }
            | (weight as u16 & NUMERIC_SHORT_WEIGHT_MASK);
        out[..2].copy_from_slice(&h.to_le_bytes());
        2
    } else {
        if weight as i16 as i32 != weight || dscale & NUMERIC_DSCALE_MASK as i32 != dscale {
            return Err(overflow());
        }
        out[..2].copy_from_slice(&(sign | (dscale as u16 & NUMERIC_DSCALE_MASK)).to_le_bytes());
        out[2..4].copy_from_slice(&(weight as i16).to_le_bytes());
        4
    };
    for d in digits {
        out[len..len + 2].copy_from_slice(&d.to_le_bytes());
        len += 2;
    }
    Ok(T::from(&out[..len]))
}

/// A finite value as `m * NBASE^e` when its digits fit an i128: the fast
/// path of add/sub/mul, whose exact results equal the var routines'.
#[inline]
fn small(n: Num) -> Option<(i128, i32)> {
    // (one header read: this runs for every operand)
    let h = n.header();
    let (weight, neg, d) = if h & 0x8000 != 0 {
        let w = (h & NUMERIC_SHORT_WEIGHT_MASK) as i32;
        let w = if h & NUMERIC_SHORT_WEIGHT_SIGN_MASK != 0 {
            w | !(NUMERIC_SHORT_WEIGHT_MASK as i32)
        } else {
            w
        };
        (w, h & NUMERIC_SHORT_SIGN_MASK != 0, &n.0[2..])
    } else {
        let w = i16::from_le_bytes([n.0[2], n.0[3]]) as i32;
        (w, h & 0xC000 == NUMERIC_NEG, &n.0[4..])
    };
    let ch = d.as_chunks::<2>().0;
    let m = if ch.len() <= 4 {
        (ch.iter()).fold(0u64, |m, c| {
            m * NBASE as u64 + u16::from_le_bytes(*c) as u64
        }) as i128
    } else if ch.len() <= 9 {
        (ch.iter()).fold(0i128, |m, c| {
            m * NBASE as i128 + i16::from_le_bytes(*c) as i128
        })
    } else {
        return None;
    };
    Some((if neg { -m } else { m }, weight + 1 - ch.len() as i32))
}

/// A finite numeric as `m * NBASE^e` with its dscale, for arithmetic
/// without packing between steps (the executor chains `a * (1 - b)` this
/// way). Every operation gives the exact value the var routines would, or
/// None when it can't (overflow, a result weight or dscale near the format
/// limits): the caller then packs the operands and runs the general path,
/// so results and errors are those of `numeric_add` etc.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SmallNum {
    m: i128,
    e: i32,
    dscale: i32,
}

/// Results with an exponent beyond this go the general way (they pack, but
/// a further step could leave the int16 weight range).
const SMALL_MAX_E: i32 = 1000;

impl SmallNum {
    /// The value of packed numeric `b`, if finite and short enough.
    #[inline]
    pub fn of(b: &[u8]) -> Option<SmallNum> {
        let n = num(b);
        if n.is_special() {
            return None;
        }
        let (m, e) = small(n)?;
        Some(SmallNum {
            m,
            e,
            dscale: n.dscale(),
        })
    }
    fn checked(m: i128, e: i32, dscale: i32) -> Option<SmallNum> {
        (e.abs() <= SMALL_MAX_E && dscale <= NUMERIC_DSCALE_MASK as i32).then_some(SmallNum {
            m,
            e,
            dscale,
        })
    }
    /// `numeric_add`
    #[inline]
    pub fn checked_add(self, o: SmallNum) -> Option<SmallNum> {
        let (m, e) = small_add((self.m, self.e), (o.m, o.e))?;
        Self::checked(m, e, self.dscale.max(o.dscale))
    }
    /// `numeric_sub`
    #[inline]
    pub fn checked_sub(self, o: SmallNum) -> Option<SmallNum> {
        let (m, e) = small_add((self.m, self.e), (-o.m, o.e))?;
        Self::checked(m, e, self.dscale.max(o.dscale))
    }
    /// `numeric_mul`
    #[inline]
    pub fn checked_mul(self, o: SmallNum) -> Option<SmallNum> {
        // two i64s: one widening multiply, no overflow check
        let m = match (i64::try_from(self.m), i64::try_from(o.m)) {
            (Ok(a), Ok(b)) => a as i128 * b as i128,
            _ => self.m.checked_mul(o.m)?,
        };
        Self::checked(m, self.e + o.e, self.dscale + o.dscale)
    }
    fn of_i64(v: i64) -> SmallNum {
        SmallNum {
            m: v as i128,
            e: 0,
            dscale: 0,
        }
    }
    fn var(self) -> Var {
        let mut v = Var::from_i128(self.m);
        v.weight += self.e;
        v.dscale = self.dscale;
        v
    }
    /// The packed bytes (into a `Vec<u8>` or a datum).
    #[inline]
    pub fn pack<T: for<'b> From<&'b [u8]>>(self) -> Result<T> {
        pack_small(self.m, self.e, self.dscale)
    }
}

/// `x + y` of two [`small`] values, None on overflow.
#[inline]
fn small_add((m1, e1): (i128, i32), (m2, e2): (i128, i32)) -> Option<(i128, i32)> {
    if m1 == 0 {
        return Some((m2, e2));
    }
    if m2 == 0 {
        return Some((m1, e1));
    }
    if e1 == e2 {
        return Some((m1.checked_add(m2)?, e1));
    }
    // the higher-exponent operand scaled down to the other's exponent
    let ((mh, eh), (ml, el)) = if e1 > e2 {
        ((m1, e1), (m2, e2))
    } else {
        ((m2, e2), (m1, e1))
    };
    Some((scale_up(mh, eh - el)?.checked_add(ml)?, el))
}

/// `m * NBASE^by` (by > 0), None on overflow; an i64 `m` by up to 4
/// digits takes one widening multiply (|product| < 2^63 * 10^16 < 2^127).
#[inline(always)]
fn scale_up(m: i128, by: i32) -> Option<i128> {
    const POW: [i64; 5] = [
        1,
        10_000,
        100_000_000,
        1_000_000_000_000,
        10_000_000_000_000_000,
    ];
    if by <= 4
        && let Ok(m) = i64::try_from(m)
    {
        return Some(m as i128 * POW[by as usize] as i128);
    }
    m.checked_mul((NBASE as i128).checked_pow(by as u32)?)
}

/// Pack `m * NBASE^e` (see [`small`]).
fn pack_small<T: for<'b> From<&'b [u8]>>(m: i128, mut e: i32, dscale: i32) -> Result<T> {
    let sign = if m < 0 { NUMERIC_NEG } else { NUMERIC_POS };
    let u = m.unsigned_abs();
    let mut buf = [0i16; 10];
    let mut i = buf.len();
    // u64 division is much cheaper than u128's: use it when the value fits.
    if let Ok(mut u) = u64::try_from(u) {
        while u != 0 {
            i -= 1;
            buf[i] = (u % NBASE as u64) as i16;
            u /= NBASE as u64;
        }
    } else {
        let mut u = u;
        while u != 0 {
            i -= 1;
            buf[i] = (u % NBASE as u128) as i16;
            u /= NBASE as u128;
        }
    }
    let mut digits = &buf[i..];
    while let [rest @ .., 0] = digits {
        digits = rest;
        e += 1;
    }
    pack(sign, e + digits.len() as i32 - 1, dscale, digits)
}

fn special(sign: u16) -> Vec<u8> {
    sign.to_le_bytes().to_vec()
}
fn nan() -> Vec<u8> {
    special(NUMERIC_NAN)
}
fn pinf() -> Vec<u8> {
    special(NUMERIC_PINF)
}
fn ninf() -> Vec<u8> {
    special(NUMERIC_NINF)
}
fn zero() -> Vec<u8> {
    NUMERIC_SHORT.to_le_bytes().to_vec()
}
fn from_small(v: i64) -> Vec<u8> {
    make_result(&Var::from_i64(v)).expect("small values fit")
}

// ---------- typmod ----------

fn is_valid_typmod(typmod: i32) -> bool {
    typmod >= VARHDRSZ
}
fn typmod_precision(typmod: i32) -> i32 {
    ((typmod - VARHDRSZ) >> 16) & 0xffff
}
fn typmod_scale(typmod: i32) -> i32 {
    (((typmod - VARHDRSZ) & 0x7ff) ^ 1024) - 1024
}

/// `make_numeric_typmod` with validation (`make_numeric_typmod_safe`).
pub fn make_numeric_typmod(precision: i32, scale: i32) -> Result<i32> {
    if !(1..=NUMERIC_MAX_PRECISION).contains(&precision) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "NUMERIC precision %d must be between 1 and %d", precision, NUMERIC_MAX_PRECISION
        ));
    }
    if !(NUMERIC_MIN_SCALE..=NUMERIC_MAX_SCALE).contains(&scale) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "NUMERIC scale %d must be between %d and %d",
            scale,
            NUMERIC_MIN_SCALE,
            NUMERIC_MAX_SCALE
        ));
    }
    Ok(((precision << 16) | (scale & 0x7ff)) + VARHDRSZ)
}

/// `numerictypmodin`, given the integer modifiers.
pub fn numerictypmodin(mods: &[i32]) -> Result<i32> {
    match *mods {
        [p, s] => make_numeric_typmod(p, s),
        [p] => make_numeric_typmod(p, 0),
        _ => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid NUMERIC type modifier"
        )),
    }
}

/// `numerictypmodout`
pub fn numerictypmodout(typmod: i32) -> String {
    if is_valid_typmod(typmod) {
        format!("({},{})", typmod_precision(typmod), typmod_scale(typmod))
    } else {
        String::new()
    }
}

/// `numeric_maximum_size`: worst-case size incl. varlena header, or -1.
pub fn numeric_maximum_size(typmod: i32) -> i32 {
    if !is_valid_typmod(typmod) {
        return -1;
    }
    let numeric_digits = (typmod_precision(typmod) + 2 * (DEC_DIGITS - 1)) / DEC_DIGITS;
    8 + numeric_digits * 2
}

/// `apply_typmod`: round to the scale and check the precision.
fn apply_typmod(var: &mut Var, typmod: i32) -> Result<()> {
    if !is_valid_typmod(typmod) {
        return Ok(());
    }
    let precision = typmod_precision(typmod);
    let scale = typmod_scale(typmod);
    let maxdigits = precision - scale;
    round_var(var, scale);
    if var.dscale < 0 {
        var.dscale = 0;
    }
    let mut ddigits = (var.weight + 1) * DEC_DIGITS;
    if ddigits > maxdigits {
        for &dig in &var.digits {
            if dig != 0 {
                ddigits -= match dig {
                    0..10 => 3,
                    10..100 => 2,
                    100..1000 => 1,
                    _ => 0,
                };
                if ddigits > maxdigits {
                    return Err(error!(
                        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                        "numeric field overflow"
                    )
                    .detail(
                        "A field with precision %d, scale %d must round to an absolute value less than %s%d.",
                        args![
                            precision,
                            scale,
                            if maxdigits != 0 { "10^" } else { "" },
                            if maxdigits != 0 { maxdigits } else { 1 }
                        ],
                    ));
                }
                break;
            }
            ddigits -= DEC_DIGITS;
        }
    }
    Ok(())
}

/// `apply_typmod_special`: NaN fits any typmod, infinities fit none.
fn apply_typmod_special(n: Num, typmod: i32) -> Result<()> {
    if n.is_nan() || !is_valid_typmod(typmod) {
        return Ok(());
    }
    Err(error!(
        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
        "numeric field overflow"
    )
    .detail(
        "A field with precision %d, scale %d cannot hold an infinite value.",
        args![typmod_precision(typmod), typmod_scale(typmod)],
    ))
}

/// `numeric(numeric, int4)`: the length coercion function.
pub fn numeric(n: &[u8], typmod: i32) -> Result<Vec<u8>> {
    let nm = num(n);
    if nm.is_special() {
        apply_typmod_special(nm, typmod)?;
        return Ok(n.to_vec());
    }
    if !is_valid_typmod(typmod) {
        return Ok(n.to_vec());
    }
    let precision = typmod_precision(typmod);
    let scale = typmod_scale(typmod);
    let maxdigits = precision - scale;
    let dscale = scale.max(0);
    let ddigits = (nm.weight() + 1) * DEC_DIGITS;
    if ddigits <= maxdigits
        && scale >= nm.dscale()
        && (can_be_short(dscale, nm.weight()) || !nm.is_short())
    {
        let mut new = n.to_vec();
        let h = if nm.is_short() {
            (nm.header() & !NUMERIC_SHORT_DSCALE_MASK)
                | ((dscale as u16) << NUMERIC_SHORT_DSCALE_SHIFT)
        } else {
            nm.sign() | (dscale as u16 & NUMERIC_DSCALE_MASK)
        };
        new[..2].copy_from_slice(&h.to_le_bytes());
        return Ok(new);
    }
    let mut v = nm.var();
    apply_typmod(&mut v, typmod)?;
    make_result(&v)
}

// ---------- I/O ----------

fn invalid_syntax(s: &str) -> errors::PgError {
    error!(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        "invalid input syntax for type %s: \"%s\"", "numeric", s
    )
}

fn at(b: &[u8], i: usize) -> u8 {
    b.get(i).copied().unwrap_or(0)
}

/// `set_var_from_str`: decimal number starting at `cp`; returns the var
/// and the end position. `s` is for error messages.
fn set_var_from_str(s: &str, mut cp: usize) -> Result<(Var, usize)> {
    let b = s.as_bytes();
    let mut have_dp = false;
    let mut sign = NUMERIC_POS;
    let mut dweight: i32 = -1;
    let mut dscale: i32 = 0;
    match at(b, cp) {
        b'+' => cp += 1,
        b'-' => {
            sign = NUMERIC_NEG;
            cp += 1;
        }
        _ => {}
    }
    if at(b, cp) == b'.' {
        have_dp = true;
        cp += 1;
    }
    if !at(b, cp).is_ascii_digit() {
        return Err(invalid_syntax(s));
    }
    let mut dec = Vec::with_capacity(b.len() - cp + 2 * DEC_DIGITS as usize);
    dec.resize(DEC_DIGITS as usize, 0);
    loop {
        let c = at(b, cp);
        if c.is_ascii_digit() {
            dec.push(c - b'0');
            cp += 1;
            if !have_dp {
                dweight += 1;
            } else {
                dscale += 1;
            }
        } else if c == b'.' {
            if have_dp {
                return Err(invalid_syntax(s));
            }
            have_dp = true;
            cp += 1;
            if at(b, cp) == b'_' {
                return Err(invalid_syntax(s));
            }
        } else if c == b'_' {
            cp += 1;
            if !at(b, cp).is_ascii_digit() {
                return Err(invalid_syntax(s));
            }
        } else {
            break;
        }
    }
    let ddigits = dec.len() as i32 - DEC_DIGITS;
    dec.extend([0; DEC_DIGITS as usize - 1]);

    if matches!(at(b, cp), b'e' | b'E') {
        let mut exponent: i64 = 0;
        let mut neg = false;
        cp += 1;
        match at(b, cp) {
            b'+' => cp += 1,
            b'-' => {
                neg = true;
                cp += 1;
            }
            _ => {}
        }
        if !at(b, cp).is_ascii_digit() {
            return Err(invalid_syntax(s));
        }
        loop {
            let c = at(b, cp);
            if c.is_ascii_digit() {
                exponent = exponent * 10 + (c - b'0') as i64;
                cp += 1;
                if exponent > (i32::MAX / 2) as i64 {
                    return Err(overflow());
                }
            } else if c == b'_' {
                cp += 1;
                if !at(b, cp).is_ascii_digit() {
                    return Err(invalid_syntax(s));
                }
            } else {
                break;
            }
        }
        if neg {
            exponent = -exponent;
        }
        dweight += exponent as i32;
        dscale -= exponent as i32;
        dscale = dscale.max(0);
    }

    let weight = if dweight >= 0 {
        (dweight + 1 + DEC_DIGITS - 1) / DEC_DIGITS - 1
    } else {
        -((-dweight - 1) / DEC_DIGITS + 1)
    };
    let offset = (weight + 1) * DEC_DIGITS - (dweight + 1);
    let ndigits = (ddigits + offset + DEC_DIGITS - 1) / DEC_DIGITS;
    let mut i = (DEC_DIGITS - offset) as usize;
    let digits = (0..ndigits)
        .map(|_| {
            let d = dec[i..i + 4].iter().fold(0i16, |a, &x| a * 10 + x as i16);
            i += 4;
            d
        })
        .collect();
    let mut v = Var {
        weight,
        sign,
        dscale,
        digits,
    };
    strip_var(&mut v);
    Ok((v, cp))
}

/// `set_var_from_non_decimal_integer_str`: digits after the `0x`/`0o`/`0b`.
fn set_var_from_non_decimal_integer_str(
    s: &str,
    mut cp: usize,
    sign: u16,
    base: i64,
) -> Result<(Var, usize)> {
    let b = s.as_bytes();
    let firstdigit = cp;
    let value = |c: u8| -> Option<i64> {
        let v = (c as char).to_digit(16)? as i64;
        (v < base).then_some(v)
    };
    let mut dest = Var::zero();
    let add_group = |dest: &Var, tmp: i64, mul: i64| -> Result<Var> {
        let d = mul_var(dest, &Var::from_i64(mul), 0);
        let d = add_var(&d, &Var::from_i64(tmp));
        if d.weight > NUMERIC_WEIGHT_MAX {
            return Err(overflow());
        }
        Ok(d)
    };
    let (mut tmp, mut mul) = (0i64, 1i64);
    loop {
        let c = at(b, cp);
        if let Some(v) = value(c) {
            if mul > i64::MAX / base {
                dest = add_group(&dest, tmp, mul)?;
                tmp = 0;
                mul = 1;
            }
            tmp = tmp * base + v;
            mul *= base;
            cp += 1;
        } else if c == b'_' {
            cp += 1;
            if value(at(b, cp)).is_none() {
                return Err(invalid_syntax(s));
            }
        } else {
            break;
        }
    }
    if cp == firstdigit {
        return Err(invalid_syntax(s));
    }
    dest = add_group(&dest, tmp, mul)?;
    dest.sign = sign;
    Ok((dest, cp))
}

/// [`numeric_in`]'s fast path (COPY of decimal columns): a plain
/// `[+-]digits[.digits]` of at most 15 digits with no typmod, packed
/// straight from its digits; the same bytes as the general path. `None`:
/// anything else (spaces, exponent, `_`, specials, errors) takes that path.
pub fn plain_numeric_in<T: for<'b> From<&'b [u8]>>(b: &[u8], typmod: i32) -> Option<T> {
    if is_valid_typmod(typmod) {
        return None;
    }
    let (neg, rest) = match b {
        [b'-', r @ ..] => (true, r),
        [b'+', r @ ..] => (false, r),
        r => (false, r),
    };
    let (mut m, mut n, mut dscale, mut dp) = (0u64, 0, 0, false);
    for &c in rest {
        if c.is_ascii_digit() {
            m = m * 10 + (c - b'0') as u64;
            n += 1;
            dscale += dp as i32;
        } else if c == b'.' && !dp {
            dp = true;
        } else {
            return None;
        }
        if n > 15 {
            return None;
        }
    }
    if n == 0 {
        return None;
    }
    // m * 10^-dscale as m' * NBASE^e: pad to whole NBASE digits (< 10^18)
    let pad = (DEC_DIGITS - dscale % DEC_DIGITS) % DEC_DIGITS;
    let m = (m * 10u64.pow(pad as u32)) as i128;
    pack_small(
        if neg { -m } else { m },
        -(dscale + pad) / DEC_DIGITS,
        dscale,
    )
    .ok()
}

/// `numeric_in`
pub fn numeric_in(s: &str, typmod: i32) -> Result<Vec<u8>> {
    match plain_numeric_in(s.as_bytes(), typmod) {
        Some(v) => Ok(v),
        None => numeric_in_general(s, typmod),
    }
}

/// [`numeric_in`] without its fast path.
fn numeric_in_general(s: &str, typmod: i32) -> Result<Vec<u8>> {
    let b = s.as_bytes();
    let mut cp = b.iter().take_while(|&&c| c != 0 && is_space(c)).count();
    let numstart = cp;
    let mut sign = NUMERIC_POS;
    match at(b, cp) {
        b'+' => cp += 1,
        b'-' => {
            sign = NUMERIC_NEG;
            cp += 1;
        }
        _ => {}
    }
    let trailing = |cp: usize| -> Result<()> {
        if b[cp.min(b.len())..].iter().all(|&c| is_space(c)) {
            Ok(())
        } else {
            Err(invalid_syntax(s))
        }
    };
    let starts = |at: usize, w: &str| {
        b.len() >= at + w.len() && b[at..at + w.len()].eq_ignore_ascii_case(w.as_bytes())
    };
    if !at(b, cp).is_ascii_digit() && at(b, cp) != b'.' {
        let (res, end) = if starts(numstart, "NaN") {
            (nan(), numstart + 3)
        } else if starts(cp, "Infinity") {
            (
                special(if sign == NUMERIC_POS {
                    NUMERIC_PINF
                } else {
                    NUMERIC_NINF
                }),
                cp + 8,
            )
        } else if starts(cp, "inf") {
            (
                special(if sign == NUMERIC_POS {
                    NUMERIC_PINF
                } else {
                    NUMERIC_NINF
                }),
                cp + 3,
            )
        } else {
            return Err(invalid_syntax(s));
        };
        trailing(end)?;
        apply_typmod_special(num(&res), typmod)?;
        return Ok(res);
    }
    let base = if at(b, cp) == b'0' {
        match at(b, cp + 1) {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 10,
        }
    } else {
        10
    };
    let (mut v, end) = if base == 10 {
        let (mut v, end) = set_var_from_str(s, cp)?;
        v.sign = sign;
        (v, end)
    } else {
        set_var_from_non_decimal_integer_str(s, cp + 2, sign, base)?
    };
    trailing(end)?;
    apply_typmod(&mut v, typmod)?;
    make_result(&v)
}

/// `numeric_out`
pub fn numeric_out(n: &[u8]) -> String {
    let nm = num(n);
    if nm.is_special() {
        return special_text(nm).into();
    }
    get_str_from_var(&nm.var())
}

fn special_text(n: Num) -> &'static str {
    if n.is_pinf() {
        "Infinity"
    } else if n.is_ninf() {
        "-Infinity"
    } else {
        "NaN"
    }
}

/// `numeric_out_sci`: scientific notation with `scale` fractional digits.
pub fn numeric_out_sci(n: &[u8], scale: i32) -> String {
    let nm = num(n);
    if nm.is_special() {
        return special_text(nm).into();
    }
    get_str_from_var_sci(&nm.var(), scale)
}

/// `numeric_normalize`: output without insignificant trailing zeroes.
pub fn numeric_normalize(n: &[u8]) -> String {
    let mut s = numeric_out(n);
    if num(n).is_special() || !s.contains('.') {
        return s;
    }
    s.truncate(s.trim_end_matches('0').trim_end_matches('.').len());
    s
}

/// `numeric_recv`: ndigits, weight, sign, dscale, digits (all int16 BE).
pub fn numeric_recv(buf: &mut &[u8], typmod: i32) -> Result<Vec<u8>> {
    let get16 = |buf: &mut &[u8]| -> Result<u16> {
        let b = getbytes(buf, 2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    };
    let len = get16(buf)?;
    let weight = get16(buf)? as i16 as i32;
    let sign = get16(buf)?;
    if ![
        NUMERIC_POS,
        NUMERIC_NEG,
        NUMERIC_NAN,
        NUMERIC_PINF,
        NUMERIC_NINF,
    ]
    .contains(&sign)
    {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid sign in external \"numeric\" value"
        ));
    }
    let dscale = get16(buf)?;
    if dscale & NUMERIC_DSCALE_MASK != dscale {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid scale in external \"numeric\" value"
        ));
    }
    let mut digits = Vec::with_capacity(len as usize);
    for _ in 0..len {
        let d = get16(buf)? as i16;
        if !(0..NBASE as i16).contains(&d) {
            return Err(error!(
                sqlstate::INVALID_BINARY_REPRESENTATION,
                "invalid digit in external \"numeric\" value"
            ));
        }
        digits.push(d);
    }
    let mut v = Var {
        weight,
        sign,
        dscale: dscale as i32,
        digits,
    };
    if sign == NUMERIC_POS || sign == NUMERIC_NEG {
        let d = v.dscale;
        trunc_var(&mut v, d);
        apply_typmod(&mut v, typmod)?;
        make_result(&v)
    } else {
        let res = make_result(&v)?;
        apply_typmod_special(num(&res), typmod)?;
        Ok(res)
    }
}

/// `numeric_send`
pub fn numeric_send(n: &[u8]) -> Vec<u8> {
    let v = num(n).var();
    let mut out = Vec::with_capacity(8 + 2 * v.digits.len());
    for x in [
        v.digits.len() as u16,
        v.weight as u16,
        v.sign,
        v.dscale as u16,
    ] {
        out.extend(x.to_be_bytes());
    }
    for d in &v.digits {
        out.extend(d.to_be_bytes());
    }
    out
}

// ---------- sign, rounding ----------

/// `numeric_abs` (edits the packed form, like upstream).
pub fn numeric_abs(n: &[u8]) -> Vec<u8> {
    let nm = num(n);
    let mut res = n.to_vec();
    let h = if nm.is_short() {
        nm.header() & !NUMERIC_SHORT_SIGN_MASK
    } else if nm.is_special() {
        nm.header() & !NUMERIC_INF_SIGN_MASK
    } else {
        NUMERIC_POS | nm.dscale() as u16
    };
    res[..2].copy_from_slice(&h.to_le_bytes());
    res
}

/// `numeric_uminus`
pub fn numeric_uminus(n: &[u8]) -> Vec<u8> {
    let nm = num(n);
    let mut res = n.to_vec();
    let h = if nm.is_special() {
        if nm.is_nan() {
            return res;
        }
        nm.header() ^ NUMERIC_INF_SIGN_MASK
    } else if nm.digit_bytes().is_empty() {
        return res;
    } else if nm.is_short() {
        nm.header() ^ NUMERIC_SHORT_SIGN_MASK
    } else if nm.sign() == NUMERIC_POS {
        NUMERIC_NEG | nm.dscale() as u16
    } else {
        NUMERIC_POS | nm.dscale() as u16
    };
    res[..2].copy_from_slice(&h.to_le_bytes());
    res
}

/// `numeric_uplus`
pub fn numeric_uplus(n: &[u8]) -> Vec<u8> {
    n.to_vec()
}

/// `numeric_sign_internal`: -1, 0, 1 (not for NaN).
fn sign_internal(n: Num) -> i32 {
    if n.is_special() {
        if n.is_pinf() { 1 } else { -1 }
    } else if n.digit_bytes().is_empty() {
        0
    } else if n.sign() == NUMERIC_NEG {
        -1
    } else {
        1
    }
}

/// `numeric_sign`
pub fn numeric_sign(n: &[u8]) -> Vec<u8> {
    let nm = num(n);
    if nm.is_nan() {
        return nan();
    }
    from_small(sign_internal(nm) as i64)
}

/// `numeric_round`: round to `scale` digits (negative rounds before the point).
pub fn numeric_round(n: &[u8], scale: i32) -> Result<Vec<u8>> {
    let nm = num(n);
    if nm.is_special() {
        return Ok(n.to_vec());
    }
    let scale = scale
        .max(-(NUMERIC_WEIGHT_MAX + 1) * DEC_DIGITS - 1)
        .min(NUMERIC_DSCALE_MASK as i32);
    let mut v = nm.var();
    round_var(&mut v, scale);
    if scale < 0 {
        v.dscale = 0;
    }
    make_result(&v)
}

/// `numeric_trunc`
pub fn numeric_trunc(n: &[u8], scale: i32) -> Result<Vec<u8>> {
    let nm = num(n);
    if nm.is_special() {
        return Ok(n.to_vec());
    }
    let scale = scale
        .max(-(NUMERIC_WEIGHT_MAX + 1) * DEC_DIGITS)
        .min(NUMERIC_DSCALE_MASK as i32);
    let mut v = nm.var();
    trunc_var(&mut v, scale);
    if scale < 0 {
        v.dscale = 0;
    }
    make_result(&v)
}

/// `numeric_ceil`
pub fn numeric_ceil(n: &[u8]) -> Result<Vec<u8>> {
    let nm = num(n);
    if nm.is_special() {
        return Ok(n.to_vec());
    }
    make_result(&ceil_var(&nm.var()))
}

/// `numeric_floor`
pub fn numeric_floor(n: &[u8]) -> Result<Vec<u8>> {
    let nm = num(n);
    if nm.is_special() {
        return Ok(n.to_vec());
    }
    make_result(&floor_var(&nm.var()))
}

// ---------- comparison, hashing ----------

/// `cmp_numerics`: NaN = NaN > +Inf > finite > -Inf.
pub fn numeric_cmp(a: &[u8], b: &[u8]) -> Ordering {
    let (x, y) = (num(a), num(b));
    let r = if x.is_special() {
        if x.is_nan() {
            if y.is_nan() { 0 } else { 1 }
        } else if x.is_pinf() {
            if y.is_nan() {
                -1
            } else if y.is_pinf() {
                0
            } else {
                1
            }
        } else if y.is_ninf() {
            0
        } else {
            -1
        }
    } else if y.is_special() {
        if y.is_ninf() { 1 } else { -1 }
    } else {
        cmp_packed(x, y)
    };
    r.cmp(&0)
}

/// `cmp_var_common` straight on the packed digits (no decode); the
/// digits are 0..NBASE so the little-endian u16 values compare as i16.
fn cmp_packed(x: Num, y: Num) -> i32 {
    let (d1, d2) = (
        x.digit_bytes().as_chunks::<2>().0,
        y.digit_bytes().as_chunks::<2>().0,
    );
    let (s1, s2) = (x.sign(), y.sign());
    if d1.is_empty() {
        if d2.is_empty() {
            return 0;
        }
        return if s2 == NUMERIC_NEG { 1 } else { -1 };
    }
    if d2.is_empty() {
        return if s1 == NUMERIC_POS { 1 } else { -1 };
    }
    if s1 == NUMERIC_POS {
        if s2 == NUMERIC_NEG {
            return 1;
        }
        return cmp_abs_packed(d1, x.weight(), d2, y.weight());
    }
    if s2 == NUMERIC_POS {
        return -1;
    }
    cmp_abs_packed(d2, y.weight(), d1, x.weight())
}

/// `cmp_abs_common` on packed digits.
fn cmp_abs_packed(d1: &[[u8; 2]], mut w1: i32, d2: &[[u8; 2]], mut w2: i32) -> i32 {
    let g = |c: &[u8; 2]| u16::from_le_bytes(*c);
    let (mut i1, mut i2) = (0, 0);
    while w1 > w2 && i1 < d1.len() {
        if g(&d1[i1]) != 0 {
            return 1;
        }
        i1 += 1;
        w1 -= 1;
    }
    while w2 > w1 && i2 < d2.len() {
        if g(&d2[i2]) != 0 {
            return -1;
        }
        i2 += 1;
        w2 -= 1;
    }
    if w1 == w2 {
        while i1 < d1.len() && i2 < d2.len() {
            let (a, b) = (g(&d1[i1]), g(&d2[i2]));
            i1 += 1;
            i2 += 1;
            if a != b {
                return if a > b { 1 } else { -1 };
            }
        }
    }
    if d1[i1..].iter().any(|c| g(c) != 0) {
        return 1;
    }
    if d2[i2..].iter().any(|c| g(c) != 0) {
        return -1;
    }
    0
}

/// `numeric_smaller`
pub fn numeric_smaller<'a>(a: &'a [u8], b: &'a [u8]) -> &'a [u8] {
    if numeric_cmp(a, b) == Ordering::Less {
        a
    } else {
        b
    }
}

/// `numeric_larger`
pub fn numeric_larger<'a>(a: &'a [u8], b: &'a [u8]) -> &'a [u8] {
    if numeric_cmp(a, b) == Ordering::Greater {
        a
    } else {
        b
    }
}

/// The digits that matter for hashing (no leading/trailing zero digits)
/// and the weight adjusted for skipped leading zeros; None for zero.
fn hash_key(n: Num<'_>) -> Option<(&[u8], i32)> {
    let bytes = n.digit_bytes();
    let d: Vec<i16> = n.digits();
    let start = d.iter().position(|&x| x != 0)?;
    let end = d.iter().rposition(|&x| x != 0).unwrap() + 1;
    Some((&bytes[2 * start..2 * end], n.weight() - start as i32))
}

/// `hash_numeric`: matches stock (NaN and infinities hash to 0, zero to -1).
pub fn hash_numeric(n: &[u8]) -> i32 {
    let nm = num(n);
    if nm.is_special() {
        return 0;
    }
    match hash_key(nm) {
        None => -1,
        Some((k, weight)) => (hash_bytes(k) ^ weight as u32) as i32,
    }
}

/// `hash_numeric_extended`
pub fn hash_numeric_extended(n: &[u8], seed: i64) -> i64 {
    let nm = num(n);
    if nm.is_special() {
        return seed;
    }
    match hash_key(nm) {
        None => seed.wrapping_sub(1),
        Some((k, weight)) => (hash_bytes_extended(k, seed as u64) ^ weight as i64 as u64) as i64,
    }
}

/// `in_range_numeric_numeric`: window frame `RANGE offset PRECEDING/FOLLOWING`.
pub fn in_range_numeric_numeric(
    val: &[u8],
    base: &[u8],
    offset: &[u8],
    sub: bool,
    less: bool,
) -> Result<bool> {
    let (v, b, o) = (num(val), num(base), num(offset));
    if o.is_nan() || o.is_ninf() || o.sign() == NUMERIC_NEG {
        return Err(error!(
            sqlstate::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
            "invalid preceding or following size in window function"
        ));
    }
    Ok(if v.is_nan() {
        if b.is_nan() { true } else { !less }
    } else if b.is_nan() {
        less
    } else if o.is_special() {
        if if sub { b.is_pinf() } else { b.is_ninf() } {
            true
        } else if sub {
            if less { v.is_ninf() } else { true }
        } else if less {
            true
        } else {
            v.is_pinf()
        }
    } else if v.is_special() {
        if v.is_pinf() {
            if b.is_pinf() { true } else { !less }
        } else if b.is_ninf() {
            true
        } else {
            less
        }
    } else if b.is_special() {
        if b.is_ninf() { !less } else { less }
    } else {
        let sum = if sub {
            sub_var(&b.var(), &o.var())
        } else {
            add_var(&b.var(), &o.var())
        };
        let c = cmp_var(&v.var(), &sum);
        if less { c <= 0 } else { c >= 0 }
    })
}

// ---------- arithmetic ----------

/// `numeric_add`
pub fn numeric_add(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    numeric_add_to(a, b)
}

/// [`numeric_add`] into a `Vec<u8>` or a datum's `Arc<[u8]>`.
pub fn numeric_add_to<T: for<'b> From<&'b [u8]> + From<Vec<u8>>>(a: &[u8], b: &[u8]) -> Result<T> {
    let (x, y) = (num(a), num(b));
    if x.is_special() || y.is_special() {
        return Ok(T::from(if x.is_nan() || y.is_nan() {
            nan()
        } else if x.is_pinf() {
            if y.is_ninf() { nan() } else { pinf() }
        } else if x.is_ninf() {
            if y.is_pinf() { nan() } else { ninf() }
        } else if y.is_pinf() {
            pinf()
        } else {
            ninf()
        }));
    }
    if let (Some(a), Some(b)) = (SmallNum::of(a), SmallNum::of(b))
        && let Some(r) = a.checked_add(b)
    {
        return r.pack();
    }
    make_result(&add_var(&x.var(), &y.var())).map(T::from)
}

/// `numeric_sub`
pub fn numeric_sub(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    numeric_sub_to(a, b)
}

/// [`numeric_sub`] into a `Vec<u8>` or a datum's `Arc<[u8]>`.
pub fn numeric_sub_to<T: for<'b> From<&'b [u8]> + From<Vec<u8>>>(a: &[u8], b: &[u8]) -> Result<T> {
    let (x, y) = (num(a), num(b));
    if x.is_special() || y.is_special() {
        return Ok(T::from(if x.is_nan() || y.is_nan() {
            nan()
        } else if x.is_pinf() {
            if y.is_pinf() { nan() } else { pinf() }
        } else if x.is_ninf() {
            if y.is_ninf() { nan() } else { ninf() }
        } else if y.is_pinf() {
            ninf()
        } else {
            pinf()
        }));
    }
    if let (Some(a), Some(b)) = (SmallNum::of(a), SmallNum::of(b))
        && let Some(r) = a.checked_sub(b)
    {
        return r.pack();
    }
    make_result(&sub_var(&x.var(), &y.var())).map(T::from)
}

/// The result of Inf * y or Inf / y by the sign of finite y (0 -> `zero`).
fn inf_times(pos: bool, s: i32, zero: Vec<u8>) -> Vec<u8> {
    match s {
        0 => zero,
        1 if pos => pinf(),
        -1 if !pos => pinf(),
        _ => ninf(),
    }
}

/// `numeric_mul`
pub fn numeric_mul(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    numeric_mul_to(a, b)
}

/// [`numeric_mul`] into a `Vec<u8>` or a datum's `Arc<[u8]>`.
pub fn numeric_mul_to<T: for<'b> From<&'b [u8]> + From<Vec<u8>>>(a: &[u8], b: &[u8]) -> Result<T> {
    let (x, y) = (num(a), num(b));
    if x.is_special() || y.is_special() {
        return Ok(T::from(if x.is_nan() || y.is_nan() {
            nan()
        } else if x.is_special() {
            inf_times(x.is_pinf(), sign_internal(y), nan())
        } else {
            inf_times(y.is_pinf(), sign_internal(x), nan())
        }));
    }
    if let (Some(a), Some(b)) = (SmallNum::of(a), SmallNum::of(b))
        && let Some(r) = a.checked_mul(b)
    {
        return r.pack();
    }
    let (v1, v2) = (x.var(), y.var());
    let mut r = mul_var(&v1, &v2, v1.dscale + v2.dscale);
    if r.dscale > NUMERIC_DSCALE_MASK as i32 {
        round_var(&mut r, NUMERIC_DSCALE_MASK as i32);
    }
    make_result(&r).map(T::from)
}

/// Special-value handling shared by `numeric_div` and `numeric_div_trunc`.
fn div_special(x: Num, y: Num) -> Result<Vec<u8>> {
    if x.is_nan() || y.is_nan() {
        return Ok(nan());
    }
    if x.is_special() {
        if y.is_special() {
            return Ok(nan());
        }
        if sign_internal(y) == 0 {
            return Err(division_by_zero());
        }
        return Ok(inf_times(x.is_pinf(), sign_internal(y), nan()));
    }
    Ok(zero())
}

/// `numeric_div`: scale from `select_div_scale`, rounded.
pub fn numeric_div(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let (x, y) = (num(a), num(b));
    if x.is_special() || y.is_special() {
        return div_special(x, y);
    }
    let (v1, v2) = (x.var(), y.var());
    let rscale = select_div_scale(&v1, &v2);
    make_result(&div_var(&v1, &v2, rscale, true, true)?)
}

/// `numeric_div_trunc`: `div(a, b)`, truncated to an integer.
pub fn numeric_div_trunc(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let (x, y) = (num(a), num(b));
    if x.is_special() || y.is_special() {
        return div_special(x, y);
    }
    make_result(&div_var(&x.var(), &y.var(), 0, false, true)?)
}

/// `numeric_mod`
pub fn numeric_mod(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let (x, y) = (num(a), num(b));
    if x.is_special() || y.is_special() {
        if x.is_nan() || y.is_nan() {
            return Ok(nan());
        }
        if x.is_inf() {
            if sign_internal(y) == 0 {
                return Err(division_by_zero());
            }
            return Ok(nan());
        }
        return Ok(a.to_vec());
    }
    let v2 = y.var();
    if v2.digits.is_empty() || v2.digits[0] == 0 {
        return Err(division_by_zero());
    }
    make_result(&mod_var(&x.var(), &v2)?)
}

/// `numeric_inc`
pub fn numeric_inc(n: &[u8]) -> Result<Vec<u8>> {
    let nm = num(n);
    if nm.is_special() {
        return Ok(n.to_vec());
    }
    make_result(&add_var(&nm.var(), &Var::one()))
}

// ---------- advanced math ----------

/// `numeric_gcd`
pub fn numeric_gcd(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let (x, y) = (num(a), num(b));
    if x.is_special() || y.is_special() {
        return Ok(nan());
    }
    make_result(&gcd_var(&x.var(), &y.var())?)
}

/// `numeric_lcm`
pub fn numeric_lcm(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let (x, y) = (num(a), num(b));
    if x.is_special() || y.is_special() {
        return Ok(nan());
    }
    let (v1, v2) = (x.var(), y.var());
    let mut r = if v1.digits.is_empty() || v2.digits.is_empty() {
        Var::zero()
    } else {
        let g = gcd_var(&v1, &v2)?;
        let q = div_var(&v1, &g, 0, false, true)?;
        let mut r = mul_var(&v2, &q, v2.dscale);
        r.sign = NUMERIC_POS;
        r
    };
    r.dscale = v1.dscale.max(v2.dscale);
    make_result(&r)
}

/// `numeric_fac`: `factorial(int8)`.
pub fn numeric_fac(n: i64) -> Result<Vec<u8>> {
    if n < 0 {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "factorial of a negative number is undefined"
        ));
    }
    if n <= 1 {
        return Ok(from_small(1));
    }
    if n > 32177 {
        return Err(overflow());
    }
    let mut r = Var::from_i64(n);
    for k in (2..n).rev() {
        r = mul_var(&r, &Var::from_i64(k), 0);
    }
    make_result(&r)
}

fn clamp_rscale(rscale: i32, dscale: i32) -> i32 {
    rscale
        .max(dscale)
        .clamp(NUMERIC_MIN_DISPLAY_SCALE, NUMERIC_MAX_DISPLAY_SCALE)
}

/// `numeric_sqrt`
pub fn numeric_sqrt(n: &[u8]) -> Result<Vec<u8>> {
    let nm = num(n);
    if nm.is_special() {
        if nm.is_ninf() {
            return Err(error!(
                sqlstate::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
                "cannot take square root of a negative number"
            ));
        }
        return Ok(n.to_vec());
    }
    let v = nm.var();
    let sweight = v.weight * DEC_DIGITS / 2 + 1;
    let rscale = clamp_rscale(NUMERIC_MIN_SIG_DIGITS - sweight, v.dscale);
    make_result(&sqrt_var(&v, rscale)?)
}

/// `numeric_exp`
#[allow(clippy::approx_constant)] // upstream's truncated log10(e)
pub fn numeric_exp(n: &[u8]) -> Result<Vec<u8>> {
    let nm = num(n);
    if nm.is_special() {
        return Ok(if nm.is_ninf() { zero() } else { n.to_vec() });
    }
    let v = nm.var();
    let val = (to_double_no_overflow(&v) * 0.434294481903252).clamp(
        -NUMERIC_MAX_RESULT_SCALE as f64,
        NUMERIC_MAX_RESULT_SCALE as f64,
    );
    let rscale = clamp_rscale(NUMERIC_MIN_SIG_DIGITS - val as i32, v.dscale);
    make_result(&exp_var(&v, rscale)?)
}

fn log_negative() -> errors::PgError {
    error!(
        sqlstate::INVALID_ARGUMENT_FOR_LOG,
        "cannot take logarithm of a negative number"
    )
}

/// `numeric_ln`
pub fn numeric_ln(n: &[u8]) -> Result<Vec<u8>> {
    let nm = num(n);
    if nm.is_special() {
        if nm.is_ninf() {
            return Err(log_negative());
        }
        return Ok(n.to_vec());
    }
    let v = nm.var();
    let rscale = clamp_rscale(NUMERIC_MIN_SIG_DIGITS - estimate_ln_dweight(&v), v.dscale);
    make_result(&ln_var(&v, rscale)?)
}

/// `numeric_log`: `log(base, x)`.
pub fn numeric_log(base: &[u8], x: &[u8]) -> Result<Vec<u8>> {
    let (b, n) = (num(base), num(x));
    if b.is_special() || n.is_special() {
        if b.is_nan() || n.is_nan() {
            return Ok(nan());
        }
        let (s1, s2) = (sign_internal(b), sign_internal(n));
        if s1 < 0 || s2 < 0 {
            return Err(log_negative());
        }
        if s1 == 0 || s2 == 0 {
            return Err(error!(
                sqlstate::INVALID_ARGUMENT_FOR_LOG,
                "cannot take logarithm of zero"
            ));
        }
        if b.is_pinf() {
            return Ok(if n.is_pinf() { nan() } else { zero() });
        }
        return Ok(pinf());
    }
    make_result(&log_var(&b.var(), &n.var())?)
}

/// `numeric_is_integral`: infinities count as integral, NaN does not.
fn is_integral(n: Num) -> bool {
    if n.is_special() {
        return !n.is_nan();
    }
    let v = n.var();
    v.digits.is_empty() || v.ndigits() <= v.weight + 1
}

/// `numeric_power`
pub fn numeric_power(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let (x, y) = (num(a), num(b));
    let zero_neg = || {
        error!(
            sqlstate::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
            "zero raised to a negative power is undefined"
        )
    };
    let is = |n: Num, v: i64| !n.is_special() && cmp_var(&n.var(), &Var::from_i64(v)) == 0;
    if x.is_special() || y.is_special() {
        if x.is_nan() {
            return Ok(if is(y, 0) { from_small(1) } else { nan() });
        }
        if y.is_nan() {
            return Ok(if is(x, 1) { from_small(1) } else { nan() });
        }
        let (s1, s2) = (sign_internal(x), sign_internal(y));
        if s1 == 0 && s2 < 0 {
            return Err(zero_neg());
        }
        if s1 < 0 && !is_integral(y) {
            return Err(error!(
                sqlstate::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
                "a negative number raised to a non-integer power yields a complex result"
            ));
        }
        if is(x, 1) || s2 == 0 {
            return Ok(from_small(1));
        }
        if s1 == 0 && s2 > 0 {
            return Ok(zero());
        }
        if y.is_inf() {
            let abs_x_gt_one = if x.is_special() {
                true
            } else {
                if is(x, -1) {
                    return Ok(from_small(1));
                }
                let mut v = x.var();
                v.sign = NUMERIC_POS;
                cmp_var(&v, &Var::one()) > 0
            };
            return Ok(if abs_x_gt_one == (s2 > 0) {
                pinf()
            } else {
                zero()
            });
        }
        if x.is_pinf() {
            return Ok(if s2 > 0 { pinf() } else { zero() });
        }
        if s2 < 0 {
            return Ok(zero());
        }
        let v = y.var();
        let odd = !v.digits.is_empty()
            && v.ndigits() == v.weight + 1
            && v.digits[v.digits.len() - 1] & 1 != 0;
        return Ok(if odd { ninf() } else { pinf() });
    }
    if sign_internal(x) == 0 && sign_internal(y) < 0 {
        return Err(zero_neg());
    }
    make_result(&power_var(&x.var(), &y.var())?)
}

/// `numeric_scale`: None (SQL NULL) for NaN and infinities.
pub fn numeric_scale(n: &[u8]) -> Option<i32> {
    let nm = num(n);
    (!nm.is_special()).then(|| nm.dscale())
}

/// `get_min_scale`
fn get_min_scale(v: &Var) -> i32 {
    let Some(last) = v.digits.iter().rposition(|&d| d != 0) else {
        return 0;
    };
    let mut min_scale = (last as i32 - v.weight) * DEC_DIGITS;
    if min_scale <= 0 {
        return 0;
    }
    let mut d = v.digits[last];
    while d % 10 == 0 {
        min_scale -= 1;
        d /= 10;
    }
    min_scale
}

/// `numeric_min_scale`: None (SQL NULL) for NaN and infinities.
pub fn numeric_min_scale(n: &[u8]) -> Option<i32> {
    let nm = num(n);
    (!nm.is_special()).then(|| get_min_scale(&nm.var()))
}

/// `numeric_trim_scale`
pub fn numeric_trim_scale(n: &[u8]) -> Result<Vec<u8>> {
    let nm = num(n);
    if nm.is_special() {
        return Ok(n.to_vec());
    }
    let mut v = nm.var();
    v.dscale = get_min_scale(&v);
    make_result(&v)
}

/// `width_bucket_numeric`
pub fn width_bucket_numeric(
    operand: &[u8],
    bound1: &[u8],
    bound2: &[u8],
    count: i32,
) -> Result<i32> {
    if count <= 0 {
        return Err(error!(
            sqlstate::INVALID_ARGUMENT_FOR_WIDTH_BUCKET_FUNCTION,
            "count must be greater than zero"
        ));
    }
    let (b1, b2) = (num(bound1), num(bound2));
    if b1.is_special() || b2.is_special() {
        if b1.is_nan() || b2.is_nan() {
            return Err(error!(
                sqlstate::INVALID_ARGUMENT_FOR_WIDTH_BUCKET_FUNCTION,
                "lower and upper bounds cannot be NaN"
            ));
        }
        if b1.is_inf() || b2.is_inf() {
            return Err(error!(
                sqlstate::INVALID_ARGUMENT_FOR_WIDTH_BUCKET_FUNCTION,
                "lower and upper bounds must be finite"
            ));
        }
    }
    let count_var = Var::from_i64(count as i64);
    let compute = || -> Result<Var> {
        let o = sub_var(&num(operand).var(), &b1.var());
        let range = sub_var(&b2.var(), &b1.var());
        let o = mul_var(&o, &count_var, o.dscale + count_var.dscale);
        Ok(add_var(&div_var(&o, &range, 0, false, true)?, &Var::one()))
    };
    let result = match numeric_cmp(bound1, bound2) {
        Ordering::Equal => {
            return Err(error!(
                sqlstate::INVALID_ARGUMENT_FOR_WIDTH_BUCKET_FUNCTION,
                "lower bound cannot equal upper bound"
            ));
        }
        Ordering::Less => {
            if numeric_cmp(operand, bound1) == Ordering::Less {
                Var::zero()
            } else if numeric_cmp(operand, bound2) != Ordering::Less {
                add_var(&count_var, &Var::one())
            } else {
                compute()?
            }
        }
        Ordering::Greater => {
            if numeric_cmp(operand, bound1) == Ordering::Greater {
                Var::zero()
            } else if numeric_cmp(operand, bound2) != Ordering::Greater {
                add_var(&count_var, &Var::one())
            } else {
                compute()?
            }
        }
    };
    to_i64(&result)
        .and_then(|v| i32::try_from(v).ok())
        .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range"))
}

/// `generate_series_numeric` / `generate_series_step_numeric` (step
/// defaults to 1): the values from `start` to `stop`.
pub fn generate_series_numeric(
    start: &[u8],
    stop: &[u8],
    step: Option<&[u8]>,
) -> Result<impl Iterator<Item = Result<Vec<u8>>> + use<>> {
    let bad = |n: Num, what: &'static str| -> Result<()> {
        if !n.is_special() {
            return Ok(());
        }
        let m = match (what, n.is_nan()) {
            ("start", true) => "start value cannot be NaN",
            ("start", false) => "start value cannot be infinity",
            ("stop", true) => "stop value cannot be NaN",
            ("stop", false) => "stop value cannot be infinity",
            (_, true) => "step size cannot be NaN",
            (_, false) => "step size cannot be infinity",
        };
        Err(errors::PgError::new(
            errors::Severity::Error,
            sqlstate::INVALID_PARAMETER_VALUE,
            m,
            vec![],
        ))
    };
    bad(num(start), "start")?;
    bad(num(stop), "stop")?;
    let step = match step {
        Some(s) => {
            bad(num(s), "step")?;
            let v = num(s).var();
            if v.digits.is_empty() {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "step size cannot equal zero"
                ));
            }
            v
        }
        None => Var::one(),
    };
    let mut current = num(start).var();
    let stop = num(stop).var();
    Ok(std::iter::from_fn(move || {
        let c = cmp_var(&current, &stop);
        if (step.sign == NUMERIC_POS && c <= 0) || (step.sign == NUMERIC_NEG && c >= 0) {
            let r = make_result(&current);
            current = add_var(&current, &step);
            Some(r)
        } else {
            None
        }
    }))
}

// ---------- casts ----------

/// `int8_numeric` (also int2/int4: `int64_to_numeric`).
pub fn int8_numeric(v: i64) -> Vec<u8> {
    from_small(v)
}

/// `int64_div_fast_to_numeric`: val1 / 10^log10val2, exactly.
pub fn int64_div_fast_to_numeric(val1: i64, log10val2: i32) -> Result<Vec<u8>> {
    let rscale = log10val2.max(0);
    let mut w = log10val2 / DEC_DIGITS;
    let mut m = log10val2 % DEC_DIGITS;
    if m < 0 {
        m += DEC_DIGITS;
        w -= 1;
    }
    let mut r = if m > 0 {
        w += 1;
        Var::from_i128(val1 as i128 * 10i128.pow((DEC_DIGITS - m) as u32))
    } else {
        Var::from_i64(val1)
    };
    r.weight -= w;
    r.dscale = rscale;
    make_result(&r)
}

fn cant_convert(n: Num, typ: &'static str) -> errors::PgError {
    if n.is_nan() {
        error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot convert NaN to %s", typ
        )
    } else {
        error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot convert infinity to %s", typ
        )
    }
}

/// Round to an integer, None on i64 overflow; errors for NaN/Inf.
fn to_int(n: &[u8], typ: &'static str) -> Result<Option<i64>> {
    let nm = num(n);
    if nm.is_special() {
        return Err(cant_convert(nm, typ));
    }
    Ok(to_i64(&nm.var()))
}

/// `numeric_int8`
pub fn numeric_int8(n: &[u8]) -> Result<i64> {
    to_int(n, "bigint")?
        .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range"))
}

/// `numeric_int4`
pub fn numeric_int4(n: &[u8]) -> Result<i32> {
    to_int(n, "integer")?
        .and_then(|v| i32::try_from(v).ok())
        .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range"))
}

/// `numeric_int2`
pub fn numeric_int2(n: &[u8]) -> Result<i16> {
    to_int(n, "smallint")?
        .and_then(|v| i16::try_from(v).ok())
        .ok_or_else(|| {
            error!(
                sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                "smallint out of range"
            )
        })
}

/// `numeric_pg_lsn`
pub fn numeric_pg_lsn(n: &[u8]) -> Result<u64> {
    let nm = num(n);
    if nm.is_special() {
        return Err(cant_convert(nm, "pg_lsn"));
    }
    to_u64(&nm.var())
        .ok_or_else(|| error!(sqlstate::INVALID_PARAMETER_VALUE, "pg_lsn out of range"))
}

/// float -> numeric through `%.<digits>g` text, like upstream.
fn float_numeric(v: f64, digits: usize) -> Result<Vec<u8>> {
    if v.is_nan() {
        return Ok(nan());
    }
    if v.is_infinite() {
        return Ok(if v < 0.0 { ninf() } else { pinf() });
    }
    make_result(&set_var_from_str(&errors::fmt_g(v, digits), 0)?.0)
}

/// `float8_numeric` (`%.15g`)
pub fn float8_numeric(v: f64) -> Result<Vec<u8>> {
    float_numeric(v, 15)
}

/// `float4_numeric` (`%.6g`)
pub fn float4_numeric(v: f32) -> Result<Vec<u8>> {
    float_numeric(v as f64, 6)
}

/// `numeric_float8`: float8in of the text form (so its range errors).
pub fn numeric_float8(n: &[u8]) -> Result<f64> {
    let nm = num(n);
    if nm.is_special() {
        return Ok(if nm.is_pinf() {
            f64::INFINITY
        } else if nm.is_ninf() {
            f64::NEG_INFINITY
        } else {
            f64::NAN
        });
    }
    crate::float8in(&numeric_out(n))
}

/// `numeric_is_nan`.
pub fn numeric_is_nan(n: &[u8]) -> bool {
    num(n).is_nan()
}

/// `numeric_float8_no_overflow`: out of range gives +-Inf, no error.
pub fn numeric_float8_no_overflow(n: &[u8]) -> f64 {
    let nm = num(n);
    if nm.is_special() {
        return numeric_float8(n).unwrap();
    }
    to_double_no_overflow(&nm.var())
}

/// `numeric_float4`
pub fn numeric_float4(n: &[u8]) -> Result<f32> {
    let nm = num(n);
    if nm.is_special() {
        return Ok(numeric_float8(n)? as f32);
    }
    crate::float4in(&numeric_out(n))
}

#[cfg(test)]
mod tests;

/// `random_numeric` / `random_var`: a uniform value in `[rmin, rmax]` with
/// the larger of their scales. `uint64_range(lo, hi)` is the caller's PRNG
/// (`pg_prng_uint64_range`), so a seeded session gets stock's values.
pub fn random_numeric(
    rmin: &[u8],
    rmax: &[u8],
    uint64_range: &mut dyn FnMut(u64, u64) -> u64,
) -> Result<Vec<u8>> {
    let bad = |m: &'static str| {
        errors::PgError::new(
            errors::Severity::Error,
            sqlstate::INVALID_PARAMETER_VALUE,
            m,
            vec![],
        )
    };
    for (n, nan, inf) in [
        (
            rmin,
            "lower bound cannot be NaN",
            "lower bound cannot be infinity",
        ),
        (
            rmax,
            "upper bound cannot be NaN",
            "upper bound cannot be infinity",
        ),
    ] {
        let n = num(n);
        if n.is_special() {
            return Err(bad(if n.is_nan() { nan } else { inf }));
        }
    }
    let (rmin, rmax) = (num(rmin).var(), num(rmax).var());
    let rscale = rmin.dscale.max(rmax.dscale);
    let rlen = sub_var(&rmax, &rmin);
    if rlen.sign == NUMERIC_NEG {
        return Err(bad("lower bound must be less than or equal to upper bound"));
    }
    if rlen.digits.is_empty() {
        let mut r = rmin.clone();
        r.dscale = rscale;
        return make_result(&r);
    }
    let res_ndigits = (rlen.weight + 1 + (rscale + DEC_DIGITS - 1) / DEC_DIGITS) as usize;
    let n = ((rscale + DEC_DIGITS - 1) / DEC_DIGITS) * DEC_DIGITS - rscale;
    let pow10 = 10u64.pow(n as u32);
    let nbase = NBASE as u64;
    let mut rlen64 = rlen.digits[0] as u64;
    let mut rlen64_ndigits = 1;
    while rlen64_ndigits < res_ndigits && rlen64_ndigits < 4 {
        rlen64 *= nbase;
        if rlen64_ndigits < rlen.digits.len() {
            rlen64 += rlen.digits[rlen64_ndigits] as u64;
        }
        rlen64_ndigits += 1;
    }
    loop {
        let mut digits = vec![0i16; res_ndigits];
        let mut rand = if rlen64_ndigits == res_ndigits && pow10 != 1 {
            uint64_range(0, rlen64 / pow10) * pow10
        } else {
            uint64_range(0, rlen64)
        };
        for i in (0..rlen64_ndigits).rev() {
            digits[i] = (rand % nbase) as i16;
            rand /= nbase;
        }
        let whole = if pow10 != 1 {
            res_ndigits - 1
        } else {
            res_ndigits
        };
        let mut i = rlen64_ndigits;
        while i + 3 < whole {
            let mut rand = uint64_range(0, nbase.pow(4) - 1);
            for _ in 0..4 {
                digits[i] = (rand % nbase) as i16;
                rand /= nbase;
                i += 1;
            }
        }
        while i < whole {
            digits[i] = uint64_range(0, nbase - 1) as i16;
            i += 1;
        }
        if i < res_ndigits {
            digits[i] = (uint64_range(0, nbase / pow10 - 1) * pow10) as i16;
        }
        let mut result = Var {
            weight: rlen.weight,
            sign: NUMERIC_POS,
            dscale: rscale,
            digits,
        };
        strip_var(&mut result);
        if cmp_var(&result, &rlen) <= 0 {
            return make_result(&add_var(&result, &rmin));
        }
    }
}
