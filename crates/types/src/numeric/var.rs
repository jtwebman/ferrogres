// Upstream's truncated constants (0.434294481903252 etc.) are kept as is:
// the exact std constants could change the chosen scales.
#![allow(clippy::approx_constant)]

//! `NumericVar`: the unpacked arithmetic format and the variable-level
//! algorithms of src/backend/utils/adt/numeric.c. Digits are base NBASE
//! (10000), most significant first; the first digit is multiplied by
//! NBASE^weight. Every function here matches its upstream namesake digit for
//! digit (including the truncated multiplication and the approximate
//! division used by the transcendental functions), since results are
//! compared byte for byte against stock Postgres.

use errors::{error, sqlstate};

use crate::Result;

pub(crate) const NBASE: i32 = 10000;
const HALF_NBASE: i32 = 5000;
pub(crate) const DEC_DIGITS: i32 = 4;
const MUL_GUARD_DIGITS: i32 = 2;
const DIV_GUARD_DIGITS: i32 = 4;
const NBASE_SQR: i64 = (NBASE as i64) * (NBASE as i64);

pub(crate) const NUMERIC_POS: u16 = 0x0000;
pub(crate) const NUMERIC_NEG: u16 = 0x4000;
pub(crate) const NUMERIC_NAN: u16 = 0xC000;
pub(crate) const NUMERIC_PINF: u16 = 0xD000;
pub(crate) const NUMERIC_NINF: u16 = 0xF000;

pub(crate) const NUMERIC_MAX_DISPLAY_SCALE: i32 = 1000;
pub(crate) const NUMERIC_MIN_DISPLAY_SCALE: i32 = 0;
pub(crate) const NUMERIC_MAX_RESULT_SCALE: i32 = 2000;
pub(crate) const NUMERIC_MIN_SIG_DIGITS: i32 = 16;
pub(crate) const NUMERIC_WEIGHT_MAX: i32 = i16::MAX as i32;

const ROUND_POWERS: [i32; 4] = [0, 1000, 100, 10];

/// A NumericVar. `digits.len()` is upstream's `ndigits`.
#[derive(Clone, Debug, Default)]
pub(crate) struct Var {
    pub weight: i32,
    pub sign: u16,
    pub dscale: i32,
    pub digits: Vec<i16>,
}

pub(crate) fn overflow() -> errors::PgError {
    error!(
        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
        "value overflows numeric format"
    )
}

pub(crate) fn division_by_zero() -> errors::PgError {
    error!(sqlstate::DIVISION_BY_ZERO, "division by zero")
}

impl Var {
    pub fn ndigits(&self) -> i32 {
        self.digits.len() as i32
    }
    pub fn zero() -> Var {
        Var::default()
    }
    /// `zero_var` with a display scale.
    pub fn zero_scale(dscale: i32) -> Var {
        Var {
            dscale,
            ..Var::default()
        }
    }
    pub fn one() -> Var {
        Var::small(1)
    }
    fn small(d: i16) -> Var {
        Var {
            digits: vec![d],
            ..Var::default()
        }
    }
    pub fn is_special(&self) -> bool {
        self.sign & 0xC000 == 0xC000
    }
    /// `int64_to_numericvar` (and `int128_to_numericvar`).
    pub fn from_i128(v: i128) -> Var {
        let mut u = v.unsigned_abs();
        let mut digits = Vec::new();
        while u != 0 {
            digits.push((u % NBASE as u128) as i16);
            u /= NBASE as u128;
        }
        digits.reverse();
        Var {
            weight: if digits.is_empty() {
                0
            } else {
                digits.len() as i32 - 1
            },
            sign: if v < 0 { NUMERIC_NEG } else { NUMERIC_POS },
            dscale: 0,
            digits,
        }
    }
    pub fn from_i64(v: i64) -> Var {
        Var::from_i128(v as i128)
    }
    fn digit(&self, i: i32) -> i32 {
        if i >= 0 && i < self.ndigits() {
            self.digits[i as usize] as i32
        } else {
            0
        }
    }
}

/// `strip_var`
pub(crate) fn strip_var(var: &mut Var) {
    let lead = var.digits.iter().take_while(|&&d| d == 0).count();
    if lead > 0 {
        var.digits.drain(..lead);
        var.weight -= lead as i32;
    }
    while var.digits.last() == Some(&0) {
        var.digits.pop();
    }
    if var.digits.is_empty() {
        var.sign = NUMERIC_POS;
        var.weight = 0;
    }
}

/// `round_var`: round to `rscale` decimal digits after the point (may be
/// negative). Sets dscale; does not strip.
pub(crate) fn round_var(var: &mut Var, rscale: i32) {
    var.dscale = rscale;
    let di = (var.weight + 1) * DEC_DIGITS + rscale;
    if di < 0 {
        var.digits.clear();
        var.weight = 0;
        var.sign = NUMERIC_POS;
        return;
    }
    let mut ndigits = (di + DEC_DIGITS - 1) / DEC_DIGITS;
    let di = di % DEC_DIGITS;
    if !(ndigits < var.ndigits() || (ndigits == var.ndigits() && di > 0)) {
        return;
    }
    let mut carry;
    if di == 0 {
        carry = (var.digits[ndigits as usize] as i32 >= HALF_NBASE) as i32;
        var.digits.truncate(ndigits as usize);
    } else {
        var.digits.truncate(ndigits as usize);
        let mut pow10 = ROUND_POWERS[di as usize];
        ndigits -= 1;
        let d = &mut var.digits[ndigits as usize];
        let extra = *d as i32 % pow10;
        *d -= extra as i16;
        carry = 0;
        if extra >= pow10 / 2 {
            pow10 += *d as i32;
            if pow10 >= NBASE {
                pow10 -= NBASE;
                carry = 1;
            }
            *d = pow10 as i16;
        }
    }
    while carry != 0 {
        if ndigits == 0 {
            // Carry into the spare digit before the first one.
            var.digits.insert(0, carry as i16);
            var.weight += 1;
            break;
        }
        ndigits -= 1;
        carry += var.digits[ndigits as usize] as i32;
        if carry >= NBASE {
            var.digits[ndigits as usize] = (carry - NBASE) as i16;
            carry = 1;
        } else {
            var.digits[ndigits as usize] = carry as i16;
            carry = 0;
        }
    }
}

/// `trunc_var`: truncate toward zero at `rscale` digits (may be negative).
pub(crate) fn trunc_var(var: &mut Var, rscale: i32) {
    var.dscale = rscale;
    let di = (var.weight + 1) * DEC_DIGITS + rscale;
    if di <= 0 {
        var.digits.clear();
        var.weight = 0;
        var.sign = NUMERIC_POS;
        return;
    }
    let ndigits = (di + DEC_DIGITS - 1) / DEC_DIGITS;
    if ndigits <= var.ndigits() {
        var.digits.truncate(ndigits as usize);
        let di = di % DEC_DIGITS;
        if di > 0 {
            let pow10 = ROUND_POWERS[di as usize];
            let d = &mut var.digits[ndigits as usize - 1];
            *d -= (*d as i32 % pow10) as i16;
        }
    }
}

/// `cmp_abs_common`
pub(crate) fn cmp_abs_common(d1: &[i16], mut w1: i32, d2: &[i16], mut w2: i32) -> i32 {
    let (mut i1, mut i2) = (0, 0);
    while w1 > w2 && i1 < d1.len() {
        if d1[i1] != 0 {
            return 1;
        }
        i1 += 1;
        w1 -= 1;
    }
    while w2 > w1 && i2 < d2.len() {
        if d2[i2] != 0 {
            return -1;
        }
        i2 += 1;
        w2 -= 1;
    }
    if w1 == w2 {
        while i1 < d1.len() && i2 < d2.len() {
            let stat = d1[i1] as i32 - d2[i2] as i32;
            i1 += 1;
            i2 += 1;
            if stat != 0 {
                return if stat > 0 { 1 } else { -1 };
            }
        }
    }
    if d1[i1..].iter().any(|&d| d != 0) {
        return 1;
    }
    if d2[i2..].iter().any(|&d| d != 0) {
        return -1;
    }
    0
}

pub(crate) fn cmp_abs(a: &Var, b: &Var) -> i32 {
    cmp_abs_common(&a.digits, a.weight, &b.digits, b.weight)
}

/// `cmp_var_common`
pub(crate) fn cmp_var_common(d1: &[i16], w1: i32, s1: u16, d2: &[i16], w2: i32, s2: u16) -> i32 {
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
        return cmp_abs_common(d1, w1, d2, w2);
    }
    if s2 == NUMERIC_POS {
        return -1;
    }
    cmp_abs_common(d2, w2, d1, w1)
}

pub(crate) fn cmp_var(a: &Var, b: &Var) -> i32 {
    cmp_var_common(&a.digits, a.weight, a.sign, &b.digits, b.weight, b.sign)
}

/// `add_abs`
fn add_abs(var1: &Var, var2: &Var) -> Var {
    let res_weight = var1.weight.max(var2.weight) + 1;
    let res_dscale = var1.dscale.max(var2.dscale);
    let rscale1 = var1.ndigits() - var1.weight - 1;
    let rscale2 = var2.ndigits() - var2.weight - 1;
    let res_rscale = rscale1.max(rscale2);
    let res_ndigits = (res_rscale + res_weight + 1).max(1);
    let mut digits = vec![0i16; res_ndigits as usize];
    let mut i1 = res_rscale + var1.weight + 1;
    let mut i2 = res_rscale + var2.weight + 1;
    let mut carry = 0;
    for i in (0..res_ndigits as usize).rev() {
        i1 -= 1;
        i2 -= 1;
        carry += var1.digit(i1) + var2.digit(i2);
        if carry >= NBASE {
            digits[i] = (carry - NBASE) as i16;
            carry = 1;
        } else {
            digits[i] = carry as i16;
            carry = 0;
        }
    }
    let mut r = Var {
        weight: res_weight,
        sign: NUMERIC_POS,
        dscale: res_dscale,
        digits,
    };
    strip_var(&mut r);
    r
}

/// `sub_abs`: |var1| - |var2|, requires |var1| >= |var2|.
fn sub_abs(var1: &Var, var2: &Var) -> Var {
    let res_weight = var1.weight;
    let res_dscale = var1.dscale.max(var2.dscale);
    let rscale1 = var1.ndigits() - var1.weight - 1;
    let rscale2 = var2.ndigits() - var2.weight - 1;
    let res_rscale = rscale1.max(rscale2);
    let res_ndigits = (res_rscale + res_weight + 1).max(1);
    let mut digits = vec![0i16; res_ndigits as usize];
    let mut i1 = res_rscale + var1.weight + 1;
    let mut i2 = res_rscale + var2.weight + 1;
    let mut borrow = 0;
    for i in (0..res_ndigits as usize).rev() {
        i1 -= 1;
        i2 -= 1;
        borrow += var1.digit(i1) - var2.digit(i2);
        if borrow < 0 {
            digits[i] = (borrow + NBASE) as i16;
            borrow = -1;
        } else {
            digits[i] = borrow as i16;
            borrow = 0;
        }
    }
    let mut r = Var {
        weight: res_weight,
        sign: NUMERIC_POS,
        dscale: res_dscale,
        digits,
    };
    strip_var(&mut r);
    r
}

/// `add_var`
pub(crate) fn add_var(var1: &Var, var2: &Var) -> Var {
    let signed = |mut r: Var, sign| {
        r.sign = sign;
        r
    };
    let zero = || Var::zero_scale(var1.dscale.max(var2.dscale));
    match (var1.sign == NUMERIC_POS, var2.sign == NUMERIC_POS) {
        (true, true) => signed(add_abs(var1, var2), NUMERIC_POS),
        (false, false) => signed(add_abs(var1, var2), NUMERIC_NEG),
        (true, false) => match cmp_abs(var1, var2) {
            0 => zero(),
            1 => signed(sub_abs(var1, var2), NUMERIC_POS),
            _ => signed(sub_abs(var2, var1), NUMERIC_NEG),
        },
        (false, true) => match cmp_abs(var1, var2) {
            0 => zero(),
            1 => signed(sub_abs(var1, var2), NUMERIC_NEG),
            _ => signed(sub_abs(var2, var1), NUMERIC_POS),
        },
    }
}

/// `sub_var`
pub(crate) fn sub_var(var1: &Var, var2: &Var) -> Var {
    let mut neg2 = var2.clone();
    neg2.sign = if var2.sign == NUMERIC_POS {
        NUMERIC_NEG
    } else {
        NUMERIC_POS
    };
    add_var(var1, &neg2)
}

/// `mul_var`: var1 * var2 rounded to `rscale`. Ignores input digits that
/// can only affect positions beyond rscale + MUL_GUARD_DIGITS, exactly like
/// upstream, so truncated products match.
pub(crate) fn mul_var(var1: &Var, var2: &Var, rscale: i32) -> Var {
    let (var1, var2) = if var1.ndigits() > var2.ndigits() {
        (var2, var1)
    } else {
        (var1, var2)
    };
    let n1 = var1.ndigits();
    let n2 = var2.ndigits();
    if n1 == 0 {
        return Var::zero_scale(rscale);
    }
    let res_sign = if var1.sign == var2.sign {
        NUMERIC_POS
    } else {
        NUMERIC_NEG
    };
    if n1 <= 6 && rscale == var1.dscale + var2.dscale {
        // mul_var_short: the exact product.
        let mut acc = vec![0u64; (n1 + n2) as usize];
        for (i1, &a) in var1.digits.iter().enumerate() {
            for (i2, &b) in var2.digits.iter().enumerate() {
                acc[i1 + i2 + 1] += a as u64 * b as u64;
            }
        }
        let mut digits = vec![0i16; acc.len()];
        let mut carry = 0u64;
        for i in (0..acc.len()).rev() {
            let t = acc[i] + carry;
            digits[i] = (t % NBASE as u64) as i16;
            carry = t / NBASE as u64;
        }
        let mut r = Var {
            weight: var1.weight + var2.weight + 1,
            sign: res_sign,
            dscale: var1.dscale + var2.dscale,
            digits,
        };
        strip_var(&mut r);
        return r;
    }

    let mut p1 = (n1 + 1) / 2;
    let mut p2 = (n2 + 1) / 2;
    let res_ndigits = n1 + n2;
    let mut res_pairs = res_ndigits / 2 + 1;
    let pair_offset = res_pairs - p1 - p2 + 1;
    let res_weight =
        var1.weight + var2.weight + 1 + 2 * res_pairs - res_ndigits - (n1 & 1) - (n2 & 1);
    let maxdigits = res_weight + 1 + (rscale + DEC_DIGITS - 1) / DEC_DIGITS + MUL_GUARD_DIGITS;
    let maxpairs = maxdigits / 2 + 1;
    res_pairs = res_pairs.min(maxpairs);
    if res_pairs <= pair_offset {
        return Var::zero_scale(rscale);
    }
    p1 = p1.min(res_pairs - pair_offset);
    p2 = p2.min(res_pairs - pair_offset);

    let pair = |v: &Var, i: i32| -> u64 { (v.digit(2 * i) * NBASE + v.digit(2 * i + 1)) as u64 };
    let var2pairs: Vec<u64> = (0..p2).map(|i| pair(var2, i)).collect();
    let mut dig = vec![0u64; res_pairs as usize];
    let nsqr = NBASE_SQR as u64;
    let limit = (u64::MAX - u64::MAX / nsqr) / (nsqr - 1);
    let mut maxdig = 0u64;
    for i1 in (0..p1).rev() {
        let p = pair(var1, i1);
        if i1 == p1 - 1 {
            maxdig = p;
        } else {
            if p == 0 {
                continue;
            }
            maxdig += p;
            if maxdig > limit {
                let mut carry = 0;
                for d in dig.iter_mut().rev() {
                    let newdig = *d + carry;
                    carry = newdig / nsqr;
                    *d = newdig - carry * nsqr;
                }
                maxdig = 1 + p;
            }
        }
        let i2limit = p2.min(res_pairs - i1 - pair_offset);
        let off = (i1 + pair_offset) as usize;
        for i2 in 0..i2limit.max(0) as usize {
            dig[off + i2] += p * var2pairs[i2];
        }
    }
    let mut digits = vec![0i16; 2 * res_pairs as usize];
    let mut carry = 0;
    for i in (0..res_pairs as usize).rev() {
        let newdig = dig[i] + carry;
        carry = newdig / nsqr;
        let nd = (newdig - carry * nsqr) as u32;
        digits[2 * i + 1] = (nd % NBASE as u32) as i16;
        digits[2 * i] = (nd / NBASE as u32) as i16;
    }
    let mut r = Var {
        weight: res_weight,
        sign: res_sign,
        dscale: 0,
        digits,
    };
    round_var(&mut r, rscale);
    strip_var(&mut r);
    r
}

/// `div_var`: var1 / var2 to `rscale` digits, rounded or truncated. With
/// `exact` false, quotient digits beyond rscale + DIV_GUARD_DIGITS are
/// approximated the way upstream does (only matters for long divisors).
pub(crate) fn div_var(
    var1: &Var,
    var2: &Var,
    rscale: i32,
    round: bool,
    exact: bool,
) -> Result<Var> {
    let n1 = var1.ndigits();
    let n2 = var2.ndigits();
    if n2 == 0 || var2.digits[0] == 0 {
        return Err(division_by_zero());
    }
    if n2 <= 4 {
        let mut idivisor = 0i64;
        for &d in &var2.digits {
            idivisor = idivisor * NBASE as i64 + d as i64;
        }
        if var2.sign == NUMERIC_NEG {
            idivisor = -idivisor;
        }
        return div_var_int(var1, idivisor, var2.weight - (n2 - 1), rscale, round);
    }
    if n1 == 0 {
        return Ok(Var::zero_scale(rscale));
    }
    let exact = exact || n2 <= 2 * (DIV_GUARD_DIGITS + 2);
    let res_sign = if var1.sign == var2.sign {
        NUMERIC_POS
    } else {
        NUMERIC_NEG
    };
    let res_weight = var1.weight - var2.weight + 1;
    let mut res_ndigits = (res_weight + 1 + (rscale + DEC_DIGITS - 1) / DEC_DIGITS).max(1);
    if round {
        res_ndigits += 1;
    }
    if !exact {
        res_ndigits += DIV_GUARD_DIGITS;
    }
    let mut p1 = (n1 + 1) / 2;
    let mut p2 = (n2 + 1) / 2;
    let res_pairs = (res_ndigits + 1) / 2;
    let div_pairs;
    if exact {
        div_pairs = res_pairs + p2;
        p1 = p1.min(div_pairs);
    } else {
        div_pairs = res_pairs;
        p1 = p1.min(div_pairs);
        p2 = p2.min(div_pairs);
    }
    let pair = |v: &Var, i: i32| -> i64 { (v.digit(2 * i) * NBASE + v.digit(2 * i + 1)) as i64 };
    let mut dividend = vec![0i64; div_pairs as usize + 1];
    for i in 0..p1 {
        dividend[i as usize] = pair(var1, i);
    }
    let divisor: Vec<i64> = (0..p2).map(|i| pair(var2, i)).collect();
    let (dp, p2u) = (div_pairs as usize, p2 as usize);

    let mut fdivisor = divisor[0] as f64 * NBASE_SQR as f64;
    if p2 > 1 {
        fdivisor += divisor[1] as f64;
    }
    let fdivisorinverse = 1.0 / fdivisor;
    let qdigit_of = |d: &[i64], qi: usize| -> i64 {
        let fdividend = d[qi] as f64 * NBASE_SQR as f64 + d[qi + 1] as f64;
        let fq = fdividend * fdivisorinverse;
        if fq >= 0.0 {
            fq as i32 as i64
        } else {
            (fq as i32 - 1) as i64
        }
    };
    let limit = (i64::MAX - i64::MAX / NBASE_SQR - 1) / (NBASE_SQR - 1);
    let normalize = |newdig: i64| -> (i64, i64) {
        if newdig < 0 {
            let carry = -((-newdig - 1) / NBASE_SQR) - 1;
            (newdig - carry * NBASE_SQR, carry)
        } else if newdig >= NBASE_SQR {
            let carry = newdig / NBASE_SQR;
            (newdig - carry * NBASE_SQR, carry)
        } else {
            (newdig, 0)
        }
    };
    let mut maxdiv = 1i64;
    let mut qi = 0usize;
    while qi < res_pairs as usize {
        let mut qdigit = qdigit_of(&dividend, qi);
        if qdigit != 0 {
            maxdiv += qdigit.abs();
            if maxdiv > limit {
                let mut carry = 0;
                let mut i = (qi + p2u).saturating_sub(2).min(dp - 1);
                while i > qi {
                    let (nd, c) = normalize(dividend[i] + carry);
                    dividend[i] = nd;
                    carry = c;
                    i -= 1;
                }
                dividend[qi] += carry;
                maxdiv = 1;
                qdigit = qdigit_of(&dividend, qi);
                maxdiv += qdigit.abs();
            }
            if qdigit != 0 {
                let istop = p2u.min(dp - qi);
                for i in 0..istop {
                    dividend[qi + i] -= qdigit * divisor[i];
                }
            }
        }
        dividend[qi + 1] = dividend[qi + 1].wrapping_add(dividend[qi].wrapping_mul(NBASE_SQR));
        dividend[qi] = qdigit;
        qi += 1;
    }

    if exact {
        // Normalize the remainder, expanding it down by one digit.
        let rem = qi;
        let mut carry = 0;
        for i in (0..p2u.saturating_sub(1)).rev() {
            let (nd, c) = normalize(dividend[rem + i] + carry);
            dividend[rem + i + 1] = nd;
            carry = c;
        }
        dividend[rem] = carry;
        if dividend[rem] < 0 {
            loop {
                let mut carry = 0;
                for i in (1..p2u).rev() {
                    let newdig = dividend[rem + i] + divisor[i] + carry;
                    if newdig >= NBASE_SQR {
                        dividend[rem + i] = newdig - NBASE_SQR;
                        carry = 1;
                    } else {
                        dividend[rem + i] = newdig;
                        carry = 0;
                    }
                }
                dividend[rem] += divisor[0] + carry;
                dividend[qi - 1] -= 1;
                if dividend[rem] >= 0 {
                    break;
                }
            }
        } else {
            loop {
                let mut less = false;
                for i in 0..p2u {
                    if dividend[rem + i] < divisor[i] {
                        less = true;
                        break;
                    }
                    if dividend[rem + i] > divisor[i] {
                        break;
                    }
                }
                if less {
                    break;
                }
                let mut carry = 0;
                for i in (1..p2u).rev() {
                    let newdig = dividend[rem + i] - divisor[i] + carry;
                    if newdig < 0 {
                        dividend[rem + i] = newdig + NBASE_SQR;
                        carry = -1;
                    } else {
                        dividend[rem + i] = newdig;
                        carry = 0;
                    }
                }
                dividend[rem] = dividend[rem] - divisor[0] + carry;
                dividend[qi - 1] += 1;
            }
        }
    }

    let mut digits = vec![0i16; 2 * res_pairs as usize];
    let mut carry = 0;
    for i in (0..res_pairs as usize).rev() {
        let (nd, c) = normalize(dividend[i] + carry);
        carry = c;
        digits[2 * i + 1] = (nd as u32 % NBASE as u32) as i16;
        digits[2 * i] = (nd as u32 / NBASE as u32) as i16;
    }
    let mut r = Var {
        weight: res_weight,
        sign: res_sign,
        dscale: 0,
        digits,
    };
    if round {
        round_var(&mut r, rscale);
    } else {
        trunc_var(&mut r, rscale);
    }
    strip_var(&mut r);
    Ok(r)
}

/// `div_var_int` / `div_var_int64`: var / (ival * NBASE^ival_weight) by
/// short division (exact).
pub(crate) fn div_var_int(
    var: &Var,
    ival: i64,
    ival_weight: i32,
    rscale: i32,
    round: bool,
) -> Result<Var> {
    if ival == 0 {
        return Err(division_by_zero());
    }
    if var.digits.is_empty() {
        return Ok(Var::zero_scale(rscale));
    }
    let res_sign = if (var.sign == NUMERIC_POS) == (ival > 0) {
        NUMERIC_POS
    } else {
        NUMERIC_NEG
    };
    let res_weight = var.weight - ival_weight;
    let mut res_ndigits = (res_weight + 1 + (rscale + DEC_DIGITS - 1) / DEC_DIGITS).max(1);
    if round {
        res_ndigits += 1;
    }
    let divisor = ival.unsigned_abs() as u128;
    let mut carry = 0u128;
    let digits = (0..res_ndigits)
        .map(|i| {
            carry = carry * NBASE as u128 + var.digit(i) as u128;
            let q = carry / divisor;
            carry %= divisor;
            q as i16
        })
        .collect();
    let mut r = Var {
        weight: res_weight,
        sign: res_sign,
        dscale: 0,
        digits,
    };
    if round {
        round_var(&mut r, rscale);
    } else {
        trunc_var(&mut r, rscale);
    }
    strip_var(&mut r);
    Ok(r)
}

/// `select_div_scale`
pub(crate) fn select_div_scale(var1: &Var, var2: &Var) -> i32 {
    let first = |v: &Var| {
        v.digits
            .iter()
            .position(|&d| d != 0)
            .map_or((0, 0), |i| (v.weight - i as i32, v.digits[i]))
    };
    let (weight1, firstdigit1) = first(var1);
    let (weight2, firstdigit2) = first(var2);
    let mut qweight = weight1 - weight2;
    if firstdigit1 <= firstdigit2 {
        qweight -= 1;
    }
    (NUMERIC_MIN_SIG_DIGITS - qweight * DEC_DIGITS)
        .max(var1.dscale)
        .max(var2.dscale)
        .clamp(NUMERIC_MIN_DISPLAY_SCALE, NUMERIC_MAX_DISPLAY_SCALE)
}

/// `mod_var`: x - trunc(x/y)*y
pub(crate) fn mod_var(var1: &Var, var2: &Var) -> Result<Var> {
    let tmp = div_var(var1, var2, 0, false, true)?;
    let tmp = mul_var(var2, &tmp, var2.dscale);
    Ok(sub_var(var1, &tmp))
}

/// `div_mod_var`: truncated quotient and remainder (precise to var2's dscale).
pub(crate) fn div_mod_var(var1: &Var, var2: &Var) -> Result<(Var, Var)> {
    let one = Var::one();
    let mut q = div_var(var1, var2, 0, false, false)?;
    let mut r = sub_var(var1, &mul_var(var2, &q, var2.dscale));
    while !r.digits.is_empty() && r.sign != var1.sign {
        if var1.sign == var2.sign {
            q = sub_var(&q, &one);
            r = add_var(&r, var2);
        } else {
            q = add_var(&q, &one);
            r = sub_var(&r, var2);
        }
    }
    while cmp_abs(&r, var2) >= 0 {
        if var1.sign == var2.sign {
            q = add_var(&q, &one);
            r = sub_var(&r, var2);
        } else {
            q = sub_var(&q, &one);
            r = add_var(&r, var2);
        }
    }
    Ok((q, r))
}

/// `ceil_var`
pub(crate) fn ceil_var(var: &Var) -> Var {
    let mut tmp = var.clone();
    trunc_var(&mut tmp, 0);
    if var.sign == NUMERIC_POS && cmp_var(var, &tmp) != 0 {
        tmp = add_var(&tmp, &Var::one());
    }
    tmp
}

/// `floor_var`
pub(crate) fn floor_var(var: &Var) -> Var {
    let mut tmp = var.clone();
    trunc_var(&mut tmp, 0);
    if var.sign == NUMERIC_NEG && cmp_var(var, &tmp) != 0 {
        tmp = sub_var(&tmp, &Var::one());
    }
    tmp
}

/// `gcd_var`
pub(crate) fn gcd_var(var1: &Var, var2: &Var) -> Result<Var> {
    let res_dscale = var1.dscale.max(var2.dscale);
    let cmp = cmp_abs(var1, var2);
    let (var1, var2) = if cmp < 0 { (var2, var1) } else { (var1, var2) };
    let mut result;
    if cmp == 0 || var2.digits.is_empty() {
        result = var1.clone();
    } else {
        let mut tmp_arg = var1.clone();
        result = var2.clone();
        loop {
            let m = mod_var(&tmp_arg, &result)?;
            if m.digits.is_empty() {
                break;
            }
            tmp_arg = std::mem::replace(&mut result, m);
        }
    }
    result.sign = NUMERIC_POS;
    result.dscale = res_dscale;
    Ok(result)
}

/// `sqrt_var`: Karatsuba square root, rounded to `rscale` (may be negative).
pub(crate) fn sqrt_var(arg: &Var, rscale: i32) -> Result<Var> {
    let stat = cmp_var(arg, &Var::zero());
    if stat == 0 {
        return Ok(Var::zero_scale(rscale));
    }
    if stat < 0 {
        return Err(error!(
            sqlstate::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
            "cannot take square root of a negative number"
        ));
    }
    let res_weight = if arg.weight >= 0 {
        arg.weight / 2
    } else {
        -((-arg.weight - 1) / 2 + 1)
    };
    let res_ndigits = if rscale + 1 >= 0 {
        res_weight + 1 + (rscale + DEC_DIGITS) / DEC_DIGITS
    } else {
        res_weight + 1 - (-rscale - 1) / DEC_DIGITS
    }
    .max(1);
    let mut src_ndigits = (arg.weight + 1 + (res_ndigits - res_weight - 1) * 2).max(1);

    let mut ndigits = vec![];
    loop {
        ndigits.push(src_ndigits);
        if src_ndigits <= 4 {
            break;
        }
        let mut blen = src_ndigits / 4;
        if blen * 4 == src_ndigits && (arg.digits[0] as i32) < NBASE / 4 {
            blen -= 1;
        }
        src_ndigits -= 2 * blen;
    }

    // Innermost square root: the input fits in an i64.
    let mut arg_int64 = arg.digits[0] as i64;
    let mut src_idx = 1;
    while src_idx < src_ndigits {
        arg_int64 = arg_int64 * NBASE as i64 + arg.digit(src_idx) as i64;
        src_idx += 1;
    }
    let mut s_int64 = (arg_int64 as f64).sqrt() as i64;
    let mut r_int64 = arg_int64 - s_int64 * s_int64;
    while r_int64 < 0 || r_int64 > 2 * s_int64 {
        s_int64 = (s_int64 + arg_int64 / s_int64) / 2;
        r_int64 = arg_int64 - s_int64 * s_int64;
    }
    ndigits.pop();

    // Outer iterations. Upstream uses int64/int128 while the values fit;
    // that only changes speed, the integer square root is the same.
    let mut s = Var::from_i64(s_int64);
    let mut r = Var::from_i64(r_int64);
    let slice = |from: i32, blen: i32| -> Var {
        let from = from.min(arg.ndigits()) as usize;
        let to = (from + blen as usize).min(arg.digits.len());
        let mut v = Var {
            weight: blen - 1,
            sign: NUMERIC_POS,
            dscale: 0,
            digits: arg.digits[from..to].to_vec(),
        };
        strip_var(&mut v);
        v
    };
    while let Some(src_ndigits) = ndigits.pop() {
        let blen = (src_ndigits - src_idx) / 2;
        let a1 = slice(src_idx, blen);
        src_idx += blen;
        let a0 = slice(src_idx, blen);
        src_idx += blen;

        // (q,u) = DivRem(r*b + a1, 2*s)
        let mut q = r.clone();
        q.weight += blen;
        let q = add_var(&q, &a1);
        let u = add_var(&s, &s);
        let (q, mut u) = div_mod_var(&q, &u)?;
        // s = s*b + q
        s.weight += blen;
        s = add_var(&s, &q);
        // r = u*b + a0 - q^2
        u.weight += blen;
        let u = add_var(&u, &a0);
        let q2 = mul_var(&q, &q, 0);
        if !ndigits.is_empty() {
            r = sub_var(&u, &q2);
            if r.sign == NUMERIC_NEG {
                r = add_var(&r, &s);
                s = sub_var(&s, &Var::one());
                r = add_var(&r, &s);
            }
        } else if cmp_var(&u, &q2) < 0 {
            s = sub_var(&s, &Var::one());
        }
    }

    let mut result = s;
    result.weight = res_weight;
    result.sign = NUMERIC_POS;
    round_var(&mut result, rscale);
    strip_var(&mut result);
    Ok(result)
}

/// `numericvar_to_double_no_overflow`
pub(crate) fn to_double_no_overflow(var: &Var) -> f64 {
    get_str_from_var(var).parse().unwrap_or(0.0)
}

/// `exp_var`
pub(crate) fn exp_var(arg: &Var, rscale: i32) -> Result<Var> {
    let mut x = arg.clone();
    let mut val = to_double_no_overflow(&x);
    if val.abs() >= (NUMERIC_MAX_RESULT_SCALE * 3) as f64 {
        if val > 0.0 {
            return Err(overflow());
        }
        return Ok(Var::zero_scale(rscale));
    }
    let dweight = (val * 0.434294481903252) as i32;
    let mut ndiv2 = 0;
    if val.abs() > 0.01 {
        ndiv2 = 1;
        val /= 2.0;
        while val.abs() > 0.01 {
            ndiv2 += 1;
            val /= 2.0;
        }
        let local_rscale = x.dscale + ndiv2;
        x = div_var_int(&x, 1 << ndiv2, 0, local_rscale, true)?;
    }
    let sig_digits = (1 + dweight + rscale + (ndiv2 as f64 * 0.301029995663981) as i32).max(0) + 8;
    let local_rscale = sig_digits - 1;

    let mut result = add_var(&Var::one(), &x);
    let mut elem = mul_var(&x, &x, local_rscale);
    let mut ni = 2;
    elem = div_var_int(&elem, ni, 0, local_rscale, true)?;
    while !elem.digits.is_empty() {
        result = add_var(&result, &elem);
        elem = mul_var(&elem, &x, local_rscale);
        ni += 1;
        elem = div_var_int(&elem, ni, 0, local_rscale, true)?;
    }
    for _ in 0..ndiv2 {
        let local_rscale =
            (sig_digits - result.weight * 2 * DEC_DIGITS).max(NUMERIC_MIN_DISPLAY_SCALE);
        result = mul_var(&result, &result, local_rscale);
    }
    round_var(&mut result, rscale);
    Ok(result)
}

/// `estimate_ln_dweight`
pub(crate) fn estimate_ln_dweight(var: &Var) -> i32 {
    if var.sign != NUMERIC_POS {
        return 0;
    }
    if cmp_var(var, &point_nine()) >= 0 && cmp_var(var, &one_point_one()) <= 0 {
        let x = sub_var(var, &Var::one());
        if !x.digits.is_empty() {
            x.weight * DEC_DIGITS + (x.digits[0] as f64).log10() as i32
        } else {
            0
        }
    } else if !var.digits.is_empty() {
        let mut digits = var.digits[0] as i32;
        let mut dweight = var.weight * DEC_DIGITS;
        if var.digits.len() > 1 {
            digits = digits * NBASE + var.digits[1] as i32;
            dweight -= DEC_DIGITS;
        }
        let ln_var = (digits as f64).ln() + dweight as f64 * 2.302585092994046;
        ln_var.abs().log10() as i32
    } else {
        0
    }
}

fn point_nine() -> Var {
    Var {
        weight: -1,
        sign: NUMERIC_POS,
        dscale: 1,
        digits: vec![9000],
    }
}

fn one_point_one() -> Var {
    Var {
        weight: 0,
        sign: NUMERIC_POS,
        dscale: 1,
        digits: vec![1, 1000],
    }
}

/// `ln_var`
pub(crate) fn ln_var(arg: &Var, rscale: i32) -> Result<Var> {
    match cmp_var(arg, &Var::zero()) {
        0 => {
            return Err(error!(
                sqlstate::INVALID_ARGUMENT_FOR_LOG,
                "cannot take logarithm of zero"
            ));
        }
        c if c < 0 => {
            return Err(error!(
                sqlstate::INVALID_ARGUMENT_FOR_LOG,
                "cannot take logarithm of a negative number"
            ));
        }
        _ => {}
    }
    let mut x = arg.clone();
    let mut fact = Var::small(2);
    let two = Var::small(2);
    let mut nsqrt = 0;
    while cmp_var(&x, &point_nine()) <= 0 {
        let local_rscale = rscale - x.weight * DEC_DIGITS / 2 + 8;
        x = sqrt_var(&x, local_rscale)?;
        fact = mul_var(&fact, &two, 0);
        nsqrt += 1;
    }
    while cmp_var(&x, &one_point_one()) >= 0 {
        let local_rscale = rscale - x.weight * DEC_DIGITS / 2 + 8;
        x = sqrt_var(&x, local_rscale)?;
        fact = mul_var(&fact, &two, 0);
        nsqrt += 1;
    }
    let local_rscale = rscale + ((nsqrt + 1) as f64 * 0.301029995663981) as i32 + 8;
    let mut result = sub_var(&x, &Var::one());
    let elem = add_var(&x, &Var::one());
    result = div_var(&result, &elem, local_rscale, true, false)?;
    let mut xx = result.clone();
    let x = mul_var(&result, &result, local_rscale);
    let mut ni = 1;
    loop {
        ni += 2;
        xx = mul_var(&xx, &x, local_rscale);
        let elem = div_var_int(&xx, ni, 0, local_rscale, true)?;
        if elem.digits.is_empty() {
            break;
        }
        result = add_var(&result, &elem);
        if elem.weight < result.weight - local_rscale * 2 / DEC_DIGITS {
            break;
        }
    }
    Ok(mul_var(&result, &fact, rscale))
}

/// `log_var`: log of `num` in base `base`; chooses the result scale.
pub(crate) fn log_var(base: &Var, num: &Var) -> Result<Var> {
    let ln_base_dweight = estimate_ln_dweight(base);
    let ln_num_dweight = estimate_ln_dweight(num);
    let result_dweight = ln_num_dweight - ln_base_dweight;
    let rscale = (NUMERIC_MIN_SIG_DIGITS - result_dweight)
        .max(base.dscale)
        .max(num.dscale)
        .clamp(NUMERIC_MIN_DISPLAY_SCALE, NUMERIC_MAX_DISPLAY_SCALE);
    let ln_base_rscale =
        (rscale + result_dweight - ln_base_dweight + 8).max(NUMERIC_MIN_DISPLAY_SCALE);
    let ln_num_rscale =
        (rscale + result_dweight - ln_num_dweight + 8).max(NUMERIC_MIN_DISPLAY_SCALE);
    let ln_base = ln_var(base, ln_base_rscale)?;
    let ln_num = ln_var(num, ln_num_rscale)?;
    div_var(&ln_num, &ln_base, rscale, true, false)
}

fn complex_result() -> errors::PgError {
    error!(
        sqlstate::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
        "a negative number raised to a non-integer power yields a complex result"
    )
}

/// `power_var`: base ^ exp; chooses the result scale.
pub(crate) fn power_var(base: &Var, exp: &Var) -> Result<Var> {
    if (exp.digits.is_empty() || exp.ndigits() <= exp.weight + 1)
        && let Some(e) = to_i64(exp)
        && let Ok(e) = i32::try_from(e)
    {
        return power_var_int(base, e, exp.dscale);
    }
    if cmp_var(base, &Var::zero()) == 0 {
        return Ok(Var::zero_scale(NUMERIC_MIN_SIG_DIGITS));
    }
    let mut abs_base;
    let mut base = base;
    let mut res_sign = NUMERIC_POS;
    if base.sign == NUMERIC_NEG {
        if !exp.digits.is_empty() && exp.ndigits() > exp.weight + 1 {
            return Err(complex_result());
        }
        if !exp.digits.is_empty()
            && exp.ndigits() == exp.weight + 1
            && exp.digits[exp.digits.len() - 1] & 1 != 0
        {
            res_sign = NUMERIC_NEG;
        }
        abs_base = base.clone();
        abs_base.sign = NUMERIC_POS;
        base = &abs_base;
    }
    let ln_dweight = estimate_ln_dweight(base);
    let local_rscale = (8 - ln_dweight).max(NUMERIC_MIN_DISPLAY_SCALE);
    let ln_base = ln_var(base, local_rscale)?;
    let ln_num = mul_var(&ln_base, exp, local_rscale);
    let mut val = to_double_no_overflow(&ln_num);
    if val.abs() > NUMERIC_MAX_RESULT_SCALE as f64 * 3.01 {
        if val > 0.0 {
            return Err(overflow());
        }
        return Ok(Var::zero_scale(NUMERIC_MAX_DISPLAY_SCALE));
    }
    val *= 0.434294481903252;
    let rscale = (NUMERIC_MIN_SIG_DIGITS - val as i32)
        .max(base.dscale)
        .max(exp.dscale)
        .clamp(NUMERIC_MIN_DISPLAY_SCALE, NUMERIC_MAX_DISPLAY_SCALE);
    let sig_digits = (rscale + val as i32).max(0);
    let local_rscale = (sig_digits - ln_dweight + 8).max(NUMERIC_MIN_DISPLAY_SCALE);
    let ln_base = ln_var(base, local_rscale)?;
    let ln_num = mul_var(&ln_base, exp, local_rscale);
    let mut result = exp_var(&ln_num, rscale)?;
    if res_sign == NUMERIC_NEG && !result.digits.is_empty() {
        result.sign = NUMERIC_NEG;
    }
    Ok(result)
}

/// `power_var_int`: base ^ exp for an integer exp; chooses the result scale.
pub(crate) fn power_var_int(base: &Var, exp: i32, exp_dscale: i32) -> Result<Var> {
    let f = if !base.digits.is_empty() {
        let mut f = base.digits[0] as f64;
        let mut p = base.weight * DEC_DIGITS;
        let mut i = 1;
        while i < base.ndigits() && i * DEC_DIGITS < 16 {
            f = f * NBASE as f64 + base.digits[i as usize] as f64;
            p -= DEC_DIGITS;
            i += 1;
        }
        exp as f64 * (f.log10() + p as f64)
    } else {
        0.0
    };
    if f > ((NUMERIC_WEIGHT_MAX + 1) * DEC_DIGITS) as f64 {
        return Err(overflow());
    }
    if f + 1.0 < -NUMERIC_MAX_DISPLAY_SCALE as f64 {
        return Ok(Var::zero_scale(NUMERIC_MAX_DISPLAY_SCALE));
    }
    let rscale = (NUMERIC_MIN_SIG_DIGITS - f as i32)
        .max(base.dscale)
        .max(exp_dscale)
        .clamp(NUMERIC_MIN_DISPLAY_SCALE, NUMERIC_MAX_DISPLAY_SCALE);
    match exp {
        0 => {
            let mut r = Var::one();
            r.dscale = rscale;
            return Ok(r);
        }
        1 => {
            let mut r = base.clone();
            round_var(&mut r, rscale);
            return Ok(r);
        }
        -1 => return div_var(&Var::one(), base, rscale, true, true),
        2 => return Ok(mul_var(base, base, rscale)),
        _ => {}
    }
    if base.digits.is_empty() {
        if exp < 0 {
            return Err(division_by_zero());
        }
        return Ok(Var::zero_scale(rscale));
    }
    let mut sig_digits = 1 + rscale + f as i32;
    sig_digits += (exp as f64).abs().ln() as i32 + 8;
    let mut neg = exp < 0;
    let mut mask = exp.unsigned_abs();
    let mut base_prod = base.clone();
    let mut result = if mask & 1 != 0 {
        base.clone()
    } else {
        Var::one()
    };
    loop {
        mask >>= 1;
        if mask == 0 {
            break;
        }
        let local_rscale = (sig_digits - 2 * base_prod.weight * DEC_DIGITS)
            .min(2 * base_prod.dscale)
            .max(NUMERIC_MIN_DISPLAY_SCALE);
        base_prod = mul_var(&base_prod, &base_prod, local_rscale);
        if mask & 1 != 0 {
            let local_rscale = (sig_digits - (base_prod.weight + result.weight) * DEC_DIGITS)
                .min(base_prod.dscale + result.dscale)
                .max(NUMERIC_MIN_DISPLAY_SCALE);
            result = mul_var(&base_prod, &result, local_rscale);
        }
        if base_prod.weight > NUMERIC_WEIGHT_MAX || result.weight > NUMERIC_WEIGHT_MAX {
            if !neg {
                return Err(overflow());
            }
            // zero_var keeps nothing of the old value, dscale included.
            result = Var::zero();
            neg = false;
            break;
        }
    }
    if neg {
        div_var(&Var::one(), &result, rscale, true, false)
    } else {
        round_var(&mut result, rscale);
        Ok(result)
    }
}

/// `power_ten_int`: 10^exp, exact, no rounding.
pub(crate) fn power_ten_int(exp: i32) -> Var {
    let weight = if exp >= 0 {
        exp / DEC_DIGITS
    } else {
        (exp + 1) / DEC_DIGITS - 1
    };
    let rem = exp - weight * DEC_DIGITS;
    Var {
        weight,
        sign: NUMERIC_POS,
        dscale: if exp < 0 { -exp } else { 0 },
        digits: vec![10i16.pow(rem as u32)],
    }
}

/// `numericvar_to_int64`: rounds to the nearest integer; None on overflow.
pub(crate) fn to_i64(var: &Var) -> Option<i64> {
    let mut rounded = var.clone();
    round_var(&mut rounded, 0);
    strip_var(&mut rounded);
    if rounded.digits.is_empty() {
        return Some(0);
    }
    let d = &rounded.digits;
    let mut val = -(d[0] as i64);
    for i in 1..=rounded.weight {
        val = val.checked_mul(NBASE as i64)?;
        if (i as usize) < d.len() {
            val = val.checked_sub(d[i as usize] as i64)?;
        }
    }
    if rounded.sign == NUMERIC_NEG {
        Some(val)
    } else {
        val.checked_neg()
    }
}

/// `numericvar_to_uint64`
pub(crate) fn to_u64(var: &Var) -> Option<u64> {
    let mut rounded = var.clone();
    round_var(&mut rounded, 0);
    strip_var(&mut rounded);
    if rounded.digits.is_empty() {
        return Some(0);
    }
    if rounded.sign == NUMERIC_NEG {
        return None;
    }
    let d = &rounded.digits;
    let mut val = d[0] as u64;
    for i in 1..=rounded.weight {
        val = val.checked_mul(NBASE as u64)?;
        if (i as usize) < d.len() {
            val = val.checked_add(d[i as usize] as u64)?;
        }
    }
    Some(val)
}

/// `get_str_from_var`: plain decimal text with dscale fractional digits.
pub(crate) fn get_str_from_var(var: &Var) -> String {
    let dscale = var.dscale;
    let mut s = String::with_capacity(
        ((var.weight + 1) * DEC_DIGITS).max(1) as usize + dscale.max(0) as usize + 6,
    );
    if var.sign == NUMERIC_NEG {
        s.push('-');
    }
    let push = |s: &mut String, d: i32| s.push((b'0' + d as u8) as char);
    let mut d;
    if var.weight < 0 {
        d = var.weight + 1;
        s.push('0');
    } else {
        for di in 0..=var.weight {
            let mut dig = var.digit(di);
            let mut putit = di > 0;
            for p in [1000, 100, 10] {
                let d1 = dig / p;
                dig -= d1 * p;
                putit |= d1 > 0;
                if putit {
                    push(&mut s, d1);
                }
            }
            push(&mut s, dig);
        }
        d = var.weight + 1;
    }
    if dscale > 0 {
        s.push('.');
        let end = s.len() + dscale as usize;
        let mut i = 0;
        while i < dscale {
            let mut dig = var.digit(d);
            for p in [1000, 100, 10] {
                let d1 = dig / p;
                dig -= d1 * p;
                push(&mut s, d1);
            }
            push(&mut s, dig);
            d += 1;
            i += DEC_DIGITS;
        }
        s.truncate(end);
    }
    s
}

/// `get_str_from_var_sci`
pub(crate) fn get_str_from_var_sci(var: &Var, rscale: i32) -> String {
    let rscale = rscale.max(0);
    let exponent = if !var.digits.is_empty() {
        (var.weight + 1) * DEC_DIGITS - (DEC_DIGITS - (var.digits[0] as f64).log10() as i32)
    } else {
        0
    };
    let sig =
        div_var(var, &power_ten_int(exponent), rscale, true, true).expect("10^n is never zero");
    let sign = if exponent < 0 { '-' } else { '+' };
    format!(
        "{}e{sign}{:02}",
        get_str_from_var(&sig),
        exponent.unsigned_abs()
    )
}
