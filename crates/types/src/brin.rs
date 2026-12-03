//! BRIN bloom and minmax-multi support: the bloom filter (matches
//! src/backend/access/brin/brin_bloom.c), the minmax-multi range buffer's
//! serialized form, the per-type distance functions and the
//! `pg_brin_*_summary` output (brin_minmax_multi.c). The algorithms that
//! need the opclass's operators live in `query::brinutil`.
//!
//! Datums are varlena bodies (no header). A bloom summary is
//! `flags u16, nhashes u8, pad, nbits u32, nbits_set u32, bitmap`; a
//! minmax-multi summary is `typid u32, nranges i32, nvalues i32,
//! maxvalues i32, values` (`SerializedRanges` without its length word).

use crate::{Datum, Result, hashfn};
use errors::{error, sqlstate};

// ---------------------------------------------------------------- bloom

/// `BLOOM_MIN_NDISTINCT_PER_RANGE`.
pub const BLOOM_MIN_NDISTINCT: f64 = 16.0;
/// `BLOOM_DEFAULT_NDISTINCT_PER_RANGE`: 10% of the values.
pub const BLOOM_DEFAULT_NDISTINCT: f64 = -0.1;
/// `BLOOM_DEFAULT_FALSE_POSITIVE_RATE`.
pub const BLOOM_DEFAULT_FPR: f64 = 0.01;
/// `MaxHeapTuplesPerPage`.
pub const MAX_HEAP_TUPLES_PER_PAGE: f64 = 291.0;
const BLOOM_SEED_1: u64 = 0x71d9_24af;
const BLOOM_SEED_2: u64 = 0xba48_b314;
const BLOOM_HDR: usize = 12;
/// `BloomMaxFilterSize` (BLCKSZ 8192, BrinSpecialSpace 8, BrinTuple 5).
const BLOOM_MAX_FILTER: usize = (8192 - (32 + 8 + 5)) & !7;

/// `brin_bloom_get_ndistinct`.
pub fn bloom_ndistinct(opt: f64, pages_per_range: u32) -> i32 {
    let maxtuples = MAX_HEAP_TUPLES_PER_PAGE * pages_per_range as f64;
    let mut nd = opt;
    if nd < 0.0 {
        nd = -nd * maxtuples;
    }
    nd = nd.max(BLOOM_MIN_NDISTINCT).min(maxtuples);
    nd as i32
}

/// `bloom_init` (with `bloom_filter_size`).
pub fn bloom_init(ndistinct: i32, fpr: f64) -> Result<Vec<u8>> {
    let mut nbits = (-(ndistinct as f64 * fpr.ln()) / 2f64.ln().powi(2)).ceil() as i64;
    let nbytes = (nbits + 7) / 8;
    nbits = nbytes * 8;
    let mut k = 2f64.ln() * nbits as f64 / ndistinct as f64;
    k = if k - k.floor() >= 0.5 {
        k.ceil()
    } else {
        k.floor()
    };
    if nbytes as usize > BLOOM_MAX_FILTER {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "the bloom filter is too large (%d > %zu)", nbytes as i32, BLOOM_MAX_FILTER
        ));
    }
    let mut f = vec![0u8; BLOOM_HDR + nbytes as usize];
    f[2] = k as i32 as u8;
    f[4..8].copy_from_slice(&(nbits as u32).to_le_bytes());
    Ok(f)
}

fn u32_at(f: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(f[i..i + 4].try_into().unwrap())
}

fn bloom_hashes(f: &[u8], value: u32) -> (u64, u64) {
    let nbits = u32_at(f, 4) as u64;
    let h = |seed| hashfn::hash_bytes_extended(&value.to_le_bytes(), seed) % nbits;
    (h(BLOOM_SEED_1), h(BLOOM_SEED_2))
}

/// `bloom_add_value`: whether any bit was newly set.
pub fn bloom_add(f: &mut [u8], value: u32) -> bool {
    let (h1, h2) = bloom_hashes(f, value);
    let (nbits, nhashes) = (u32_at(f, 4) as u64, f[2] as u64);
    let mut updated = false;
    for i in 0..nhashes {
        let h = ((h1 + i * h2) % nbits) as u32 as usize;
        let (byte, bit) = (BLOOM_HDR + h / 8, h % 8);
        if f[byte] & (1 << bit) == 0 {
            f[byte] |= 1 << bit;
            let set = u32_at(f, 8) + 1;
            f[8..12].copy_from_slice(&set.to_le_bytes());
            updated = true;
        }
    }
    updated
}

/// `bloom_contains_value`.
pub fn bloom_contains(f: &[u8], value: u32) -> bool {
    let (h1, h2) = bloom_hashes(f, value);
    let (nbits, nhashes) = (u32_at(f, 4) as u64, f[2] as u64);
    (0..nhashes).all(|i| {
        let h = ((h1 + i * h2) % nbits) as u32 as usize;
        f[BLOOM_HDR + h / 8] & (1 << (h % 8)) != 0
    })
}

/// `brin_bloom_union`: OR `b` into `a`.
pub fn bloom_union(a: &mut [u8], b: &[u8]) {
    let n = u32_at(a, 4) as usize / 8;
    for i in 0..n {
        a[BLOOM_HDR + i] |= b[BLOOM_HDR + i];
    }
    let set: u32 = a[BLOOM_HDR..BLOOM_HDR + n]
        .iter()
        .map(|x| x.count_ones())
        .sum();
    a[8..12].copy_from_slice(&set.to_le_bytes());
}

/// `brin_bloom_summary_out`.
pub fn bloom_summary_out(f: &[u8]) -> String {
    format!(
        "{{mode: hashed  nhashes: {}  nbits: {}  nbits_set: {}}}",
        f[2],
        u32_at(f, 4),
        u32_at(f, 8)
    )
}

// --------------------------------------------------------- minmax-multi

/// `Ranges`: `values` holds `2 * nranges` range bounds, then `nvalues`
/// points (the first `nsorted` of them sorted).
#[derive(Clone, Debug, PartialEq)]
pub struct Ranges {
    pub nranges: usize,
    pub nsorted: usize,
    pub nvalues: usize,
    pub maxvalues: usize,
    pub target_maxvalues: usize,
    pub values: Vec<Datum>,
}

/// `brin_range_serialize` for a deduplicated buffer of type `typid`
/// (`typlen`, `byval`).
pub fn range_serialize(r: &Ranges, typid: u32, typlen: i16, byval: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&typid.to_le_bytes());
    out.extend_from_slice(&(r.nranges as i32).to_le_bytes());
    out.extend_from_slice(&(r.nvalues as i32).to_le_bytes());
    out.extend_from_slice(&(r.target_maxvalues as i32).to_le_bytes());
    for v in &r.values {
        if byval {
            out.extend_from_slice(&v.word().to_le_bytes()[..typlen as usize]);
        } else if typlen > 0 {
            out.extend_from_slice(&v.as_bytes()[..typlen as usize]);
        } else {
            // varlena as heap_fill_tuple stores it: short header if it fits
            let b = v.as_bytes();
            if b.len() < 0x7F {
                out.push(((b.len() + 1) << 1 | 1) as u8);
            } else {
                out.extend_from_slice(&(((b.len() + 4) << 2) as u32).to_le_bytes());
            }
            out.extend_from_slice(b);
        }
    }
    out
}

/// `brin_range_deserialize`: the buffer (with room for `maxvalues`) and
/// the stored type.
pub fn range_deserialize(maxvalues: usize, b: &[u8], typlen: i16, byval: bool) -> (Ranges, u32) {
    let i32_at = |i: usize| i32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let typid = u32_at(b, 0);
    let (nranges, nvalues) = (i32_at(4) as usize, i32_at(8) as usize);
    let n = 2 * nranges + nvalues;
    let mut values = Vec::with_capacity(n);
    let mut p = 16;
    for _ in 0..n {
        if byval {
            let mut w = [0u8; 8];
            w[..typlen as usize].copy_from_slice(&b[p..p + typlen as usize]);
            values.push(Datum::ByVal(u64::from_le_bytes(w)));
            p += typlen as usize;
        } else if typlen > 0 {
            values.push(Datum::from_bytes(b[p..p + typlen as usize].to_vec()));
            p += typlen as usize;
        } else if b[p] & 1 == 1 {
            let size = (b[p] >> 1) as usize;
            values.push(Datum::from_bytes(b[p + 1..p + size].to_vec()));
            p += size;
        } else {
            let size = (u32_at(b, p) >> 2) as usize;
            values.push(Datum::from_bytes(b[p + 4..p + size].to_vec()));
            p += size;
        }
    }
    (
        Ranges {
            nranges,
            nsorted: nvalues,
            nvalues,
            maxvalues,
            target_maxvalues: i32_at(12) as usize,
            values,
        },
        typid,
    )
}

/// `array_out` of a text[] of `items`.
fn text_array(items: &[String]) -> String {
    let q = |s: &String| {
        let plain = !s.is_empty()
            && !s.eq_ignore_ascii_case("null")
            && !s.chars().any(|c| {
                matches!(c, '{' | '}' | ',' | '"' | '\\') || c.is_ascii_whitespace() || c == '\x0b'
            });
        if plain {
            s.clone()
        } else {
            let mut o = String::from("\"");
            for c in s.chars() {
                if c == '"' || c == '\\' {
                    o.push('\\');
                }
                o.push(c);
            }
            o.push('"');
            o
        }
    };
    format!("{{{}}}", items.iter().map(q).collect::<Vec<_>>().join(","))
}

/// `brin_minmax_multi_summary_out`. `typ_io` gives the stored type's
/// byval/len; the values print through the built-in type's output.
pub fn minmax_multi_summary_out(b: &[u8]) -> String {
    let typid = u32_at(b, 0);
    let (typlen, byval) = stored_type(typid);
    let (r, _) = range_deserialize(
        i32::from_le_bytes(b[12..16].try_into().unwrap()) as usize,
        b,
        typlen,
        byval,
    );
    let io = crate::type_io(typid);
    let out = |d: &Datum| match &io {
        Some(io) => io.output_with(
            d,
            &crate::OutputConfig::default(),
            &crate::DateTimeConfig::default(),
        ),
        None => String::new(),
    };
    let mut s = format!(
        "{{nranges: {}  nvalues: {}  maxvalues: {}",
        r.nranges, r.nvalues, r.maxvalues
    );
    let mut idx = 0;
    let mut ranges = Vec::new();
    for _ in 0..r.nranges {
        let (a, b) = (out(&r.values[idx]), out(&r.values[idx + 1]));
        idx += 2;
        ranges.push(format!("{a} ... {b}"));
    }
    if r.nranges > 0 {
        s += &format!(" ranges: {}", text_array(&ranges));
    }
    let points: Vec<String> = (0..r.nvalues).map(|i| out(&r.values[idx + i])).collect();
    if r.nvalues > 0 {
        s += &format!(" values: {}", text_array(&points));
    }
    s.push('}');
    s
}

/// (`typlen`, `typbyval`) of the types minmax-multi opclasses cover.
pub fn stored_type(typid: u32) -> (i16, bool) {
    use crate::typoid::*;
    match typid {
        INT2 => (2, true),
        INT4 | OID | DATE | FLOAT4 => (4, true),
        INT8 | FLOAT8 | TIME | TIMESTAMP | TIMESTAMPTZ | PG_LSN => (8, true),
        TID => (6, false),
        MACADDR => (6, false),
        MACADDR8 => (8, false),
        TIMETZ => (12, false),
        INTERVAL | UUID => (16, false),
        _ => (-1, false),
    }
}

// ------------------------------------------------------------ distances

fn f8(v: f64) -> Result<Datum> {
    Ok(Datum::from_f64(v))
}

fn float_distance(a1: f64, a2: f64) -> Result<Datum> {
    if a1.is_nan() && a2.is_nan() {
        return f8(0.0);
    }
    if a1.is_nan() || a2.is_nan() {
        return f8(f64::INFINITY);
    }
    f8(a2 - a1)
}

pub fn distance_float4(a: &[Datum]) -> Result<Datum> {
    float_distance(a[0].as_f32() as f64, a[1].as_f32() as f64)
}
pub fn distance_float8(a: &[Datum]) -> Result<Datum> {
    float_distance(a[0].as_f64(), a[1].as_f64())
}
pub fn distance_int2(a: &[Datum]) -> Result<Datum> {
    f8(a[1].as_i16() as f64 - a[0].as_i16() as f64)
}
pub fn distance_int4(a: &[Datum]) -> Result<Datum> {
    f8(a[1].as_i32() as f64 - a[0].as_i32() as f64)
}
pub fn distance_int8(a: &[Datum]) -> Result<Datum> {
    f8(a[1].as_i64() as f64 - a[0].as_i64() as f64)
}
pub fn distance_tid(a: &[Datum]) -> Result<Datum> {
    let d = |x: &Datum| {
        let (b, o) = crate::tid::tid_parts(x.as_bytes());
        b as f64 * MAX_HEAP_TUPLES_PER_PAGE + o as f64
    };
    f8(d(&a[1]) - d(&a[0]))
}
pub fn distance_numeric(a: &[Datum]) -> Result<Datum> {
    use crate::numeric::*;
    let (a1, a2) = (a[0].as_bytes(), a[1].as_bytes());
    match (numeric_is_nan(a1), numeric_is_nan(a2)) {
        (true, true) => return f8(0.0),
        (true, _) | (_, true) => return f8(f64::INFINITY),
        _ => {}
    }
    match numeric_sub(a2, a1) {
        Ok(d) => f8(numeric_float8_no_overflow(&d)),
        Err(_) => f8(f64::INFINITY),
    }
}
pub fn distance_uuid(a: &[Datum]) -> Result<Datum> {
    let (u1, u2) = (a[0].as_bytes(), a[1].as_bytes());
    let mut delta = 0.0;
    for i in (0..16).rev() {
        delta += (u2[i] as i32 - u1[i] as i32) as f64;
        delta /= 256.0;
    }
    f8(delta)
}
pub fn distance_date(a: &[Datum]) -> Result<Datum> {
    f8(a[1].as_i32() as f64 - a[0].as_i32() as f64)
}
pub fn distance_time(a: &[Datum]) -> Result<Datum> {
    f8((a[1].as_i64() - a[0].as_i64()) as f64)
}
pub fn distance_timestamp(a: &[Datum]) -> Result<Datum> {
    f8(a[1].as_i64() as f64 - a[0].as_i64() as f64)
}
pub fn distance_timetz(a: &[Datum]) -> Result<Datum> {
    use crate::datetime::TimeTz;
    let (ta, tb) = (
        TimeTz::from_bytes(a[0].as_bytes()),
        TimeTz::from_bytes(a[1].as_bytes()),
    );
    f8(((tb.time - ta.time) + (tb.zone - ta.zone) as i64 * 1_000_000) as f64)
}
pub fn distance_interval(a: &[Datum]) -> Result<Datum> {
    use crate::datetime::{Interval, USECS_PER_DAY};
    let (ia, ib) = (
        Interval::from_bytes(a[0].as_bytes()),
        Interval::from_bytes(a[1].as_bytes()),
    );
    let dayfraction = (ib.time % USECS_PER_DAY) - (ia.time % USECS_PER_DAY);
    let mut days = (ib.time / USECS_PER_DAY) - (ia.time / USECS_PER_DAY);
    days += ib.day as i64 - ia.day as i64;
    days += (ib.month as i64 - ia.month as i64) * 30;
    f8(days as f64 + dayfraction as f64 / USECS_PER_DAY as f64)
}
pub fn distance_pg_lsn(a: &[Datum]) -> Result<Datum> {
    f8(a[1].word().wrapping_sub(a[0].word()) as f64)
}
fn mac_distance(a: &[Datum]) -> Result<Datum> {
    let (x, y) = (a[0].as_bytes(), a[1].as_bytes());
    let mut delta = 0.0;
    for i in (0..x.len()).rev() {
        delta += y[i] as f64 - x[i] as f64;
        delta /= 256.0;
    }
    f8(delta)
}
pub fn distance_macaddr(a: &[Datum]) -> Result<Datum> {
    mac_distance(a)
}
pub fn distance_macaddr8(a: &[Datum]) -> Result<Datum> {
    mac_distance(a)
}
pub fn distance_inet(a: &[Datum]) -> Result<Datum> {
    use crate::network::Inet;
    let (ia, ib) = (
        Inet::from_bytes(a[0].as_bytes()),
        Inet::from_bytes(a[1].as_bytes()),
    );
    if ia.family != ib.family {
        return f8(1.0);
    }
    let len = if ia.family == crate::network::PGSQL_AF_INET {
        4
    } else {
        16
    };
    let (mut addra, mut addrb) = (ia.addr, ib.addr);
    for i in 0..len {
        for (addr, bits) in [(&mut addra, ia.bits as i32), (&mut addrb, ib.bits as i32)] {
            let nbits = (bits - i as i32 * 8).max(0);
            if nbits < 8 {
                addr[i] &= (0xFFu32 << (8 - nbits)) as u8;
            }
        }
    }
    let mut delta = 0.0;
    for i in (0..len).rev() {
        delta += addrb[i] as f64 - addra[i] as f64;
        delta /= 256.0;
    }
    f8(delta)
}

/// The distance functions by `prosrc`.
pub fn distance_builtin(name: &str) -> Option<crate::builtins::Builtin> {
    Some(match name {
        "brin_minmax_multi_distance_float4" => distance_float4,
        "brin_minmax_multi_distance_float8" => distance_float8,
        "brin_minmax_multi_distance_int2" => distance_int2,
        "brin_minmax_multi_distance_int4" => distance_int4,
        "brin_minmax_multi_distance_int8" => distance_int8,
        "brin_minmax_multi_distance_tid" => distance_tid,
        "brin_minmax_multi_distance_numeric" => distance_numeric,
        "brin_minmax_multi_distance_uuid" => distance_uuid,
        "brin_minmax_multi_distance_date" => distance_date,
        "brin_minmax_multi_distance_time" => distance_time,
        "brin_minmax_multi_distance_timestamp" => distance_timestamp,
        "brin_minmax_multi_distance_timetz" => distance_timetz,
        "brin_minmax_multi_distance_interval" => distance_interval,
        "brin_minmax_multi_distance_pg_lsn" => distance_pg_lsn,
        "brin_minmax_multi_distance_macaddr" => distance_macaddr,
        "brin_minmax_multi_distance_macaddr8" => distance_macaddr8,
        "brin_minmax_multi_distance_inet" => distance_inet,
        _ => return None,
    })
}
