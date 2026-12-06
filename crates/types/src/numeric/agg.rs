//! Aggregate support: the `internal` transition state of sum/avg/variance/
//! stddev over numeric and integer inputs (`NumericAggState`,
//! `Int128AggState` in numeric.c). Sums are exact, so one state type serves
//! both; results match upstream's.

use super::var::*;
use super::{make_result, nan, ninf, num, numeric_div, pinf};
use crate::Result;

/// `NumericAggState`. Start with [`NumericAggState::new`] (`calc_sum_x2`
/// for variance/stddev), feed it with [`accum`](Self::accum) /
/// [`accum_i64`](Self::accum_i64), read it with the final functions.
#[derive(Clone, Debug, Default)]
pub struct NumericAggState {
    calc_sum_x2: bool,
    n: i64,
    sum_x: Var,
    sum_x2: Var,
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
        self.accum_var(&v.var());
    }

    /// Integer inputs (`int2_accum`, `int8_avg_accum`, ...).
    pub fn accum_i64(&mut self, value: i64) {
        self.accum_var(&Var::from_i64(value));
    }

    fn accum_var(&mut self, x: &Var) {
        if x.dscale > self.max_scale {
            self.max_scale = x.dscale;
            self.max_scale_count = 1;
        } else if x.dscale == self.max_scale {
            self.max_scale_count += 1;
        }
        if self.calc_sum_x2 {
            self.sum_x2 = add_var(&self.sum_x2, &mul_var(x, x, x.dscale * 2));
        }
        self.n += 1;
        self.sum_x = add_var(&self.sum_x, x);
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
            self.sum_x = add_var(&self.sum_x, &x);
            if let Some(mut x2) = x2 {
                x2.sign = NUMERIC_NEG;
                self.sum_x2 = add_var(&self.sum_x2, &x2);
            }
        } else {
            self.sum_x = Var::zero();
            self.sum_x2 = Var::zero();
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
            self.sum_x = add_var(&self.sum_x, &other.sum_x);
            self.sum_x2 = add_var(&self.sum_x2, &other.sum_x2);
        }
    }

    /// `numeric_avg_serialize` / `numeric_serialize`: the counts, then the
    /// sums as numerics (in-process only, so any layout will do).
    pub fn serialize(&self) -> Result<Vec<u8>> {
        let mut b = vec![self.calc_sum_x2 as u8];
        b.extend_from_slice(&self.max_scale.to_le_bytes());
        for v in [
            self.n,
            self.max_scale_count,
            self.nan_count,
            self.pinf_count,
            self.ninf_count,
        ] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let x = make_result(&self.sum_x)?;
        b.extend_from_slice(&(x.len() as u32).to_le_bytes());
        b.extend_from_slice(&x);
        b.extend_from_slice(&make_result(&self.sum_x2)?);
        Ok(b)
    }

    /// The inverse of [`serialize`](Self::serialize).
    pub fn deserialize(b: &[u8]) -> Self {
        let i64_at = |i: usize| i64::from_le_bytes(b[5 + 8 * i..13 + 8 * i].try_into().unwrap());
        let xlen = u32::from_le_bytes(b[45..49].try_into().unwrap()) as usize;
        NumericAggState {
            calc_sum_x2: b[0] != 0,
            max_scale: i32::from_le_bytes(b[1..5].try_into().unwrap()),
            n: i64_at(0),
            max_scale_count: i64_at(1),
            nan_count: i64_at(2),
            pinf_count: i64_at(3),
            ninf_count: i64_at(4),
            sum_x: num(&b[49..49 + xlen]).var(),
            sum_x2: num(&b[49 + xlen..]).var(),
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
        make_result(&self.sum_x).map(Some)
    }

    /// `numeric_avg` / `numeric_poly_avg`: sum / N with `numeric_div`.
    pub fn avg(&self) -> Result<Option<Vec<u8>>> {
        if self.total_count() == 0 {
            return Ok(None);
        }
        if let Some(s) = self.special_sum() {
            return Ok(Some(s));
        }
        let sum = make_result(&self.sum_x)?;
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
        let rscale = self.sum_x.dscale * 2;
        let sum_sq = mul_var(&self.sum_x, &self.sum_x, rscale);
        let numer = sub_var(&mul_var(&v_n, &self.sum_x2, rscale), &sum_sq);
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
