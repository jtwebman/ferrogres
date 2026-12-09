//! contrib/btree_gin/btree_gin.c: GIN opclasses with btree semantics. One
//! generic implementation driven by a per-type table (leftmost value,
//! cross-type conversions and comparison functions, indexed by the right
//! operand's type code in the high bits of the strategy number).

use ext::old::datetime::{
    DATEVAL_NOBEGIN, DT_NOBEGIN, END_TIMESTAMP, Interval, TimeTz, USECS_PER_HOUR, date,
    timestamp_cmp_timestamptz_internal, timestamp2timestamptz_opt, timestamptz2timestamp_opt,
};
use ext::old::gin::{GinOpclass, GinQuery, SEARCH_MODE_DEFAULT};
use ext::old::{
    BuiltinCx, DateTimeConfig, Datum, Function, Library, PgError, Registry, Result, builtin,
    builtin_cx, error, sqlstate,
};
use std::any::Any;

type Cvt = fn(&Datum, &DateTimeConfig) -> Datum;

struct Kind {
    leftmost: fn() -> Datum,
    /// By rhs type code: conversion to the indexed type (none = as is).
    cvt: &'static [Option<Cvt>],
    /// By rhs type code: `typecmp(query, key)`.
    cmp: &'static [&'static str],
}

fn zeros(n: usize) -> Datum {
    Datum::from_bytes(vec![0u8; n])
}

// conversions (clamping where inexact: only the scan start matters)
macro_rules! clamp {
    ($name:ident, $as:ident, $to:ty, $mk:ident) => {
        fn $name(d: &Datum, _: &DateTimeConfig) -> Datum {
            Datum::$mk(d.$as().clamp(<$to>::MIN as _, <$to>::MAX as _) as $to)
        }
    };
}
clamp!(cvt_i4_i2, as_i32, i16, from_i16);
clamp!(cvt_i8_i2, as_i64, i16, from_i16);
clamp!(cvt_i8_i4, as_i64, i32, from_i32);
fn cvt_i2_i4(d: &Datum, _: &DateTimeConfig) -> Datum {
    Datum::from_i32(d.as_i16() as i32)
}
fn cvt_i2_i8(d: &Datum, _: &DateTimeConfig) -> Datum {
    Datum::from_i64(d.as_i16() as i64)
}
fn cvt_i4_i8(d: &Datum, _: &DateTimeConfig) -> Datum {
    Datum::from_i64(d.as_i32() as i64)
}
fn cvt_f8_f4(d: &Datum, _: &DateTimeConfig) -> Datum {
    Datum::from_f32(d.as_f64() as f32)
}
fn cvt_f4_f8(d: &Datum, _: &DateTimeConfig) -> Datum {
    Datum::from_f64(d.as_f32() as f64)
}
/// The `_safe` conversions' result is useful as is on overflow.
fn sat<T>(r: std::result::Result<T, T>) -> T {
    r.unwrap_or_else(|v| v)
}
fn cvt_date_ts(d: &Datum, _: &DateTimeConfig) -> Datum {
    Datum::from_i64(sat(date::date2timestamp_safe(d.as_i32())))
}
fn cvt_tstz_ts(d: &Datum, c: &DateTimeConfig) -> Datum {
    let val = d.as_i64();
    let mut r = sat(timestamptz2timestamp_opt(val, &c.timezone));
    // result <= val is critical (see btree_gin.c cvt_timestamptz_timestamp)
    if r == i64::MAX {
        r = END_TIMESTAMP;
    }
    while timestamp_cmp_timestamptz_internal(r, val, c).is_gt() {
        r -= USECS_PER_HOUR;
    }
    Datum::from_i64(r)
}
fn cvt_date_tstz(d: &Datum, c: &DateTimeConfig) -> Datum {
    Datum::from_i64(sat(date::date2timestamptz_safe(d.as_i32(), c)))
}
fn cvt_ts_tstz(d: &Datum, c: &DateTimeConfig) -> Datum {
    Datum::from_i64(sat(timestamp2timestamptz_opt(d.as_i64(), &c.timezone)))
}
fn cvt_ts_date(d: &Datum, _: &DateTimeConfig) -> Datum {
    Datum::from_i32(date::timestamp_date(d.as_i64()).unwrap_or(DATEVAL_NOBEGIN))
}
fn cvt_tstz_date(d: &Datum, c: &DateTimeConfig) -> Datum {
    Datum::from_i32(date::timestamptz_date(d.as_i64(), c).unwrap_or(DATEVAL_NOBEGIN))
}
fn cvt_name_text(d: &Datum, _: &DateTimeConfig) -> Datum {
    let b = d.as_bytes();
    Datum::from_bytes(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())])
}
fn cvt_text_name(d: &Datum, _: &DateTimeConfig) -> Datum {
    let b = d.as_bytes();
    let mut len = b.len().min(63);
    // pg_mbcliplen for UTF8: do not cut a multibyte character
    while len < b.len() && len > 0 && (b[len] & 0xC0) == 0x80 {
        len -= 1;
    }
    let mut out = vec![0u8; 64];
    out[..len].copy_from_slice(&b[..len]);
    Datum::from_bytes(out)
}

fn empty() -> Datum {
    Datum::from_bytes(Vec::new())
}

macro_rules! kind {
    ($lm:expr, [$($cvt:expr),*], [$($cmp:expr),*]) => {
        Kind { leftmost: $lm, cvt: &[$($cvt),*], cmp: &[$($cmp),*] }
    };
}

#[rustfmt::skip]
fn kind_of(ty: &str) -> Option<Kind> {
    Some(match ty {
        "int2" => kind!(|| Datum::from_i16(i16::MIN), [None, Some(cvt_i4_i2), Some(cvt_i8_i2)], ["btint2cmp", "btint42cmp", "btint82cmp"]),
        "int4" => kind!(|| Datum::from_i32(i32::MIN), [None, Some(cvt_i2_i4), Some(cvt_i8_i4)], ["btint4cmp", "btint24cmp", "btint84cmp"]),
        "int8" => kind!(|| Datum::from_i64(i64::MIN), [None, Some(cvt_i2_i8), Some(cvt_i4_i8)], ["btint8cmp", "btint28cmp", "btint48cmp"]),
        "float4" => kind!(|| Datum::from_f32(f32::NEG_INFINITY), [None, Some(cvt_f8_f4)], ["btfloat4cmp", "btfloat84cmp"]),
        "float8" => kind!(|| Datum::from_f64(f64::NEG_INFINITY), [None, Some(cvt_f4_f8)], ["btfloat8cmp", "btfloat48cmp"]),
        "money" => kind!(|| Datum::from_i64(i64::MIN), [None], ["cash_cmp"]),
        "oid" => kind!(|| Datum::from_oid(0), [None], ["btoidcmp"]),
        "timestamp" => kind!(|| Datum::from_i64(DT_NOBEGIN), [None, Some(cvt_date_ts), Some(cvt_tstz_ts)], ["timestamp_cmp", "date_cmp_timestamp", "timestamptz_cmp_timestamp"]),
        "timestamptz" => kind!(|| Datum::from_i64(DT_NOBEGIN), [None, Some(cvt_date_tstz), Some(cvt_ts_tstz)], ["timestamp_cmp", "date_cmp_timestamptz", "timestamp_cmp_timestamptz"]),
        "time" => kind!(|| Datum::from_i64(0), [None], ["time_cmp"]),
        "timetz" => kind!(|| Datum::from_bytes(TimeTz { time: 0, zone: -24 * 3600 }.to_bytes().to_vec()), [None], ["timetz_cmp"]),
        "date" => kind!(|| Datum::from_i32(DATEVAL_NOBEGIN), [None, Some(cvt_ts_date), Some(cvt_tstz_date)], ["date_cmp", "timestamp_cmp_date", "timestamptz_cmp_date"]),
        "interval" => kind!(|| Datum::from_bytes(Interval::NOBEGIN.to_bytes().to_vec()), [None], ["interval_cmp"]),
        "macaddr" => kind!(|| zeros(6), [None], ["macaddr_cmp"]),
        "macaddr8" => kind!(|| zeros(8), [None], ["macaddr8_cmp"]),
        "inet" | "cidr" => kind!(|| Datum::from_bytes(ext::old::network::inet_in("0.0.0.0/0").expect("inet")), [None], ["network_cmp"]),
        "text" => kind!(empty, [None, Some(cvt_name_text)], ["bttextcmp", "btnametextcmp"]),
        "bpchar" => kind!(empty, [None], ["bpcharcmp"]),
        "char" => kind!(|| Datum::from_char(0), [None], ["btcharcmp"]),
        "bytea" => kind!(empty, [None], ["byteacmp"]),
        "bit" | "varbit" => kind!(|| Datum::from_bytes(ext::old::varbit::varbit_in("", -1).expect("varbit")), [None], ["bitcmp"]),
        // a zero-length value stands for the leftmost numeric (gin_numeric_cmp)
        "numeric" => kind!(empty, [None], ["numeric_cmp"]),
        // enum OID 0 is the leftmost (gin_enum_cmp)
        // ponytail: compares by OID, not enumsortorder (wrong after ALTER TYPE ... ADD VALUE BEFORE/AFTER)
        "anyenum" => kind!(|| Datum::from_oid(0), [None], ["btoidcmp"]),
        "uuid" => kind!(|| zeros(16), [None], ["uuid_cmp"]),
        "name" => kind!(|| zeros(64), [None, Some(cvt_text_name)], ["btnamecmp", "bttextnamecmp"]),
        "bool" => kind!(|| Datum::from_bool(false), [None], ["btboolcmp"]),
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum Cmp {
    Plain(ext::old::Builtin),
    Cx(BuiltinCx),
}

struct QueryInfo {
    strategy: u16,
    orig: Datum,
    typecmp: Cmp,
    dt: DateTimeConfig,
}

struct BtreeGin {
    kind: Kind,
}

fn owned(v: &Datum) -> Datum {
    match v {
        Datum::ByVal(_) => v.clone(),
        _ => Datum::from_bytes(v.as_bytes()),
    }
}

impl GinOpclass for BtreeGin {
    fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>> {
        // values stored in the index are not toasted
        Ok(vec![Some(owned(v))])
    }

    fn extract_query(&self, q: &Datum, strategy: u16) -> Result<GinQuery> {
        self.extract_query_dt(q, strategy, &DateTimeConfig::default())
    }

    // matches gin_btree_extract_query
    fn extract_query_dt(&self, q: &Datum, strategy: u16, dt: &DateTimeConfig) -> Result<GinQuery> {
        let (btree, rhs) = ((strategy & 0x0F) as i32, (strategy >> 4) as usize);
        let cvt = self.kind.cvt.get(rhs).copied().flatten();
        let name = self
            .kind
            .cmp
            .get(rhs)
            .ok_or_else(|| bad_strategy(strategy))?;
        let q = owned(q);
        let (entry, partial) = match btree {
            1 | 2 => ((self.kind.leftmost)(), true),
            4 | 5 => (cvt.map_or_else(|| q.clone(), |f| f(&q, dt)), true),
            3 => match cvt {
                Some(f) => (f(&q, dt), true),
                None => (q.clone(), false),
            },
            _ => return Err(bad_strategy(strategy)),
        };
        let typecmp = match builtin(name) {
            Some(f) => Cmp::Plain(f),
            None => Cmp::Cx(builtin_cx(name).ok_or_else(|| bad_strategy(strategy))?),
        };
        Ok(GinQuery {
            entries: vec![Some(entry)],
            partial: vec![partial],
            search_mode: SEARCH_MODE_DEFAULT,
            extra: Box::new(QueryInfo {
                strategy,
                orig: q,
                typecmp,
                dt: dt.clone(),
            }) as Box<dyn Any + Send + Sync>,
        })
    }

    fn consistent(&self, _: &GinQuery, _: u16, _: &[bool]) -> Result<bool> {
        Ok(true)
    }

    // matches gin_btree_compare_prefix
    fn compare_partial(&self, q: &GinQuery, _i: usize, key: &Datum, _s: u16) -> Result<i32> {
        let d = q
            .extra
            .downcast_ref::<QueryInfo>()
            .expect("btree_gin query");
        let args = [d.orig.clone(), key.clone()];
        let cmp = match d.typecmp {
            Cmp::Plain(f) => f(&args)?,
            Cmp::Cx(f) => f(&args, &d.dt)?,
        }
        .as_i32();
        Ok(match (d.strategy & 0x0F) as i32 {
            1 => i32::from(cmp <= 0),
            2 => i32::from(cmp < 0),
            3 => i32::from(cmp != 0),
            4 => {
                if cmp <= 0 {
                    0
                } else {
                    -1
                }
            }
            _ => {
                if cmp < 0 {
                    0
                } else {
                    -1
                }
            }
        })
    }
}

fn bad_strategy(s: u16) -> PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unrecognized strategy number: %d", s as i32
    )
}

fn unsupported(_: &[Datum]) -> Result<Datum> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "this function is only callable through its index access method"
    ))
}

fn numeric_cmp(a: &[Datum]) -> Result<Datum> {
    let (x, y) = (a[0].as_bytes(), a[1].as_bytes());
    match (x.is_empty(), y.is_empty()) {
        (true, true) => Ok(Datum::from_i32(0)),
        (true, false) => Ok(Datum::from_i32(-1)),
        (false, true) => Ok(Datum::from_i32(1)),
        _ => builtin("numeric_cmp").expect("numeric_cmp")(a),
    }
}

// matches gin_enum_cmp
fn enum_cmp(a: &[Datum]) -> Result<Datum> {
    Ok(Datum::from_i32(a[0].as_oid().cmp(&a[1].as_oid()) as i32))
}

fn gin_of(ty: &'static str) -> Result<Box<dyn GinOpclass>> {
    Ok(Box::new(BtreeGin {
        kind: kind_of(ty).expect("btree_gin type"),
    }))
}

pub const LIBRARY: Library = Library {
    name: "btree_gin",
    register,
};

macro_rules! per_type {
    ($r:ident; $($ty:literal)*) => {$(
        $r.add(concat!("gin_extract_value_", $ty), Function::Gin(|_| gin_of($ty)));
        $r.add(concat!("gin_extract_query_", $ty), Function::Strict(unsupported));
        $r.add(concat!("gin_compare_prefix_", $ty), Function::Strict(unsupported));
    )*};
}

fn register(r: &mut Registry) {
    r.old_strict(&[
        ("gin_numeric_cmp", numeric_cmp),
        ("gin_enum_cmp", enum_cmp),
        ("gin_btree_consistent", unsupported),
    ]);
    per_type!(r; "anyenum" "bit" "bool" "bpchar" "bytea" "char" "cidr" "date" "float4" "float8"
        "inet" "int2" "int4" "int8" "interval" "macaddr" "macaddr8" "money" "name" "numeric"
        "oid" "text" "time" "timestamp" "timestamptz" "timetz" "uuid" "varbit");
}
