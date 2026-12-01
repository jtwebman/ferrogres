//! Math functions on float8 and the window `in_range` support functions;
//! matches src/backend/utils/adt/float.c and int.c/int8.c.
//!
//! libm errno is not consulted: macOS (the reference platform) never sets
//! it, so upstream's checks there reduce to the isinf/zero tests kept here.

use crate::Result;
use errors::{PgError, error, sqlstate};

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
fn out_of_range() -> PgError {
    error!(
        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
        "input is out of range"
    )
}
fn check_inf(r: f64) -> Result<f64> {
    if r.is_infinite() {
        return Err(overflow());
    }
    Ok(r)
}

pub fn dpow(x: f64, y: f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(if y.is_nan() || y != 0.0 {
            f64::NAN
        } else {
            1.0
        });
    }
    if y.is_nan() {
        return Ok(if x != 1.0 { f64::NAN } else { 1.0 });
    }
    if x == 0.0 && y < 0.0 {
        return Err(error!(
            sqlstate::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
            "zero raised to a negative power is undefined"
        ));
    }
    if x < 0.0 && y.floor() != y {
        return Err(error!(
            sqlstate::INVALID_ARGUMENT_FOR_POWER_FUNCTION,
            "a negative number raised to a non-integer power yields a complex result"
        ));
    }
    if y.is_infinite() {
        let ax = x.abs();
        return Ok(if ax == 1.0 {
            1.0
        } else if y > 0.0 {
            if ax > 1.0 { y } else { 0.0 }
        } else if ax > 1.0 {
            0.0
        } else {
            -y
        });
    }
    if x.is_infinite() {
        return Ok(if y == 0.0 {
            1.0
        } else if x > 0.0 {
            if y > 0.0 { x } else { 0.0 }
        } else {
            let odd = (y / 2.0).floor() != y / 2.0;
            match (y > 0.0, odd) {
                (true, true) => x,
                (true, false) => -x,
                (false, true) => -0.0,
                (false, false) => 0.0,
            }
        });
    }
    let r = x.powf(y);
    if r.is_nan() {
        if x == 0.0 {
            return Ok(0.0);
        }
        let ax = x.abs();
        if ax == 1.0 {
            return Ok(1.0);
        }
        return Err(if (y >= 0.0 && ax > 1.0) || (y < 0.0 && ax < 1.0) {
            overflow()
        } else {
            underflow()
        });
    }
    if r.is_infinite() {
        return Err(overflow());
    }
    if r == 0.0 && x != 0.0 {
        return Err(underflow());
    }
    Ok(r)
}

pub fn dexp(x: f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(x);
    }
    if x.is_infinite() {
        return Ok(if x > 0.0 { x } else { 0.0 });
    }
    let r = check_inf(x.exp())?;
    if r == 0.0 {
        return Err(underflow());
    }
    Ok(r)
}

fn dlog(x: f64, f: fn(f64) -> f64) -> Result<f64> {
    if x == 0.0 {
        return Err(error!(
            sqlstate::INVALID_ARGUMENT_FOR_LOG,
            "cannot take logarithm of zero"
        ));
    }
    if x < 0.0 {
        return Err(error!(
            sqlstate::INVALID_ARGUMENT_FOR_LOG,
            "cannot take logarithm of a negative number"
        ));
    }
    let r = f(x);
    if r.is_infinite() && !x.is_infinite() {
        return Err(overflow());
    }
    if r == 0.0 && x != 1.0 {
        return Err(underflow());
    }
    Ok(r)
}
pub fn dlog1(x: f64) -> Result<f64> {
    dlog(x, f64::ln)
}
pub fn dlog10(x: f64) -> Result<f64> {
    dlog(x, f64::log10)
}

/// acos/asin: domain [-1, 1].
fn arc(x: f64, f: fn(f64) -> f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(f64::NAN);
    }
    if !(-1.0..=1.0).contains(&x) {
        return Err(out_of_range());
    }
    check_inf(f(x))
}
pub fn dacos(x: f64) -> Result<f64> {
    arc(x, f64::acos)
}
pub fn dasin(x: f64) -> Result<f64> {
    arc(x, f64::asin)
}
pub fn datan(x: f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(f64::NAN);
    }
    check_inf(x.atan())
}
pub fn datan2(y: f64, x: f64) -> Result<f64> {
    if y.is_nan() || x.is_nan() {
        return Ok(f64::NAN);
    }
    check_inf(y.atan2(x))
}

/// sin/cos/tan/cot: infinite input is out of range.
fn trig(x: f64, f: fn(f64) -> f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(f64::NAN);
    }
    if x.is_infinite() {
        return Err(out_of_range());
    }
    Ok(f(x))
}
pub fn dcos(x: f64) -> Result<f64> {
    trig(x, f64::cos).and_then(check_inf)
}
pub fn dsin(x: f64) -> Result<f64> {
    trig(x, f64::sin).and_then(check_inf)
}
pub fn dtan(x: f64) -> Result<f64> {
    trig(x, f64::tan)
}
pub fn dcot(x: f64) -> Result<f64> {
    trig(x, |x| 1.0 / x.tan())
}

// Degree-based trig: exact at the "interesting" angles.

const RADIANS_PER_DEGREE: f64 = 0.017_453_292_519_943_295; // 0.0174532925199432957692

/// `init_degree_constants` (computed, not folded, like upstream).
struct Deg {
    sin_30: f64,
    one_minus_cos_60: f64,
    asin_0_5: f64,
    acos_0_5: f64,
    atan_1_0: f64,
}
fn deg() -> Deg {
    let k = std::hint::black_box;
    Deg {
        sin_30: (k(30.0) * RADIANS_PER_DEGREE).sin(),
        one_minus_cos_60: 1.0 - (k(60.0) * RADIANS_PER_DEGREE).cos(),
        asin_0_5: k(0.5f64).asin(),
        acos_0_5: k(0.5f64).acos(),
        atan_1_0: k(1.0f64).atan(),
    }
}
fn tan_45(d: &Deg) -> f64 {
    sind_q1(d, 45.0) / cosd_q1(d, 45.0)
}
fn cot_45(d: &Deg) -> f64 {
    cosd_q1(d, 45.0) / sind_q1(d, 45.0)
}

// `90.0 - q * k` is one fused multiply-subtract in stock's build (clang
// contracts it on arm64), hence mul_add.
fn asind_q1(d: &Deg, x: f64) -> f64 {
    if x <= 0.5 {
        (x.asin() / d.asin_0_5) * 30.0
    } else {
        (-(x.acos() / d.acos_0_5)).mul_add(60.0, 90.0)
    }
}
fn acosd_q1(d: &Deg, x: f64) -> f64 {
    if x <= 0.5 {
        (-(x.asin() / d.asin_0_5)).mul_add(30.0, 90.0)
    } else {
        (x.acos() / d.acos_0_5) * 60.0
    }
}
fn sind_0_to_30(d: &Deg, x: f64) -> f64 {
    ((x * RADIANS_PER_DEGREE).sin() / d.sin_30) / 2.0
}
fn cosd_0_to_60(d: &Deg, x: f64) -> f64 {
    1.0 - ((1.0 - (x * RADIANS_PER_DEGREE).cos()) / d.one_minus_cos_60) / 2.0
}
fn sind_q1(d: &Deg, x: f64) -> f64 {
    if x <= 30.0 {
        sind_0_to_30(d, x)
    } else {
        cosd_0_to_60(d, 90.0 - x)
    }
}
fn cosd_q1(d: &Deg, x: f64) -> f64 {
    if x <= 60.0 {
        cosd_0_to_60(d, x)
    } else {
        sind_0_to_30(d, 90.0 - x)
    }
}

pub fn dacosd(x: f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(f64::NAN);
    }
    if !(-1.0..=1.0).contains(&x) {
        return Err(out_of_range());
    }
    let d = deg();
    check_inf(if x >= 0.0 {
        acosd_q1(&d, x)
    } else {
        90.0 + asind_q1(&d, -x)
    })
}
pub fn dasind(x: f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(f64::NAN);
    }
    if !(-1.0..=1.0).contains(&x) {
        return Err(out_of_range());
    }
    let d = deg();
    check_inf(if x >= 0.0 {
        asind_q1(&d, x)
    } else {
        -asind_q1(&d, -x)
    })
}
pub fn datand(x: f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(f64::NAN);
    }
    check_inf((x.atan() / deg().atan_1_0) * 45.0)
}
pub fn datan2d(y: f64, x: f64) -> Result<f64> {
    if y.is_nan() || x.is_nan() {
        return Ok(f64::NAN);
    }
    check_inf((y.atan2(x) / deg().atan_1_0) * 45.0)
}

/// Reduce degrees to [0, 90] for the q1 helpers; returns (angle, sign).
/// `flip` = which reflections negate: (x < 0, x > 180, x > 90).
fn reduce(x: f64, flip: [bool; 3]) -> Result<(f64, f64)> {
    if x.is_infinite() {
        return Err(out_of_range());
    }
    let (mut x, mut sign) = (x % 360.0, 1.0);
    if x < 0.0 {
        x = -x;
        if flip[0] {
            sign = -sign;
        }
    }
    if x > 180.0 {
        x = 360.0 - x;
        if flip[1] {
            sign = -sign;
        }
    }
    if x > 90.0 {
        x = 180.0 - x;
        if flip[2] {
            sign = -sign;
        }
    }
    Ok((x, sign))
}

pub fn dcosd(x: f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(f64::NAN);
    }
    let (x, sign) = reduce(x, [false, false, true])?;
    check_inf(sign * cosd_q1(&deg(), x))
}
pub fn dsind(x: f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(f64::NAN);
    }
    let (x, sign) = reduce(x, [true, true, false])?;
    check_inf(sign * sind_q1(&deg(), x))
}
pub fn dtand(x: f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(f64::NAN);
    }
    let (x, sign) = reduce(x, [true, true, true])?;
    let d = deg();
    let r = sign * ((sind_q1(&d, x) / cosd_q1(&d, x)) / tan_45(&d));
    Ok(if r == 0.0 { 0.0 } else { r })
}
pub fn dcotd(x: f64) -> Result<f64> {
    if x.is_nan() {
        return Ok(f64::NAN);
    }
    let (x, sign) = reduce(x, [true, true, true])?;
    let d = deg();
    let r = sign * ((cosd_q1(&d, x) / sind_q1(&d, x)) / cot_45(&d));
    Ok(if r == 0.0 { 0.0 } else { r })
}

pub fn degrees(x: f64) -> Result<f64> {
    crate::float8div(x, RADIANS_PER_DEGREE)
}
pub fn radians(x: f64) -> Result<f64> {
    crate::float8mul(x, RADIANS_PER_DEGREE)
}

pub fn dsinh(x: f64) -> f64 {
    x.sinh()
}
pub fn dcosh(x: f64) -> Result<f64> {
    let r = x.cosh();
    if r == 0.0 {
        return Err(underflow());
    }
    Ok(r)
}
pub fn dtanh(x: f64) -> Result<f64> {
    check_inf(x.tanh())
}
// Rust's std computes asinh/acosh/atanh itself rather than calling libm.
// These are fdlibm's formulas (on log/log1p, which do come from libm); the
// reference platform's libm still differs in the last ulp for a few
// percent of inputs.
// ponytail: last-ulp differences vs Apple libm; port its algorithm if a
// regression test ever prints them at full precision.

pub fn dasinh(x: f64) -> f64 {
    let ax = x.abs();
    if !ax.is_finite() || ax < 2f64.powi(-28) {
        return x;
    }
    let w = if ax > 2f64.powi(28) {
        ax.ln() + std::f64::consts::LN_2
    } else if ax > 2.0 {
        (2.0 * ax + 1.0 / ((x * x + 1.0).sqrt() + ax)).ln()
    } else {
        let t = x * x;
        (ax + t / (1.0 + (1.0 + t).sqrt())).ln_1p()
    };
    w.copysign(x)
}
pub fn dacosh(x: f64) -> Result<f64> {
    if x < 1.0 {
        return Err(out_of_range());
    }
    Ok(if x >= 2f64.powi(28) {
        x.ln() + std::f64::consts::LN_2
    } else if x == 1.0 {
        0.0
    } else if x > 2.0 {
        (2.0 * x - 1.0 / (x + (x * x - 1.0).sqrt())).ln()
    } else {
        let t = x - 1.0;
        (t + (2.0 * t + t * t).sqrt()).ln_1p()
    })
}
pub fn datanh(x: f64) -> Result<f64> {
    if x < -1.0 || x > 1.0 {
        return Err(out_of_range());
    }
    Ok(if x == -1.0 {
        f64::NEG_INFINITY
    } else if x == 1.0 {
        f64::INFINITY
    } else {
        let ax = x.abs();
        let t = if ax < 0.5 {
            let t = ax + ax;
            0.5 * (t + t * ax / (1.0 - ax)).ln_1p()
        } else {
            0.5 * ((ax + ax) / (1.0 - ax)).ln_1p()
        };
        t.copysign(x)
    })
}

pub fn width_bucket_float8(op: f64, b1: f64, b2: f64, count: i32) -> Result<i32> {
    let wb = |m: &'static str| match m {
        "count" => error!(
            sqlstate::INVALID_ARGUMENT_FOR_WIDTH_BUCKET_FUNCTION,
            "count must be greater than zero"
        ),
        "nan" => error!(
            sqlstate::INVALID_ARGUMENT_FOR_WIDTH_BUCKET_FUNCTION,
            "lower and upper bounds cannot be NaN"
        ),
        "inf" => error!(
            sqlstate::INVALID_ARGUMENT_FOR_WIDTH_BUCKET_FUNCTION,
            "lower and upper bounds must be finite"
        ),
        _ => error!(
            sqlstate::INVALID_ARGUMENT_FOR_WIDTH_BUCKET_FUNCTION,
            "lower bound cannot equal upper bound"
        ),
    };
    if count <= 0 {
        return Err(wb("count"));
    }
    if b1.is_nan() || b2.is_nan() {
        return Err(wb("nan"));
    }
    if b1.is_infinite() || b2.is_infinite() {
        return Err(wb("inf"));
    }
    let past_end = || {
        count
            .checked_add(1)
            .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range"))
    };
    // count * fraction, truncated, clamped below count, plus one.
    let bucket = |num: f64, den: f64, half: (f64, f64)| {
        let q = if !den.is_infinite() {
            num / den
        } else {
            half.0 / half.1
        };
        let r = (count as f64 * q) as i32;
        r.min(count - 1) + 1
    };
    if b1 < b2 {
        if op.is_nan() || op >= b2 {
            past_end()
        } else if op < b1 {
            Ok(0)
        } else {
            Ok(bucket(
                op - b1,
                b2 - b1,
                (op / 2.0 - b1 / 2.0, b2 / 2.0 - b1 / 2.0),
            ))
        }
    } else if b1 > b2 {
        if op.is_nan() || op > b1 {
            Ok(0)
        } else if op <= b2 {
            past_end()
        } else {
            Ok(bucket(
                b1 - op,
                b1 - b2,
                (b1 / 2.0 - op / 2.0, b1 / 2.0 - b2 / 2.0),
            ))
        }
    } else {
        Err(wb("eq"))
    }
}

fn invalid_window_size() -> PgError {
    error!(
        sqlstate::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
        "invalid preceding or following size in window function"
    )
}

/// `in_range_float8_float8` (float4 values widen exactly).
pub fn in_range_float8(val: f64, base: f64, offset: f64, sub: bool, less: bool) -> Result<bool> {
    if offset.is_nan() || offset < 0.0 {
        return Err(invalid_window_size());
    }
    if val.is_nan() {
        return Ok(if base.is_nan() { true } else { !less });
    }
    if base.is_nan() {
        return Ok(less);
    }
    if offset.is_infinite() && base.is_infinite() && (if sub { base > 0.0 } else { base < 0.0 }) {
        return Ok(true);
    }
    let sum = if sub { base - offset } else { base + offset };
    Ok(if less { val <= sum } else { val >= sum })
}

/// `in_range_int*`: exact arithmetic gives the same answers as upstream's
/// overflow special case.
pub fn in_range_int(val: i64, base: i64, offset: i64, sub: bool, less: bool) -> Result<bool> {
    if offset < 0 {
        return Err(invalid_window_size());
    }
    let sum = base as i128
        + if sub {
            -(offset as i128)
        } else {
            offset as i128
        };
    let val = val as i128;
    Ok(if less { val <= sum } else { val >= sum })
}

pub fn int4inc(v: i32) -> Result<i32> {
    v.checked_add(1)
        .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range"))
}
pub fn int8inc(v: i64) -> Result<i64> {
    v.checked_add(1)
        .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range"))
}
pub fn int8dec(v: i64) -> Result<i64> {
    v.checked_sub(1)
        .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_degrees() {
        assert_eq!(dsind(30.0).unwrap(), 0.5);
        assert_eq!(dcosd(60.0).unwrap(), 0.5);
        assert_eq!(dtand(45.0).unwrap(), 1.0);
        assert_eq!(dcotd(-45.0).unwrap(), -1.0);
        assert_eq!(dasind(0.5).unwrap(), 30.0);
        assert_eq!(dacosd(-0.5).unwrap(), 120.0);
        assert_eq!(datand(1.0).unwrap(), 45.0);
        assert_eq!(dpow(-2.0, 3.0).unwrap(), -8.0);
        assert_eq!(width_bucket_float8(5.35, 0.024, 10.06, 5).unwrap(), 3);
        assert!(dlog1(0.0).is_err());
    }
}
