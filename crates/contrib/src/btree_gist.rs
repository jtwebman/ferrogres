//! contrib/btree_gist: GiST opclasses with btree semantics.
//!
//! Key formats are stock's, byte for byte (btree_utils_num.c, btree_utils_var.c):
//! fixed-size types store `lower || upper` (each `size` bytes, zero-padded to
//! the `gbtreekeyN` size); variable-length types store an inner varlena (4-byte
//! header) for the lower bound and, INTALIGNed, one for the upper bound, or
//! just the original value as one inner varlena for a leaf.
//!
//! A `Datum` here is the varlena body (no outer header), so a variable key's
//! bytes are the inner varlenas.
//!
//! ponytail: text keys compare bytewise (C collation) and assume a UTF-8
//! database for the common-prefix length.

use ext::old::datetime::{
    Interval, TimeTz, date, interval_cmp, interval_mi, interval_um, timestamp_mi,
    timestamp_not_finite,
};
use ext::old::gist::{GistOpclass, Split};
use ext::old::util::pg_qsort;
use ext::old::varbit::bitcmp;
use ext::old::{
    Datum, Function, GistBuild, Library, Oid, PgError, Registry, Result, error, float4_cmp,
    float8_cmp, numeric_cmp, sqlstate,
};
use std::cmp::Ordering;
use std::sync::Arc;

const BT_LT: u16 = 1;
const BT_LE: u16 = 2;
const BT_EQ: u16 = 3;
const BT_GE: u16 = 4;
const BT_GT: u16 = 5;
const BT_NE: u16 = 6; // BtreeGistNotEqualStrategyNumber

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum T {
    Bool,
    I2,
    I4,
    I8,
    Oid,
    Enum,
    F4,
    F8,
    Date,
    Time,
    Timetz,
    Ts,
    Tstz,
    Cash,
    Intv,
    Mac,
    Mac8,
    Uuid,
    Inet,
    Text,
    Bpchar,
    Bytea,
    Bit,
    Numeric,
}

/// The type behind `gbt_<name>_<function>`.
fn type_of(name: &str) -> Option<T> {
    Some(match name {
        "bool" => T::Bool,
        "int2" => T::I2,
        "int4" => T::I4,
        "int8" => T::I8,
        "oid" => T::Oid,
        "enum" => T::Enum,
        "float4" => T::F4,
        "float8" => T::F8,
        "date" => T::Date,
        "time" => T::Time,
        "timetz" => T::Timetz,
        "ts" => T::Ts,
        "tstz" => T::Tstz,
        "cash" => T::Cash,
        "intv" => T::Intv,
        "macad" | "macaddr" => T::Mac,
        "macad8" => T::Mac8,
        "uuid" => T::Uuid,
        "inet" => T::Inet,
        "text" => T::Text,
        "bpchar" => T::Bpchar,
        "bytea" => T::Bytea,
        "bit" | "varbit" => T::Bit,
        "numeric" => T::Numeric,
        _ => return None,
    })
}

impl T {
    /// `tinfo->size`.
    fn size(self) -> usize {
        match self {
            T::Bool => 1,
            T::I2 => 2,
            T::I4 | T::Oid | T::Enum | T::F4 | T::Date => 4,
            T::Mac => 6,
            T::I8 | T::F8 | T::Time | T::Timetz | T::Ts | T::Tstz | T::Cash | T::Mac8 | T::Inet => {
                8
            }
            T::Intv | T::Uuid => 16,
            _ => 0,
        }
    }
    /// `tinfo->indexsize` (sizeof the `gbtreekeyN` type).
    fn indexsize(self) -> usize {
        match self {
            T::Bool => 2,
            T::I2 => 4,
            T::I4 | T::Oid | T::Enum | T::F4 | T::Date => 8,
            T::Intv | T::Uuid => 32,
            _ => 16,
        }
    }
    fn is_var(self) -> bool {
        matches!(self, T::Text | T::Bpchar | T::Bytea | T::Bit | T::Numeric)
    }
}

/// The GiST opclass of `gbt_<ty>_consistent`; `natts`, the number of columns of
/// the index, scales the penalties.
fn gist_of(ty: &str, b: &GistBuild) -> Result<Arc<dyn GistOpclass>> {
    let (natts, enum_order) = (b.natts, b.enum_order);
    let t = type_of(ty).expect("btree_gist type");
    Ok(if t.is_var() {
        Arc::new(VarOps::new(t, natts))
    } else {
        Arc::new(NumOps {
            t,
            natts,
            enum_order: enum_order.iter().copied().collect(),
        })
    })
}

// ---------------------------------------------------------------- penalties

const FLT_MIN: f32 = f32::MIN_POSITIVE;
const FLT_MAX: f32 = f32::MAX;

/// `penalty_num_impl`.
fn penalty_num(ol: f64, ou: f64, nl: f64, nu: f64, natts: usize) -> f32 {
    let mut result = 0.0f32;
    let mut tmp = 0.0f64;
    if nu > ou {
        tmp += nu - ou;
    }
    if ol > nl {
        tmp += ol - nl;
    }
    if tmp > 0.0 {
        result += FLT_MIN;
        result += (tmp / (tmp + (ou - ol))) as f32;
        result *= FLT_MAX / (natts + 1) as f32;
    }
    result
}

/// `float_penalty_num_impl`.
fn float_penalty_num(ol: f64, ou: f64, nl: f64, nu: f64, natts: usize) -> f32 {
    let fmax = FLT_MAX as f64;
    let gt = |a: f64, b: f64| float8_cmp(a, b) == Ordering::Greater;
    let clampd = |mut delta: f64, nan_val: f64| {
        if delta.is_nan() {
            delta = nan_val;
        } else if delta > fmax {
            delta = fmax;
        }
        delta
    };
    let mut result = 0.0f32;
    let mut tmp = 0.0f64;
    if gt(nu, ou) {
        let nan = if nu.is_nan() { fmax } else { 0.0 };
        tmp += clampd(nu - ou, nan);
    }
    if gt(ol, nl) {
        let nan = if ol.is_nan() { fmax } else { 0.0 };
        tmp += clampd(ol - nl, nan);
    }
    if tmp > 0.0 {
        let delta = ou - ol;
        let nan = if ou.is_nan() && ol.is_nan() {
            0.0
        } else if ou.is_nan() || ol.is_nan() {
            fmax
        } else {
            0.0
        };
        let delta = clampd(delta, nan);
        result += FLT_MIN;
        result += (tmp / (tmp + delta)) as f32;
        result *= FLT_MAX / (natts + 1) as f32;
    }
    result
}

/// `INTERVAL_TO_SEC`.
fn interval_to_sec(i: &Interval) -> f64 {
    i.time as f64 / 1_000_000.0 + i.day as f64 * (24.0 * 3600.0) + i.month as f64 * (30.0 * 86400.0)
}

// ---------------------------------------------------------------- numeric keys

fn i16_of(b: &[u8]) -> i16 {
    i16::from_le_bytes(b[..2].try_into().unwrap())
}
fn i32_of(b: &[u8]) -> i32 {
    i32::from_le_bytes(b[..4].try_into().unwrap())
}
fn i64_of(b: &[u8]) -> i64 {
    i64::from_le_bytes(b[..8].try_into().unwrap())
}
fn u32_of(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}
fn f32_of(b: &[u8]) -> f32 {
    f32::from_le_bytes(b[..4].try_into().unwrap())
}
fn f64_of(b: &[u8]) -> f64 {
    f64::from_le_bytes(b[..8].try_into().unwrap())
}
fn be64(b: &[u8]) -> u64 {
    u64::from_be_bytes(b[..8].try_into().unwrap())
}

/// `convert_network_to_scalar` for inet/cidr (network.c).
fn inet_scalar(b: &[u8]) -> f64 {
    let family = b[0];
    let addr = &b[2..];
    let len = if family == 2 { 4 } else { 5 };
    let mut res = family as f64;
    for i in 0..len {
        res *= 256.0;
        res += addr.get(i).copied().unwrap_or(0) as f64;
    }
    res
}

/// A value of type `t` as the `size` bytes of a key bound.
fn raw(t: T, d: &Datum) -> Vec<u8> {
    match t {
        T::Bool => vec![d.as_bool() as u8],
        T::I2 => d.as_i16().to_le_bytes().to_vec(),
        T::I4 | T::Date => d.as_i32().to_le_bytes().to_vec(),
        T::I8 | T::Time | T::Ts | T::Tstz | T::Cash => d.as_i64().to_le_bytes().to_vec(),
        T::Oid | T::Enum => d.as_oid().to_le_bytes().to_vec(),
        T::F4 => d.as_f32().to_le_bytes().to_vec(),
        T::F8 => d.as_f64().to_le_bytes().to_vec(),
        T::Timetz => {
            let tz = TimeTz::from_bytes(d.as_bytes());
            (tz.time + tz.zone as i64 * 1_000_000)
                .to_le_bytes()
                .to_vec()
        }
        T::Inet => inet_scalar(d.as_bytes()).to_le_bytes().to_vec(),
        T::Intv | T::Mac | T::Mac8 | T::Uuid => d.as_bytes()[..t.size()].to_vec(),
        _ => unreachable!("variable-length key"),
    }
}

/// `tinfo->f_cmp` on single bounds.
fn cmp_raw(t: T, a: &[u8], b: &[u8]) -> Ordering {
    match t {
        T::Bool => a[0].cmp(&b[0]),
        T::I2 => i16_of(a).cmp(&i16_of(b)),
        T::I4 | T::Date => i32_of(a).cmp(&i32_of(b)),
        T::I8 | T::Time | T::Timetz | T::Ts | T::Tstz | T::Cash => i64_of(a).cmp(&i64_of(b)),
        T::Oid | T::Enum => u32_of(a).cmp(&u32_of(b)),
        T::F4 => float4_cmp(f32_of(a), f32_of(b)),
        T::F8 => float8_cmp(f64_of(a), f64_of(b)),
        T::Inet => f64_of(a).partial_cmp(&f64_of(b)).unwrap_or(Ordering::Equal),
        T::Intv => interval_cmp(Interval::from_bytes(a), Interval::from_bytes(b)),
        T::Mac | T::Mac8 | T::Uuid => a.cmp(b),
        _ => unreachable!("variable-length key"),
    }
}

/// A bound as a double for the default penalty.
fn num_f64(t: T, k: &[u8]) -> f64 {
    match t {
        T::Bool => k[0] as f64,
        T::I2 => i16_of(k) as f64,
        T::I4 => i32_of(k) as f64,
        T::I8 | T::Cash => i64_of(k) as f64,
        T::Oid | T::Enum => u32_of(k) as f64,
        T::F4 => f32_of(k) as f64,
        T::F8 | T::Inet => f64_of(k),
        T::Mac => {
            let mut b = [0u8; 8];
            b[2..].copy_from_slice(&k[..6]);
            u64::from_be_bytes(b) as f64
        }
        T::Mac8 => be64(k) as f64,
        T::Uuid => be64(k) as f64 + be64(&k[8..]) as f64 / 18446744073709551616.0,
        _ => unreachable!(),
    }
}

/// `abs_interval`.
fn abs_interval(i: Interval) -> Result<Interval> {
    let zero = Interval {
        time: 0,
        day: 0,
        month: 0,
    };
    if interval_cmp(i, zero).is_lt() {
        interval_um(i)
    } else {
        Ok(i)
    }
}

struct NumOps {
    t: T,
    natts: usize,
    /// `pg_enum.enumsortorder` of the indexed enum type.
    enum_order: std::collections::HashMap<Oid, f32>,
}

impl NumOps {
    fn lower<'a>(&self, k: &'a [u8]) -> &'a [u8] {
        &k[..self.t.size()]
    }
    fn upper<'a>(&self, k: &'a [u8]) -> &'a [u8] {
        &k[self.t.size()..2 * self.t.size()]
    }
    /// `enum_cmp` for enums, else [`cmp_raw`].
    fn cmp(&self, a: &[u8], b: &[u8]) -> Ordering {
        if self.t == T::Enum {
            let (x, y) = (u32_of(a), u32_of(b));
            if x == y {
                return Ordering::Equal;
            }
            let key = |o: u32| self.enum_order.get(&o).copied().unwrap_or(0.0);
            return key(x).total_cmp(&key(y));
        }
        cmp_raw(self.t, a, b)
    }
    fn make(&self, lo: &[u8], up: &[u8]) -> Datum {
        let sz = self.t.size();
        let mut v = vec![0u8; self.t.indexsize()];
        v[..sz].copy_from_slice(lo);
        v[sz..2 * sz].copy_from_slice(up);
        Datum::from_bytes(v)
    }
    /// `gbt_num_bin_union`.
    fn bin_union(&self, u: &mut Option<Vec<u8>>, e: &[u8]) {
        let sz = self.t.size();
        match u {
            None => {
                let mut v = vec![0u8; self.t.indexsize()];
                v[..2 * sz].copy_from_slice(&e[..2 * sz]);
                *u = Some(v);
            }
            Some(v) => {
                if self.cmp(&v[..sz], self.lower(e)).is_gt() {
                    v[..sz].copy_from_slice(self.lower(e));
                }
                if self.cmp(&v[sz..2 * sz], self.upper(e)).is_lt() {
                    v[sz..2 * sz].copy_from_slice(self.upper(e));
                }
            }
        }
    }
    /// The `f_dist` of the type: distance between two bounds.
    fn dist(&self, a: &[u8], b: &[u8]) -> Result<f64> {
        let float_dist = |x: f64, y: f64, check: bool| -> Result<f64> {
            let mut r = x - y;
            if check && r.is_infinite() && !x.is_infinite() && !y.is_infinite() {
                return Err(error!(
                    sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                    "value out of range: overflow"
                ));
            }
            if r.is_nan() {
                r = if x.is_nan() && y.is_nan() {
                    0.0
                } else if x.is_nan() || y.is_nan() {
                    f64::INFINITY
                } else {
                    0.0
                };
            }
            Ok(r.abs())
        };
        Ok(match self.t {
            T::I2 => (i16_of(a) as f64 - i16_of(b) as f64).abs(),
            T::I4 => (i32_of(a) as f64 - i32_of(b) as f64).abs(),
            T::I8 | T::Cash => (i64_of(a) as f64 - i64_of(b) as f64).abs(),
            T::Oid => {
                let (x, y) = (u32_of(a), u32_of(b));
                if x < y {
                    (y - x) as f64
                } else {
                    (x - y) as f64
                }
            }
            T::F4 => float_dist(f32_of(a) as f64, f32_of(b) as f64, false)?,
            T::F8 => float_dist(f64_of(a), f64_of(b), true)?,
            T::Date => (i32_of(a) as i64 - i32_of(b) as i64).abs() as f64,
            T::Time => interval_to_sec(&date::time_mi_time(i64_of(a), i64_of(b))).abs(),
            T::Ts | T::Tstz => {
                let (x, y) = (i64_of(a), i64_of(b));
                if timestamp_not_finite(x) || timestamp_not_finite(y) {
                    f64::INFINITY
                } else {
                    interval_to_sec(&timestamp_mi(x, y)?).abs()
                }
            }
            T::Intv => (interval_to_sec(&Interval::from_bytes(a))
                - interval_to_sec(&Interval::from_bytes(b)))
            .abs(),
            t => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "KNN search is not supported for btree_gist type %d", t as i32
                ));
            }
        })
    }
    fn has_dist(&self) -> bool {
        matches!(
            self.t,
            T::I2
                | T::I4
                | T::I8
                | T::Cash
                | T::Oid
                | T::F4
                | T::F8
                | T::Date
                | T::Time
                | T::Ts
                | T::Tstz
                | T::Intv
        )
    }
}

impl GistOpclass for NumOps {
    fn has_compress(&self) -> bool {
        true
    }

    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        if !leaf {
            return Ok(v.clone());
        }
        let r = raw(self.t, v);
        Ok(self.make(&r, &r))
    }

    /// `gbt_num_union`.
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let mut u = None;
        for k in keys {
            self.bin_union(&mut u, k.as_bytes());
        }
        Ok(Datum::from_bytes(u.unwrap()))
    }

    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        let (o, n) = (orig.as_bytes(), add.as_bytes());
        let (ol, ou, nl, nu) = (self.lower(o), self.upper(o), self.lower(n), self.upper(n));
        let natts = self.natts;
        Ok(match self.t {
            T::F4 | T::F8 => float_penalty_num(
                num_f64(self.t, ol),
                num_f64(self.t, ou),
                num_f64(self.t, nl),
                num_f64(self.t, nu),
                natts,
            ),
            T::Date => {
                let (ol, ou, nl, nu) = (
                    i32_of(ol) as i64,
                    i32_of(ou) as i64,
                    i32_of(nl) as i64,
                    i32_of(nu) as i64,
                );
                let res = (nu - ou).max(0) + (ol - nl).max(0);
                let mut result = 0.0f32;
                if res > 0 {
                    let diff = ou - ol;
                    result += FLT_MIN;
                    result += (res as f64 / (res + diff) as f64) as f32;
                    result *= FLT_MAX / (natts + 1) as f32;
                }
                result
            }
            T::Time | T::Timetz => {
                let (ol, ou, nl, nu) = (i64_of(ol), i64_of(ou), i64_of(nl), i64_of(nu));
                let sec = |a: i64, b: i64| a.wrapping_sub(b) as f64 / 1_000_000.0;
                let mut res = sec(nu, ou).max(0.0);
                res += sec(ol, nl).max(0.0);
                let mut result = 0.0f32;
                if res > 0.0 {
                    result += FLT_MIN;
                    result += (res / (res + sec(ou, ol))) as f32;
                    result *= FLT_MAX / (natts + 1) as f32;
                }
                result
            }
            T::Ts | T::Tstz => {
                let f = |b: &[u8]| (i64_of(b) as f64).clamp(-(FLT_MAX as f64), FLT_MAX as f64);
                penalty_num(f(ol), f(ou), f(nl), f(nu), natts)
            }
            T::Intv => {
                let f = |b: &[u8]| interval_to_sec(&Interval::from_bytes(b));
                penalty_num(f(ol), f(ou), f(nl), f(nu), natts)
            }
            t => penalty_num(
                num_f64(t, ol),
                num_f64(t, ou),
                num_f64(t, nl),
                num_f64(t, nu),
                natts,
            ),
        })
    }

    /// `gbt_num_picksplit`.
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let maxoff = keys.len();
        let mut arr: Vec<(usize, &[u8])> = keys
            .iter()
            .enumerate()
            .map(|(i, k)| (i + 1, k.as_bytes()))
            .collect();
        pg_qsort(&mut arr, &mut |a, b| {
            let o = self
                .cmp(self.lower(a.1), self.lower(b.1))
                .then_with(|| self.cmp(self.upper(a.1), self.upper(b.1)));
            o as i32
        });
        let (mut left, mut right) = (Vec::new(), Vec::new());
        let (mut ld, mut rd) = (None, None);
        for (n, (idx, k)) in arr.iter().enumerate() {
            if n < maxoff / 2 {
                self.bin_union(&mut ld, k);
                left.push(*idx as u16);
            } else {
                self.bin_union(&mut rd, k);
                right.push(*idx as u16);
            }
        }
        Ok(Split {
            left,
            right,
            ldatum: Datum::from_bytes(ld.unwrap()),
            rdatum: Datum::from_bytes(rd.unwrap()),
        })
    }

    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        Ok(self.cmp(self.lower(a), self.lower(b)).is_eq()
            && self.cmp(self.upper(a), self.upper(b)).is_eq())
    }

    /// `gbt_num_consistent`.
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let k = key.as_bytes();
        let (lo, up) = (self.lower(k), self.upper(k));
        let q = raw(self.t, query);
        let c = |a: &[u8], b: &[u8]| self.cmp(a, b);
        let r = match strategy {
            BT_LE => c(&q, lo).is_ge(),
            BT_LT => {
                if leaf {
                    c(&q, lo).is_gt()
                } else {
                    c(&q, lo).is_ge()
                }
            }
            BT_EQ => {
                if leaf {
                    c(&q, lo).is_eq()
                } else {
                    c(lo, &q).is_le() && c(&q, up).is_le()
                }
            }
            BT_GT => {
                if leaf {
                    c(&q, up).is_lt()
                } else {
                    c(&q, up).is_le()
                }
            }
            BT_GE => c(&q, up).is_le(),
            BT_NE => {
                if leaf {
                    !c(&q, lo).is_eq()
                } else {
                    !(c(&q, lo).is_eq() && c(&q, up).is_eq())
                }
            }
            _ => false,
        };
        // btree_inet and btree_timetz keys are lossy
        Ok((r, matches!(self.t, T::Inet | T::Timetz)))
    }

    fn has_distance(&self) -> bool {
        self.has_dist()
    }

    /// `gbt_num_distance`.
    fn distance(
        &self,
        key: &Datum,
        query: &Datum,
        _strategy: u16,
        _subtype: Oid,
        _leaf: bool,
    ) -> Result<(f64, bool)> {
        let k = key.as_bytes();
        let (lo, up) = (self.lower(k), self.upper(k));
        let q = raw(self.t, query);
        let d = if self.cmp(&q, lo).is_le() {
            self.dist(&q, lo)?
        } else if self.cmp(&q, up).is_ge() {
            self.dist(&q, up)?
        } else {
            0.0
        };
        Ok((d, false))
    }

    fn has_fetch(&self) -> bool {
        !matches!(self.t, T::Inet | T::Timetz)
    }

    /// `gbt_num_fetch`.
    fn fetch(&self, key: &Datum) -> Result<Datum> {
        let lo = self.lower(key.as_bytes());
        Ok(match self.t {
            T::Bool => Datum::from_bool(lo[0] != 0),
            T::I2 => Datum::from_i16(i16_of(lo)),
            T::I4 | T::Date => Datum::from_i32(i32_of(lo)),
            T::I8 | T::Time | T::Ts | T::Tstz | T::Cash => Datum::from_i64(i64_of(lo)),
            T::Oid | T::Enum => Datum::from_oid(u32_of(lo)),
            T::F4 => Datum::from_f32(f32_of(lo)),
            T::F8 => Datum::from_f64(f64_of(lo)),
            _ => Datum::from_bytes(lo),
        })
    }

    fn has_sortsupport(&self) -> bool {
        true
    }

    fn sort_cmp(&self, a: &Datum, b: &Datum) -> Result<Ordering> {
        Ok(self.cmp(self.lower(a.as_bytes()), self.lower(b.as_bytes())))
    }
}

// ---------------------------------------------------------------- variable keys

fn intalign(n: usize) -> usize {
    (n + 3) & !3
}

/// `VARSIZE` of a 4-byte-header varlena at the start of `b`.
fn vsize(b: &[u8]) -> usize {
    (u32::from_le_bytes(b[..4].try_into().unwrap()) >> 2) as usize
}

fn put_var(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(((data.len() + 4) as u32) << 2).to_le_bytes());
    out.extend_from_slice(data);
}

/// `gbt_var_key_readable`: (lower, upper, is_leaf).
fn readable(k: &[u8]) -> (&[u8], &[u8], bool) {
    let ls = vsize(k);
    let lower = &k[4..ls];
    if k.len() > ls {
        let off = intalign(ls);
        let us = vsize(&k[off..]);
        (lower, &k[off + 4..off + us], false)
    } else {
        (lower, lower, true)
    }
}

/// `gbt_var_key_copy`.
fn key_copy(lower: &[u8], upper: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    put_var(&mut out, lower);
    out.resize(intalign(lower.len() + 4), 0);
    put_var(&mut out, upper);
    out
}

fn mblen_utf8(b: &[u8]) -> usize {
    let n = match b[0] {
        0..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => 1,
    };
    n.min(b.len())
}

struct VarOps {
    t: T,
    natts: usize,
    /// `tinfo->eml`.
    eml: usize,
    /// `tinfo->trnc`.
    trnc: bool,
}

impl VarOps {
    fn new(t: T, natts: usize) -> VarOps {
        VarOps {
            t,
            natts,
            eml: if matches!(t, T::Text | T::Bpchar) {
                4
            } else {
                0
            },
            trnc: matches!(t, T::Bytea | T::Bit),
        }
    }

    /// `f_cmp`.
    fn cmp(&self, a: &[u8], b: &[u8]) -> Ordering {
        match self.t {
            T::Bpchar => {
                let tl = |x: &[u8]| x.iter().rposition(|&c| c != b' ').map_or(0, |p| p + 1);
                a[..tl(a)].cmp(&b[..tl(b)])
            }
            T::Numeric => numeric_cmp(a, b),
            _ => a.cmp(b),
        }
    }

    /// `f_gt` and friends (leaf comparisons: bit strings compare as bit strings).
    fn leaf_cmp(&self, a: &[u8], b: &[u8]) -> Ordering {
        if self.t == T::Bit {
            bitcmp(a, b).cmp(&0)
        } else {
            self.cmp(a, b)
        }
    }

    /// `f_l2n` (bit strings only): the bytes of the bit string as a node key.
    fn leaf2node(&self, leaf: &[u8]) -> Option<Vec<u8>> {
        if self.t != T::Bit {
            return None;
        }
        let (lower, _, _) = readable(leaf);
        let bits = &lower[4..];
        let padded = intalign(bits.len() + 4);
        let mut o = bits.to_vec();
        o.resize(padded - 4, 0);
        Some(key_copy(&o, &o))
    }

    /// `gbt_var_node_cp_len`.
    fn cp_len(&self, node: &[u8]) -> usize {
        let (l, u, _) = readable(node);
        let ml = l.len().min(u.len());
        if ml == 0 {
            return 0;
        }
        let (mut i, mut left, mut total) = (0usize, 0usize, 0usize);
        while i < ml {
            if self.eml > 1 && left == 0 {
                total = mblen_utf8(&l[i..]);
                if total != mblen_utf8(&u[i..]) {
                    return i;
                }
                left = total;
            }
            if l[i] != u[i] {
                return if self.eml > 1 { i - (total - left) } else { i };
            }
            left = left.wrapping_sub(1);
            i += 1;
        }
        ml
    }

    /// `gbt_bytea_pf_match`.
    fn pf_match(pf: &[u8], q: &[u8]) -> bool {
        pf.len() <= q.len() && q[..pf.len()] == *pf
    }

    /// `gbt_var_node_pf_match`.
    fn node_pf_match(&self, lo: &[u8], up: &[u8], q: &[u8]) -> bool {
        self.trnc && (Self::pf_match(lo, q) || Self::pf_match(up, q))
    }

    /// `gbt_var_node_truncate`.
    fn truncate(node: &[u8], cpf: usize) -> Vec<u8> {
        let (l, u, _) = readable(node);
        let l1 = l.len().min(cpf + 1);
        let l2 = u.len().min(cpf + 1);
        key_copy(&l[..l1], &u[..l2])
    }

    /// `gbt_var_bin_union`.
    fn bin_union(&self, u: &mut Option<Vec<u8>>, e: &[u8]) {
        let tmp = readable(e).2.then(|| self.leaf2node(e)).flatten();
        let (elo, eup, _) = readable(tmp.as_deref().unwrap_or(e));
        match u {
            Some(cur) => {
                let (rlo, rup, _) = readable(cur);
                let (mut nlo, mut nup) = (rlo, rup);
                let mut update = false;
                if self.cmp(rlo, elo).is_gt() {
                    nlo = elo;
                    update = true;
                }
                if self.cmp(rup, eup).is_lt() {
                    nup = eup;
                    update = true;
                }
                if update {
                    *cur = key_copy(nlo, nup);
                }
            }
            None => *u = Some(key_copy(elo, eup)),
        }
    }
}

impl GistOpclass for VarOps {
    fn has_compress(&self) -> bool {
        true
    }

    /// `gbt_var_compress`: a leaf is the original value as one inner varlena.
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        if !leaf {
            return Ok(v.clone());
        }
        let mut out = Vec::new();
        put_var(&mut out, v.as_bytes());
        Ok(Datum::from_bytes(out))
    }

    /// `gbt_var_union`.
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let (lo, up, _) = readable(keys[0].as_bytes());
        let mut out = Some(key_copy(lo, up));
        for k in &keys[1..] {
            self.bin_union(&mut out, k.as_bytes());
        }
        let mut out = out.unwrap();
        if self.trnc {
            let plen = self.cp_len(&out);
            out = Self::truncate(&out, plen + 1);
        }
        Ok(Datum::from_bytes(out))
    }

    /// `gbt_var_penalty`.
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        let (orge, newe) = (orig.as_bytes(), add.as_bytes());
        let tmp = readable(newe).2.then(|| self.leaf2node(newe)).flatten();
        let (nlo, nup, _) = readable(tmp.as_deref().unwrap_or(newe));
        let (olo, oup, _) = readable(orge);
        let mut res = 0.0f32;
        if olo.is_empty() && oup.is_empty() {
            res = 0.0;
        } else if !((self.cmp(nlo, olo).is_ge() || Self::pf_match(olo, nlo))
            && (self.cmp(nup, oup).is_le() || Self::pf_match(oup, nup)))
        {
            let mut d = None;
            self.bin_union(&mut d, orge);
            let ol = self.cp_len(d.as_ref().unwrap());
            self.bin_union(&mut d, newe);
            let d = d.unwrap();
            let ul = self.cp_len(&d);
            let dres = if ul < ol {
                (ol - ul) as f64
            } else {
                let (ulo, uup, _) = readable(&d);
                let at = |x: &[u8]| if x.len() <= ul { 0u8 } else { x[ul] } as i32;
                let t = [at(olo), at(ulo), at(oup), at(uup)];
                ((t[0] - t[1]).abs() + (t[3] - t[2]).abs()) as f64 / 256.0
            };
            res += FLT_MIN;
            res += (dres / (ol + 1) as f64) as f32;
            res *= FLT_MAX / (self.natts + 1) as f32;
        }
        Ok(res)
    }

    /// `gbt_var_picksplit`.
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let maxoff = keys.len();
        let nodes: Vec<Vec<u8>> = keys
            .iter()
            .map(|k| {
                let b = k.as_bytes();
                match readable(b).2 {
                    true => self.leaf2node(b).unwrap_or_else(|| b.to_vec()),
                    false => b.to_vec(),
                }
            })
            .collect();
        let mut arr: Vec<(usize, &[u8])> = nodes
            .iter()
            .enumerate()
            .map(|(i, k)| (i + 1, k.as_slice()))
            .collect();
        pg_qsort(&mut arr, &mut |a, b| {
            let (al, au, _) = readable(a.1);
            let (bl, bu, _) = readable(b.1);
            self.cmp(al, bl).then_with(|| self.cmp(au, bu)) as i32
        });
        let (mut left, mut right) = (Vec::new(), Vec::new());
        let (mut ld, mut rd) = (None, None);
        for (n, (idx, k)) in arr.iter().enumerate() {
            if n < maxoff / 2 {
                self.bin_union(&mut ld, k);
                left.push(*idx as u16);
            } else {
                self.bin_union(&mut rd, k);
                right.push(*idx as u16);
            }
        }
        let (mut ld, mut rd) = (ld.unwrap(), rd.unwrap());
        if self.trnc {
            let ll = self.cp_len(&ld);
            let lr = self.cp_len(&rd);
            let ll = ll.max(lr) + 1;
            ld = Self::truncate(&ld, ll);
            rd = Self::truncate(&rd, ll);
        }
        Ok(Split {
            left,
            right,
            ldatum: Datum::from_bytes(ld),
            rdatum: Datum::from_bytes(rd),
        })
    }

    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        let (al, au, _) = readable(a.as_bytes());
        let (bl, bu, _) = readable(b.as_bytes());
        Ok(self.cmp(al, bl).is_eq() && self.cmp(au, bu).is_eq())
    }

    /// `gbt_var_consistent`.
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let (lo, up, _) = readable(key.as_bytes());
        // gbt_bit_consistent: internal pages hold the bits only (`gbt_bit_xfrm`)
        let xfrm;
        let q = if self.t == T::Bit && !leaf {
            let bits = &query.as_bytes()[4..];
            let mut v = bits.to_vec();
            v.resize(intalign(bits.len() + 4) - 4, 0);
            xfrm = v;
            &xfrm[..]
        } else {
            query.as_bytes()
        };
        let lc = |a: &[u8], b: &[u8]| self.leaf_cmp(a, b);
        let c = |a: &[u8], b: &[u8]| self.cmp(a, b);
        let pf = || self.node_pf_match(lo, up, q);
        let r = match strategy {
            BT_LE => {
                if leaf {
                    lc(q, lo).is_ge()
                } else {
                    c(q, lo).is_ge() || pf()
                }
            }
            BT_LT => {
                if leaf {
                    lc(q, lo).is_gt()
                } else {
                    c(q, lo).is_ge() || pf()
                }
            }
            BT_EQ => {
                if leaf {
                    lc(q, lo).is_eq()
                } else {
                    (c(lo, q).is_le() && c(q, up).is_le()) || pf()
                }
            }
            BT_GT => {
                if leaf {
                    lc(q, up).is_lt()
                } else {
                    c(q, up).is_le() || pf()
                }
            }
            BT_GE => {
                if leaf {
                    lc(q, up).is_le()
                } else {
                    c(q, up).is_le() || pf()
                }
            }
            BT_NE => {
                if leaf {
                    !lc(q, lo).is_eq()
                } else {
                    self.trnc || !(c(q, lo).is_eq() && c(q, up).is_eq())
                }
            }
            _ => false,
        };
        Ok((r, false))
    }

    fn has_fetch(&self) -> bool {
        true
    }

    /// `gbt_var_fetch`: the lower bound is the original value.
    fn fetch(&self, key: &Datum) -> Result<Datum> {
        Ok(Datum::from_bytes(readable(key.as_bytes()).0))
    }

    fn has_sortsupport(&self) -> bool {
        true
    }

    fn sort_cmp(&self, a: &Datum, b: &Datum) -> Result<Ordering> {
        Ok(self.leaf_cmp(readable(a.as_bytes()).0, readable(b.as_bytes()).0))
    }
}

// ---------------------------------------------------------------- SQL-level functions

fn unsupported(_: &[Datum]) -> Result<Datum> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "this function is only callable through its index access method"
    ))
}

fn gbtreekey_in(_: &[Datum]) -> Result<Datum> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "cannot accept a value of type %s", "gbtreekey?"
    ))
}

fn gbtreekey_out(_: &[Datum]) -> Result<Datum> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "cannot display a value of type %s", "gbtreekey?"
    ))
}

/// `gist_translate_cmptype_btree` (CompareType -> btree strategy).
fn translate_cmptype(a: &[Datum]) -> Result<Datum> {
    // COMPARE_LT 1, LE 2, EQ 3, GE 4, GT 5
    let s = match a[0].as_i32() {
        3 => BT_EQ,
        1 => BT_LT,
        2 => BT_LE,
        5 => BT_GT,
        4 => BT_GE,
        _ => 0,
    };
    Ok(Datum::from_i16(s as i16))
}

fn range_err(what: &str) -> PgError {
    error!(
        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
        "%s out of range", what
    )
}

fn int2_dist(a: &[Datum]) -> Result<Datum> {
    match a[0].as_i16().checked_sub(a[1].as_i16()) {
        Some(r) if r != i16::MIN => Ok(Datum::from_i16(r.abs())),
        _ => Err(range_err("smallint")),
    }
}
fn int4_dist(a: &[Datum]) -> Result<Datum> {
    match a[0].as_i32().checked_sub(a[1].as_i32()) {
        Some(r) if r != i32::MIN => Ok(Datum::from_i32(r.abs())),
        _ => Err(range_err("integer")),
    }
}
fn int8_dist(a: &[Datum]) -> Result<Datum> {
    match a[0].as_i64().checked_sub(a[1].as_i64()) {
        Some(r) if r != i64::MIN => Ok(Datum::from_i64(r.abs())),
        _ => Err(range_err("bigint")),
    }
}
fn cash_dist(a: &[Datum]) -> Result<Datum> {
    match a[0].as_i64().checked_sub(a[1].as_i64()) {
        Some(r) if r != i64::MIN => Ok(Datum::from_i64(r.abs())),
        _ => Err(range_err("money")),
    }
}
fn oid_dist(a: &[Datum]) -> Result<Datum> {
    let (x, y) = (a[0].as_oid(), a[1].as_oid());
    Ok(Datum::from_oid(x.abs_diff(y)))
}
fn float4_dist(a: &[Datum]) -> Result<Datum> {
    let (x, y) = (a[0].as_f32(), a[1].as_f32());
    let mut r = x - y;
    if r.is_infinite() && !x.is_infinite() && !y.is_infinite() {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "value out of range: overflow"
        ));
    }
    if r.is_nan() {
        r = if x.is_nan() && y.is_nan() {
            0.0
        } else if x.is_nan() || y.is_nan() {
            f32::INFINITY
        } else {
            0.0
        };
    }
    Ok(Datum::from_f32(r.abs()))
}
fn float8_dist(a: &[Datum]) -> Result<Datum> {
    let (x, y) = (a[0].as_f64(), a[1].as_f64());
    let mut r = x - y;
    if r.is_infinite() && !x.is_infinite() && !y.is_infinite() {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "value out of range: overflow"
        ));
    }
    if r.is_nan() {
        r = if x.is_nan() && y.is_nan() {
            0.0
        } else if x.is_nan() || y.is_nan() {
            f64::INFINITY
        } else {
            0.0
        };
    }
    Ok(Datum::from_f64(r.abs()))
}
fn date_dist(a: &[Datum]) -> Result<Datum> {
    Ok(Datum::from_i32(
        date::date_mi(a[0].as_i32(), a[1].as_i32())?.abs(),
    ))
}
fn time_dist(a: &[Datum]) -> Result<Datum> {
    let i = date::time_mi_time(a[0].as_i64(), a[1].as_i64());
    Ok(Datum::from_bytes(abs_interval(i)?.to_bytes().to_vec()))
}
fn ts_dist(a: &[Datum]) -> Result<Datum> {
    let (x, y) = (a[0].as_i64(), a[1].as_i64());
    if timestamp_not_finite(x) || timestamp_not_finite(y) {
        let p = Interval {
            time: i64::MAX,
            day: i32::MAX,
            month: i32::MAX,
        };
        return Ok(Datum::from_bytes(p.to_bytes().to_vec()));
    }
    Ok(Datum::from_bytes(
        abs_interval(timestamp_mi(x, y)?)?.to_bytes().to_vec(),
    ))
}
fn interval_dist(a: &[Datum]) -> Result<Datum> {
    let d = interval_mi(
        Interval::from_bytes(a[0].as_bytes()),
        Interval::from_bytes(a[1].as_bytes()),
    )?;
    Ok(Datum::from_bytes(abs_interval(d)?.to_bytes().to_vec()))
}

pub const LIBRARY: Library = Library {
    name: "btree_gist",
    register,
};

macro_rules! per_type {
    ($r:ident; $($ty:literal)*) => {$(
        $r.add(
            concat!("gbt_", $ty, "_consistent"),
            Function::GistIndexed(|_, b| gist_of($ty, b)),
        );
        $r.old_strict(&[
            (concat!("gbt_", $ty, "_union"), unsupported),
            (concat!("gbt_", $ty, "_compress"), unsupported),
            (concat!("gbt_", $ty, "_decompress"), unsupported),
            (concat!("gbt_", $ty, "_penalty"), unsupported),
            (concat!("gbt_", $ty, "_picksplit"), unsupported),
            (concat!("gbt_", $ty, "_same"), unsupported),
            (concat!("gbt_", $ty, "_distance"), unsupported),
            (concat!("gbt_", $ty, "_fetch"), unsupported),
            (concat!("gbt_", $ty, "_sortsupport"), unsupported),
        ]);
    )*};
}

fn register(r: &mut Registry) {
    r.old_strict(&[
        ("gbtreekey_in", gbtreekey_in),
        ("gbtreekey_out", gbtreekey_out),
        ("gist_translate_cmptype_btree", translate_cmptype),
        ("int2_dist", int2_dist),
        ("int4_dist", int4_dist),
        ("int8_dist", int8_dist),
        ("cash_dist", cash_dist),
        ("oid_dist", oid_dist),
        ("float4_dist", float4_dist),
        ("float8_dist", float8_dist),
        ("date_dist", date_dist),
        ("time_dist", time_dist),
        ("ts_dist", ts_dist),
        ("tstz_dist", ts_dist),
        ("interval_dist", interval_dist),
        ("gbt_decompress", unsupported),
        ("gbt_var_decompress", unsupported),
        ("gbt_var_fetch", unsupported),
    ]);
    per_type!(r; "bool" "int2" "int4" "int8" "oid" "enum" "float4" "float8" "date" "time"
        "timetz" "ts" "tstz" "cash" "intv" "macad" "macaddr" "macad8" "uuid" "inet" "text" "bpchar"
        "bytea" "bit" "varbit" "numeric");
}
