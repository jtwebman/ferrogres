//! Multirange types: the stored format, I/O and operators of
//! src/backend/utils/adt/multirangetypes.c.
//!
//! A multirange value is a sorted list of non-empty, non-touching ranges
//! (`Vec<Range>`, the type's [`RangeInfo`] is that of its range type).
//! Stored: the multirange type OID, the range count, an offset item per
//! range but the first, a flags byte per range, then the ranges' bounds
//! (each range padded to the subtype's alignment). The operators search
//! linearly where upstream bisects (`ponytail: O(n); bsearch if long
//! multiranges matter`); the results are the same since the members never
//! overlap.

use crate::range::*;
use crate::{Datum, Oid, Result, getarray, getbytes, hashfn, is_space};
use errors::{args, error, sqlstate};
use std::cmp::Ordering;

const OFF_BIT: u32 = 0x8000_0000;
const STRIDE: usize = 4;

fn alignby(a: u8) -> usize {
    match a {
        b's' => 2,
        b'i' => 4,
        b'd' => 8,
        _ => 1,
    }
}

fn corrupt() -> errors::PgError {
    error!(sqlstate::DATA_CORRUPTED, "invalid multirange value")
}

/// `MultirangeTypeGetOid`.
pub fn multirange_typid(b: &[u8]) -> Oid {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}

/// `rangeCount`.
pub fn range_count(b: &[u8]) -> usize {
    u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize
}

/// `multirange_canonicalize`: sort, drop empties, merge touching ranges.
pub fn canonicalize(info: &RangeInfo, mut ranges: Vec<Range>) -> Result<Vec<Range>> {
    let mut err = None;
    ranges.sort_by(|a, b| match range_cmp(info, a, b) {
        Ok(c) => c.cmp(&0),
        Err(e) => {
            err.get_or_insert(e);
            Ordering::Equal
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    let mut out: Vec<Range> = Vec::new();
    for cur in ranges {
        if cur.empty {
            continue;
        }
        let Some(last) = out.last() else {
            out.push(cur);
            continue;
        };
        if range_adjacent(info, last, &cur)? {
            let u = range_union(info, last, &cur, false)?;
            *out.last_mut().unwrap() = u;
        } else if range_before(info, last, &cur)? {
            out.push(cur);
        } else {
            let u = range_union(info, last, &cur, true)?;
            *out.last_mut().unwrap() = u;
        }
    }
    Ok(out)
}

/// `make_multirange`: canonicalize, then store.
pub fn make_multirange(typid: Oid, info: &RangeInfo, ranges: Vec<Range>) -> Result<Datum> {
    Ok(encode(typid, info, &canonicalize(info, ranges)?))
}

/// The stored bytes of canonical `ranges` (`write_multirange_data`).
pub fn encode(typid: Oid, info: &RangeInfo, ranges: &[Range]) -> Datum {
    let n = ranges.len();
    let a = alignby(info.elem.align);
    let mut v = typid.to_le_bytes().to_vec();
    v.extend_from_slice(&(n as u32).to_le_bytes());
    let items_at = v.len();
    v.resize(v.len() + 4 * n.saturating_sub(1) + n, 0);
    // boundaries start at an aligned offset (the header counts 4 bytes)
    while !(v.len() + 4).is_multiple_of(a) {
        v.push(0);
    }
    let begin = v.len();
    let mut prev = 0u32;
    for (i, r) in ranges.iter().enumerate() {
        let off = (v.len() - begin) as u32;
        if i > 0 {
            let it = if i % STRIDE != 0 {
                off - prev
            } else {
                off | OFF_BIT
            };
            v[items_at + 4 * (i - 1)..items_at + 4 * i].copy_from_slice(&it.to_le_bytes());
            prev = off;
        }
        let enc = r.encode(info);
        let b = enc.as_bytes();
        v[items_at + 4 * n.saturating_sub(1) + i] = range_flags(b);
        let body = &b[4..b.len() - 1];
        v.extend_from_slice(body);
        while !(v.len() - begin).is_multiple_of(a) {
            v.push(0);
        }
    }
    Datum::from_bytes(v)
}

/// `multirange_deserialize`.
pub fn decode(b: &[u8], info: &RangeInfo) -> Result<Vec<Range>> {
    let n = range_count(b);
    if b.len() < 8 + 4 * n.saturating_sub(1) + n {
        return Err(corrupt());
    }
    let items_at = 8;
    let flags_at = items_at + 4 * n.saturating_sub(1);
    let a = alignby(info.elem.align);
    let mut begin = flags_at + n + 4;
    begin = begin.next_multiple_of(a) - 4;
    let item = |i: usize| {
        u32::from_le_bytes(
            b[items_at + 4 * i..items_at + 4 * i + 4]
                .try_into()
                .unwrap(),
        )
    };
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mut off = 0usize;
        let mut j = i;
        while j > 0 {
            let it = item(j - 1);
            off += (it & !OFF_BIT) as usize;
            if it & OFF_BIT != 0 {
                break;
            }
            j -= 1;
        }
        let flags = b[flags_at + i];
        let body = b.get(begin + off..).ok_or_else(corrupt)?;
        out.push(Range::decode_body(flags, body, info)?.0);
    }
    Ok(out)
}

// --- text and binary I/O -----------------------------------------------------

fn malformed(s: &str, detail: &'static str) -> errors::PgError {
    error!(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        "malformed multirange literal: \"%s\"", s
    )
    .detail(detail, args![])
}

#[derive(PartialEq)]
enum St {
    BeforeRange,
    InRange,
    InRangeEscaped,
    InRangeQuoted,
    InRangeQuotedEscaped,
    AfterRange,
    Finished,
}

/// `multirange_in`; `range_in` parses one member.
pub fn multirange_in(
    s: &str,
    typid: Oid,
    info: &RangeInfo,
    range_in: &mut dyn FnMut(&str) -> Result<Datum>,
) -> Result<Datum> {
    let b = s.as_bytes();
    let mut p = 0;
    while p < b.len() && is_space(b[p]) {
        p += 1;
    }
    if b.get(p) == Some(&b'{') {
        p += 1;
    } else {
        return Err(malformed(s, "Missing left brace."));
    }
    let mut st = St::BeforeRange;
    let mut seen = 0;
    let mut begin = 0;
    let mut ranges = Vec::new();
    while st != St::Finished {
        let Some(&ch) = b.get(p) else {
            return Err(malformed(s, "Unexpected end of input."));
        };
        if is_space(ch) {
            p += 1;
            continue;
        }
        match st {
            St::BeforeRange => {
                if ch == b'[' || ch == b'(' {
                    begin = p;
                    st = St::InRange;
                } else if ch == b'}' && seen == 0 {
                    st = St::Finished;
                } else if b.len() >= p + 5 && b[p..p + 5].eq_ignore_ascii_case(b"empty") {
                    seen += 1;
                    p += 4;
                    st = St::AfterRange;
                } else {
                    return Err(malformed(s, "Expected range start."));
                }
            }
            St::InRange => {
                if ch == b']' || ch == b')' {
                    seen += 1;
                    let d = range_in(&s[begin..=p])?;
                    let r = Range::decode(d.as_bytes(), info)?;
                    if !r.empty {
                        ranges.push(r);
                    }
                    st = St::AfterRange;
                } else if ch == b'"' {
                    st = St::InRangeQuoted;
                } else if ch == b'\\' {
                    st = St::InRangeEscaped;
                }
            }
            St::InRangeEscaped => st = St::InRange,
            St::InRangeQuoted => {
                if ch == b'"' {
                    if b.get(p + 1) == Some(&b'"') {
                        p += 1;
                    } else {
                        st = St::InRange;
                    }
                } else if ch == b'\\' {
                    st = St::InRangeQuotedEscaped;
                }
            }
            St::AfterRange => {
                if ch == b',' {
                    st = St::BeforeRange;
                } else if ch == b'}' {
                    st = St::Finished;
                } else {
                    return Err(malformed(s, "Expected comma or end of multirange."));
                }
            }
            St::InRangeQuotedEscaped => st = St::InRangeQuoted,
            St::Finished => unreachable!(),
        }
        p += 1;
    }
    while p < b.len() && is_space(b[p]) {
        p += 1;
    }
    if p < b.len() {
        return Err(malformed(s, "Junk after closing right brace."));
    }
    make_multirange(typid, info, ranges)
}

/// `multirange_out`; `range_out` prints one member.
pub fn multirange_out(
    b: &[u8],
    info: &RangeInfo,
    range_out: &mut dyn FnMut(&Datum) -> Result<String>,
) -> Result<String> {
    let mut o = String::from("{");
    for (i, r) in decode(b, info)?.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        o.push_str(&range_out(&r.encode(info))?);
    }
    o.push('}');
    Ok(o)
}

/// `multirange_recv`; `range_recv` receives one member.
pub fn multirange_recv(
    buf: &mut &[u8],
    typid: Oid,
    info: &RangeInfo,
    range_recv: &mut dyn FnMut(&mut &[u8]) -> Result<Datum>,
) -> Result<Datum> {
    let n = u32::from_be_bytes(getarray(buf)?) as usize;
    let mut ranges = Vec::new();
    for _ in 0..n {
        let len = u32::from_be_bytes(getarray(buf)?) as usize;
        let mut data = getbytes(buf, len)?;
        let d = range_recv(&mut data)?;
        ranges.push(Range::decode(d.as_bytes(), info)?);
    }
    if !buf.is_empty() {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid message format"
        ));
    }
    make_multirange(typid, info, ranges)
}

/// `multirange_send`; `range_send` sends one member.
pub fn multirange_send(
    b: &[u8],
    info: &RangeInfo,
    range_send: &mut dyn FnMut(&Datum) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let rs = decode(b, info)?;
    let mut o = (rs.len() as u32).to_be_bytes().to_vec();
    for r in &rs {
        let s = range_send(&r.encode(info))?;
        o.extend_from_slice(&(s.len() as u32).to_be_bytes());
        o.extend_from_slice(&s);
    }
    Ok(o)
}

// --- operators ----------------------------------------------------------------

fn lo(m: &[Range]) -> &Bound {
    &m[0].lower
}
fn up(m: &[Range]) -> &Bound {
    &m[m.len() - 1].upper
}

/// `multirange_get_union_range` / `range_merge_from_multirange`.
pub fn union_range(info: &RangeInfo, m: &[Range]) -> Result<Range> {
    match m.len() {
        0 => make_range(
            info,
            Bound::new(None, false, true),
            Bound::new(None, false, false),
            true,
        ),
        1 => Ok(m[0].clone()),
        _ => make_range(info, lo(m).clone(), up(m).clone(), false),
    }
}

pub fn multirange_eq(info: &RangeInfo, a: &[Range], b: &[Range]) -> Result<bool> {
    if a.len() != b.len() {
        return Ok(false);
    }
    for (x, y) in a.iter().zip(b) {
        if cmp_bounds(info, &x.lower, &y.lower)? != 0 || cmp_bounds(info, &x.upper, &y.upper)? != 0
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `multirange_cmp`.
pub fn multirange_cmp(info: &RangeInfo, a: &[Range], b: &[Range]) -> Result<i32> {
    let mut cmp = 0;
    for i in 0..a.len().max(b.len()) {
        if i >= a.len() {
            return Ok(-1);
        }
        if i >= b.len() {
            return Ok(1);
        }
        cmp = cmp_bounds(info, &a[i].lower, &b[i].lower)?;
        if cmp == 0 {
            cmp = cmp_bounds(info, &a[i].upper, &b[i].upper)?;
        }
        if cmp != 0 {
            break;
        }
    }
    Ok(cmp)
}

pub fn contains_elem(info: &RangeInfo, m: &[Range], v: &Datum) -> Result<bool> {
    for r in m {
        if range_contains_elem(info, r, v)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `multirange_contains_range_internal`.
pub fn contains_range(info: &RangeInfo, m: &[Range], r: &Range) -> Result<bool> {
    if r.empty {
        return Ok(true);
    }
    for x in m {
        if range_contains(info, x, r)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `range_contains_multirange_internal`.
pub fn range_contains_mr(info: &RangeInfo, r: &Range, m: &[Range]) -> Result<bool> {
    if m.is_empty() {
        return Ok(true);
    }
    if r.empty {
        return Ok(false);
    }
    bounds_contain(info, &r.lower, &r.upper, lo(m), up(m))
}

/// `multirange_contains_multirange_internal`.
pub fn contains_mr(info: &RangeInfo, a: &[Range], b: &[Range]) -> Result<bool> {
    if b.is_empty() {
        return Ok(true);
    }
    if a.is_empty() {
        return Ok(false);
    }
    let mut i1 = 0;
    for y in b {
        while cmp_bounds(info, &a[i1].upper, &y.lower)? < 0 {
            i1 += 1;
            if i1 >= a.len() {
                return Ok(false);
            }
        }
        if !bounds_contain(info, &a[i1].lower, &a[i1].upper, &y.lower, &y.upper)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `range_overlaps_multirange_internal`.
pub fn range_overlaps_mr(info: &RangeInfo, r: &Range, m: &[Range]) -> Result<bool> {
    if r.empty || m.is_empty() {
        return Ok(false);
    }
    for x in m {
        if range_overlaps(info, r, x)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `multirange_overlaps_multirange_internal`.
pub fn overlaps_mr(info: &RangeInfo, a: &[Range], b: &[Range]) -> Result<bool> {
    if a.is_empty() || b.is_empty() {
        return Ok(false);
    }
    let mut i1 = 0;
    for y in b {
        while cmp_bounds(info, &a[i1].upper, &y.lower)? < 0 {
            i1 += 1;
            if i1 >= a.len() {
                return Ok(false);
            }
        }
        if bounds_overlap(info, &a[i1].lower, &a[i1].upper, &y.lower, &y.upper)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The relation between a left and right operand, as sets of bounds:
/// `l` is (first lower, last upper) of the left operand.
fn ends(m: &[Range]) -> (&Bound, &Bound) {
    (lo(m), up(m))
}

/// `X overleft Y` for any of range/multirange: upper(X) <= upper(Y).
pub fn mr_overleft(info: &RangeInfo, x: &[Range], y: &[Range]) -> Result<bool> {
    if x.is_empty() || y.is_empty() {
        return Ok(false);
    }
    Ok(cmp_bounds(info, ends(x).1, ends(y).1)? <= 0)
}

/// `X overright Y`: lower(X) >= lower(Y).
pub fn mr_overright(info: &RangeInfo, x: &[Range], y: &[Range]) -> Result<bool> {
    if x.is_empty() || y.is_empty() {
        return Ok(false);
    }
    Ok(cmp_bounds(info, ends(x).0, ends(y).0)? >= 0)
}

/// `X before Y`: upper(X) < lower(Y).
pub fn mr_before(info: &RangeInfo, x: &[Range], y: &[Range]) -> Result<bool> {
    if x.is_empty() || y.is_empty() {
        return Ok(false);
    }
    Ok(cmp_bounds(info, ends(x).1, ends(y).0)? < 0)
}

/// `X after Y` = `Y before X`.
pub fn mr_after(info: &RangeInfo, x: &[Range], y: &[Range]) -> Result<bool> {
    mr_before(info, y, x)
}

/// `multirange_adjacent_multirange` and the range variants.
pub fn mr_adjacent(info: &RangeInfo, x: &[Range], y: &[Range]) -> Result<bool> {
    if x.is_empty() || y.is_empty() {
        return Ok(false);
    }
    if bounds_adjacent(info, up(x).clone(), lo(y).clone())? {
        return Ok(true);
    }
    bounds_adjacent(info, up(y).clone(), lo(x).clone())
}

/// `multirange_minus_internal`.
pub fn mr_minus(info: &RangeInfo, a: &[Range], b: &[Range]) -> Result<Vec<Range>> {
    if a.is_empty() || b.is_empty() {
        return Ok(a.to_vec());
    }
    let mut out = Vec::new();
    let mut i2 = 0;
    let mut r2: Option<&Range> = b.first();
    let next = |i2: &mut usize| {
        *i2 += 1;
        b.get(*i2)
    };
    for r1 in a {
        let mut r1 = r1.clone();
        while let Some(x) = r2 {
            if range_before(info, x, &r1)? {
                r2 = next(&mut i2);
            } else {
                break;
            }
        }
        while let Some(x) = r2 {
            if let Some((first, rest)) = range_split(info, &r1, x)? {
                out.push(first);
                r1 = rest;
                r2 = next(&mut i2);
            } else if range_overlaps(info, &r1, x)? {
                r1 = range_minus(info, &r1, x)?;
                if r1.empty || range_before(info, &r1, x)? {
                    break;
                }
                r2 = next(&mut i2);
            } else {
                break;
            }
        }
        out.push(r1);
    }
    Ok(out)
}

/// `multirange_intersect_internal`.
pub fn mr_intersect(info: &RangeInfo, a: &[Range], b: &[Range]) -> Result<Vec<Range>> {
    if a.is_empty() || b.is_empty() {
        return Ok(vec![]);
    }
    let mut out = Vec::new();
    let mut i2 = 0;
    let mut r2: Option<&Range> = b.first();
    let next = |i2: &mut usize| {
        *i2 += 1;
        b.get(*i2)
    };
    for r1 in a {
        while let Some(x) = r2 {
            if range_before(info, x, r1)? {
                r2 = next(&mut i2);
            } else {
                break;
            }
        }
        while let Some(x) = r2 {
            if range_overlaps(info, r1, x)? {
                out.push(range_intersect(info, r1, x)?);
                if range_overleft(info, x, r1)? {
                    r2 = next(&mut i2);
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        if r2.is_none() {
            break;
        }
    }
    Ok(out)
}

/// `hash_multirange`.
pub fn hash_multirange(info: &RangeInfo, m: &[Range]) -> Result<u32> {
    let mut result: u32 = 1;
    for r in m {
        let h = hash_range(info, r)?;
        result = (result << 5).wrapping_sub(result).wrapping_add(h);
    }
    Ok(result)
}

/// `hash_multirange_extended`, given the subtype's extended hash `h`.
pub fn hash_multirange_extended(
    m: &[Range],
    seed: i64,
    h: &dyn Fn(&Datum) -> Result<u64>,
) -> Result<u64> {
    let mut result: u64 = 1;
    for r in m {
        let rh = crate::range::hash_range_extended(r, seed, h)?;
        result = (result << 5).wrapping_sub(result).wrapping_add(rh);
    }
    Ok(result)
}

#[allow(dead_code)]
fn _unused() {
    let _ = hashfn::hash_bytes;
}
