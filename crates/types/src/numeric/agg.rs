//! Aggregate support: the `internal` transition state of sum/avg/variance/
//! stddev over numeric and integer inputs (`NumericAggState`,
//! `Int128AggState` in numeric.c). Sums are exact, so one state type serves
//! both; results match upstream's.

use super::var::*;
use super::{SmallNum, make_result, nan, ninf, num, numeric_div, pinf};
use crate::Result;

/// `NumericAggState`. Start with [`NumericAggState::new`] (`calc_sum_x2`
/// for variance/stddev), feed it with [`accum`](Self::accum) /
/// [`accum_i64`](Self::accum_i64), read it with the final functions.
#[derive(Clone, Debug, Default)]
pub struct NumericAggState {
    calc_sum_x2: bool,
    n: i64,
    sum_x: SumAccum,
    sum_x2: SumAccum,
    max_scale: i32,
    max_scale_count: i64,
    nan_count: i64,
    pinf_count: i64,
    ninf_count: i64,
}

impl NumericAggState {
    pub fn new(calc_sum_x2: bool) -> Self {
        NumericAggState {
            calc_sum_x2,
            ..Default::default()
        }
    }

    fn total_count(&self) -> i64 {
        self.n + self.nan_count + self.pinf_count + self.ninf_count
    }

    /// `do_numeric_accum` (`numeric_accum`, `numeric_avg_accum`).
    pub fn accum(&mut self, value: &[u8]) {
        let v = num(value);
        if v.is_special() {
            if v.is_pinf() {
                self.pinf_count += 1;
            } else if v.is_ninf() {
                self.ninf_count += 1;
            } else {
                self.nan_count += 1;
            }
            return;
        }
        if self.calc_sum_x2 {
            return self.accum_var(&v.var());
        }
        self.note_scale(v.dscale());
        self.n += 1;
        if let Some(x) = SmallNum::of(value) {
            return self.accum_small(x);
        }
        let neg = v.sign() == NUMERIC_NEG;
        self.sum_x.add(neg, v.weight(), v.dscale(), v.digit_iter());
    }

    /// [`accum`](Self::accum) of a finite value already unpacked (the
    /// caller counted it: `n`, scale).
    fn accum_small(&mut self, x: SmallNum) {
        if !self.sum_x.add_small(x) {
            self.sum_x.add_var(&x.var());
        }
    }

    /// Integer inputs (`int2_accum`, `int8_avg_accum`, ...).
    pub fn accum_i64(&mut self, value: i64) {
        if self.calc_sum_x2 {
            return self.accum_var(&Var::from_i64(value));
        }
        // Like stock's Int128AggState (int8_avg_accum): an i128 add per row.
        self.note_scale(0);
        self.n += 1;
        self.accum_small(SmallNum::of_i64(value));
    }

    fn note_scale(&mut self, dscale: i32) {
        if dscale > self.max_scale {
            self.max_scale = dscale;
            self.max_scale_count = 1;
        } else if dscale == self.max_scale {
            self.max_scale_count += 1;
        }
    }

    pub(super) fn accum_var(&mut self, x: &Var) {
        self.note_scale(x.dscale);
        if self.calc_sum_x2 {
            self.sum_x2.add_var(&mul_var(x, x, x.dscale * 2));
        }
        self.n += 1;
        self.sum_x.add_var(x);
    }

    /// `do_numeric_discard` (`numeric_accum_inv`). False when the value
    /// can't be removed (the result's dscale would be unknown); the caller
    /// must then recompute the aggregate.
    pub fn discard(&mut self, value: &[u8]) -> bool {
        let v = num(value);
        if v.is_special() {
            if v.is_pinf() {
                self.pinf_count -= 1;
            } else if v.is_ninf() {
                self.ninf_count -= 1;
            } else {
                self.nan_count -= 1;
            }
            return true;
        }
        self.discard_var(v.var())
    }

    /// Integer inputs (`int8_accum_inv`, `int8_avg_accum_inv`); never fails.
    pub fn discard_i64(&mut self, value: i64) {
        self.discard_var(Var::from_i64(value));
    }

    fn discard_var(&mut self, mut x: Var) -> bool {
        if x.dscale == self.max_scale {
            if self.max_scale_count > 1 || self.max_scale == 0 {
                self.max_scale_count -= 1;
            } else if self.n == 1 {
                self.max_scale = 0;
                self.max_scale_count = 0;
            } else {
                return false;
            }
        }
        let x2 = self.calc_sum_x2.then(|| mul_var(&x, &x, x.dscale * 2));
        self.n -= 1;
        if self.n > 0 {
            x.sign = if x.sign == NUMERIC_POS {
                NUMERIC_NEG
            } else {
                NUMERIC_POS
            };
            self.sum_x.add_var(&x);
            if let Some(mut x2) = x2 {
                x2.sign = NUMERIC_NEG;
                self.sum_x2.add_var(&x2);
            }
        } else {
            self.sum_x = SumAccum::default();
            self.sum_x2 = SumAccum::default();
        }
        true
    }

    /// `numeric_combine` / `numeric_avg_combine` / `numeric_poly_combine`.
    pub fn combine(&mut self, other: &NumericAggState) {
        self.n += other.n;
        self.nan_count += other.nan_count;
        self.pinf_count += other.pinf_count;
        self.ninf_count += other.ninf_count;
        if other.n > 0 {
            if other.max_scale > self.max_scale {
                self.max_scale = other.max_scale;
                self.max_scale_count = other.max_scale_count;
            } else if other.max_scale == self.max_scale {
                self.max_scale_count += other.max_scale_count;
            }
            self.sum_x.add_var(&other.sum_x.var());
            self.sum_x2.add_var(&other.sum_x2.var());
        }
    }

    /// `numeric_avg_serialize` / `numeric_serialize` (numeric.c): N, the sums
    /// as raw NumericVars (so values beyond the numeric datum range
    /// survive), maxScale, maxScaleCount, NaN, +Inf, -Inf counts; sumX2 only
    /// for the variance states. Big-endian like pq_sendint.
    pub fn serialize(&self) -> Result<Vec<u8>> {
        let mut b = self.n.to_be_bytes().to_vec();
        var_serialize(&mut b, &self.sum_x.var());
        if self.calc_sum_x2 {
            var_serialize(&mut b, &self.sum_x2.var());
        }
        b.extend_from_slice(&self.max_scale.to_be_bytes());
        for v in [
            self.max_scale_count,
            self.nan_count,
            self.pinf_count,
            self.ninf_count,
        ] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        Ok(b)
    }

    /// `numeric_avg_deserialize` / `numeric_deserialize`: a buffer longer
    /// than the fixed tail after sumX carries sumX2.
    pub fn deserialize(b: &[u8]) -> Self {
        let mut p = b;
        let n = take_i64(&mut p);
        let sum_x = SumAccum::from_var(&var_deserialize(&mut p));
        let calc_sum_x2 = p.len() > 36;
        let sum_x2 = if calc_sum_x2 {
            SumAccum::from_var(&var_deserialize(&mut p))
        } else {
            SumAccum::default()
        };
        let max_scale = i32::from_be_bytes(p[..4].try_into().unwrap());
        p = &p[4..];
        NumericAggState {
            calc_sum_x2,
            n,
            sum_x,
            sum_x2,
            max_scale,
            max_scale_count: take_i64(&mut p),
            nan_count: take_i64(&mut p),
            pinf_count: take_i64(&mut p),
            ninf_count: take_i64(&mut p),
        }
    }

    /// NaN / infinity outcome of a sum, if any.
    fn special_sum(&self) -> Option<Vec<u8>> {
        if self.nan_count > 0 || (self.pinf_count > 0 && self.ninf_count > 0) {
            Some(nan())
        } else if self.pinf_count > 0 {
            Some(pinf())
        } else if self.ninf_count > 0 {
            Some(ninf())
        } else {
            None
        }
    }

    /// `numeric_sum` / `numeric_poly_sum`: None (NULL) with no input.
    pub fn sum(&self) -> Result<Option<Vec<u8>>> {
        if self.total_count() == 0 {
            return Ok(None);
        }
        if let Some(s) = self.special_sum() {
            return Ok(Some(s));
        }
        make_result(&self.sum_x.var()).map(Some)
    }

    /// `numeric_avg` / `numeric_poly_avg`: sum / N with `numeric_div`.
    pub fn avg(&self) -> Result<Option<Vec<u8>>> {
        if self.total_count() == 0 {
            return Ok(None);
        }
        if let Some(s) = self.special_sum() {
            return Ok(Some(s));
        }
        let sum = make_result(&self.sum_x.var())?;
        let n = make_result(&Var::from_i64(self.n))?;
        numeric_div(&sum, &n).map(Some)
    }

    /// `numeric_stddev_internal`: `var_samp`/`var_pop` (`variance`) or
    /// `stddev_samp`/`stddev_pop`. None (NULL) when undefined.
    pub fn variance(&self, sample: bool) -> Result<Option<Vec<u8>>> {
        self.stddev_internal(true, sample)
    }
    pub fn stddev(&self, sample: bool) -> Result<Option<Vec<u8>>> {
        self.stddev_internal(false, sample)
    }

    fn stddev_internal(&self, variance: bool, sample: bool) -> Result<Option<Vec<u8>>> {
        let tot = self.total_count();
        if tot == 0 || (sample && tot <= 1) {
            return Ok(None);
        }
        if self.nan_count > 0 || self.pinf_count > 0 || self.ninf_count > 0 {
            return Ok(Some(nan()));
        }
        let v_n = Var::from_i64(self.n);
        let v_nm1 = sub_var(&v_n, &Var::one());
        let (sum_x, sum_x2) = (self.sum_x.var(), self.sum_x2.var());
        let rscale = sum_x.dscale * 2;
        let sum_sq = mul_var(&sum_x, &sum_x, rscale);
        let numer = sub_var(&mul_var(&v_n, &sum_x2, rscale), &sum_sq);
        if cmp_var(&numer, &Var::zero()) <= 0 {
            return make_result(&Var::zero()).map(Some);
        }
        let denom = if sample {
            mul_var(&v_n, &v_nm1, 0)
        } else {
            mul_var(&v_n, &v_n, 0)
        };
        let rscale = select_div_scale(&numer, &denom);
        let mut r = div_var(&numer, &denom, rscale, true, true)?;
        if !variance {
            r = sqrt_var(&r, rscale)?;
        }
        make_result(&r).map(Some)
    }
}

/// `NumericSumAccum` (numeric.c `accum_sum_*`): a sum kept as base-NBASE
/// digit buckets that take each input's digits without carrying; one
/// signed i64 per digit where stock keeps positive and negative int32
/// arrays. Bucket `i` has weight `weight - i`. The value is exact, so
/// [`var`](Self::var) equals stock's `accum_sum_final`.
#[derive(Clone, Debug, Default)]
struct SumAccum {
    weight: i32,
    dscale: i32,
    digits: Vec<i64>,
    uncarried: u64,
    /// Inputs that fit, added up exactly as one [`SmallNum`] (an i128 add
    /// per row, like stock's Int128AggState for integers; the digits take
    /// what would overflow it); folded into the digits by [`var`](Self::var).
    small: Option<SmallNum>,
}

impl SumAccum {
    fn from_var(v: &Var) -> SumAccum {
        let mut a = SumAccum::default();
        a.add_var(v);
        a
    }

    fn add_var(&mut self, v: &Var) {
        let neg = v.sign == NUMERIC_NEG;
        self.add(neg, v.weight, v.dscale, v.digits.iter().copied());
    }

    /// Add `x` exactly into `small`; false (nothing changed) on overflow.
    #[inline]
    fn add_small(&mut self, x: SmallNum) -> bool {
        let Some(s) = self.small.map_or(Some(x), |s| s.checked_add(x)) else {
            return false;
        };
        self.small = Some(s);
        true
    }

    /// `accum_sum_add` of a finite value given by sign, weight, dscale and
    /// its base-NBASE digits.
    fn add(
        &mut self,
        neg: bool,
        weight: i32,
        dscale: i32,
        digits: impl ExactSizeIterator<Item = i16>,
    ) {
        self.dscale = self.dscale.max(dscale);
        let n = digits.len();
        if n == 0 {
            return;
        }
        // Each add moves a bucket by less than NBASE: carry long before i64 overflows.
        self.uncarried += 1;
        if self.uncarried == 1 << 40 {
            self.carry();
        }
        if self.digits.is_empty() {
            self.weight = weight;
        } else if weight > self.weight {
            let k = (weight - self.weight) as usize;
            self.digits.splice(0..0, std::iter::repeat_n(0, k));
            self.weight = weight;
        }
        let start = (self.weight - weight) as usize;
        if start + n > self.digits.len() {
            self.digits.resize(start + n, 0);
        }
        let b = &mut self.digits[start..start + n];
        if neg {
            b.iter_mut().zip(digits).for_each(|(b, d)| *b -= d as i64);
        } else {
            b.iter_mut().zip(digits).for_each(|(b, d)| *b += d as i64);
        }
    }

    /// `accum_sum_carry`: buckets back into (-NBASE, NBASE).
    fn carry(&mut self) {
        let nb = NBASE as i64;
        let mut c = 0;
        for b in self.digits.iter_mut().rev() {
            let t = *b + c;
            *b = t % nb;
            c = t / nb;
        }
        while c != 0 {
            self.digits.insert(0, c % nb);
            c /= nb;
            self.weight += 1;
        }
        self.uncarried = 0;
    }

    /// `accum_sum_final`: the sum, stripped.
    fn var(&self) -> Var {
        if let Some(s) = self.small {
            let mut a = SumAccum {
                small: None,
                ..self.clone()
            };
            a.add_var(&s.var());
            return a.var();
        }
        let nb = NBASE as i64;
        let norm = |d: &mut [i64]| {
            let mut c = 0;
            for b in d.iter_mut().rev() {
                let t = *b + c;
                *b = t.rem_euclid(nb);
                c = t.div_euclid(nb);
            }
            c
        };
        let mut d = self.digits.clone();
        let mut c = norm(&mut d);
        let mut sign = NUMERIC_POS;
        if c < 0 {
            d = self.digits.iter().map(|b| -b).collect();
            c = norm(&mut d);
            sign = NUMERIC_NEG;
        }
        let mut weight = self.weight;
        let mut digits = Vec::with_capacity(d.len() + 2);
        while c > 0 {
            digits.push((c % nb) as i16);
            c /= nb;
            weight += 1;
        }
        digits.reverse();
        digits.extend(d.iter().map(|&b| b as i16));
        let mut v = Var {
            weight,
            sign,
            dscale: self.dscale,
            digits,
        };
        strip_var(&mut v);
        v
    }
}

/// `int8_avg`: avg(int2/int4) final function on the (count, sum) pair.
pub fn int8_avg(count: i64, sum: i64) -> Result<Option<Vec<u8>>> {
    if count == 0 {
        return Ok(None);
    }
    numeric_div(
        &make_result(&Var::from_i64(sum))?,
        &make_result(&Var::from_i64(count))?,
    )
    .map(Some)
}

fn take_i64(p: &mut &[u8]) -> i64 {
    let v = i64::from_be_bytes(p[..8].try_into().unwrap());
    *p = &p[8..];
    v
}

fn take_i32(p: &mut &[u8]) -> i32 {
    let v = i32::from_be_bytes(p[..4].try_into().unwrap());
    *p = &p[4..];
    v
}

/// `numericvar_serialize`: ndigits, weight, sign, dscale, then the digits.
fn var_serialize(b: &mut Vec<u8>, v: &Var) {
    for x in [v.digits.len() as i32, v.weight, v.sign as i32, v.dscale] {
        b.extend_from_slice(&x.to_be_bytes());
    }
    for d in &v.digits {
        b.extend_from_slice(&d.to_be_bytes());
    }
}

/// `numericvar_deserialize`.
fn var_deserialize(p: &mut &[u8]) -> Var {
    let nd = take_i32(p) as usize;
    let weight = take_i32(p);
    let sign = take_i32(p) as u16;
    let dscale = take_i32(p);
    let digits = (0..nd)
        .map(|i| i16::from_be_bytes([p[2 * i], p[2 * i + 1]]))
        .collect();
    *p = &p[2 * nd..];
    Var {
        weight,
        sign,
        dscale,
        digits,
    }
}
