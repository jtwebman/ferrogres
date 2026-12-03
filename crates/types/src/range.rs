//! Range types: the stored format, text and binary I/O, canonicalization and
//! the operators of src/backend/utils/adt/rangetypes.c.
//!
//! A range type is generic over its subtype, so everything here takes a
//! [`RangeInfo`] (upstream's typcache entry: the subtype's storage, its
//! comparison function, the canonical function). The caller finds it in the
//! catalog (`pg_range`). A range value is stored as in upstream: the range
//! type OID, the lower and upper bound (each aligned as the subtype wants;
//! varlena bounds may use a 1-byte header), then a flags byte.
//! [`Datum::ByRef`] holds those bytes minus the 4-byte varlena header, but
//! alignment counts the header, as for arrays.

use crate::array::Elem;
use crate::{Datum, Oid, Result, getarray, getbyte, getbytes, hashfn, is_space, varlena};
use errors::{args, error, sqlstate};

pub const RANGE_EMPTY: u8 = 0x01;
pub const RANGE_LB_INC: u8 = 0x02;
pub const RANGE_UB_INC: u8 = 0x04;
pub const RANGE_LB_INF: u8 = 0x08;
pub const RANGE_UB_INF: u8 = 0x10;
const RANGE_LB_NULL: u8 = 0x20;
const RANGE_UB_NULL: u8 = 0x40;
const RANGE_EMPTY_LITERAL: &str = "empty";

pub fn has_lbound(flags: u8) -> bool {
    flags & (RANGE_EMPTY | RANGE_LB_NULL | RANGE_LB_INF) == 0
}
pub fn has_ubound(flags: u8) -> bool {
    flags & (RANGE_EMPTY | RANGE_UB_NULL | RANGE_UB_INF) == 0
}

/// The subtype's comparison (the btree support function, `rng_cmp_proc`).
pub type Cmp<'a> = &'a dyn Fn(&Datum, &Datum) -> Result<i32>;

/// The subtype's hash function.
pub type HashFn<'a> = &'a dyn Fn(&Datum) -> Result<u32>;

/// Which built-in canonical function a range type has (`rngcanonical`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Canonical {
    None,
    Int4,
    Int8,
    Date,
}

impl Canonical {
    /// From the `prosrc` of `pg_range.rngcanonical`.
    pub fn from_prosrc(s: &str) -> Option<Canonical> {
        Some(match s {
            "int4range_canonical" => Canonical::Int4,
            "int8range_canonical" => Canonical::Int8,
            "daterange_canonical" => Canonical::Date,
            _ => return None,
        })
    }
}

/// upstream's `TypeCacheEntry` for a range type.
pub struct RangeInfo<'a> {
    /// The range type's OID.
    pub typid: Oid,
    /// The subtype's `typlen`, `typbyval`, `typalign`.
    pub elem: Elem,
    /// The subtype's `typstorage`.
    pub storage: u8,
    pub cmp: Cmp<'a>,
    pub canonical: Canonical,
    /// The subtype's hash function, if it has one.
    pub hash: Option<HashFn<'a>>,
}

/// `RangeBound`.
#[derive(Clone, Debug)]
pub struct Bound {
    pub val: Datum,
    pub infinite: bool,
    pub inclusive: bool,
    /// A lower bound (else an upper one).
    pub lower: bool,
}

impl Bound {
    /// A bound of `val` (`None` = infinite).
    pub fn new(val: Option<Datum>, inclusive: bool, lower: bool) -> Bound {
        Bound {
            infinite: val.is_none(),
            val: val.unwrap_or(Datum::ByVal(0)),
            inclusive,
            lower,
        }
    }
}

/// A deserialized, normalized range (empty ranges have no bounds worth
/// looking at; infinite bounds are not inclusive).
#[derive(Clone, Debug)]
pub struct Range {
    pub empty: bool,
    pub lower: Bound,
    pub upper: Bound,
}

fn alignby(a: u8) -> usize {
    match a {
        b's' => 2,
        b'i' => 4,
        b'd' => 8,
        _ => 1,
    }
}

fn corrupt() -> errors::PgError {
    error!(sqlstate::DATA_CORRUPTED, "invalid range value")
}

/// `RangeTypeGetOid`.
pub fn range_typid(b: &[u8]) -> Oid {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}

/// `range_get_flags`.
pub fn range_flags(b: &[u8]) -> u8 {
    *b.last().unwrap()
}

impl Range {
    /// `make_empty_range` before canonicalization.
    pub fn empty() -> Range {
        Range {
            empty: true,
            lower: Bound::new(None, false, true),
            upper: Bound::new(None, false, false),
        }
        .zeroed()
    }

    fn zeroed(mut self) -> Range {
        self.lower.infinite = false;
        self.upper.infinite = false;
        self
    }

    pub fn flags(&self) -> u8 {
        if self.empty {
            return RANGE_EMPTY;
        }
        let mut f = 0;
        if self.lower.infinite {
            f |= RANGE_LB_INF;
        } else if self.lower.inclusive {
            f |= RANGE_LB_INC;
        }
        if self.upper.infinite {
            f |= RANGE_UB_INF;
        } else if self.upper.inclusive {
            f |= RANGE_UB_INC;
        }
        f
    }

    /// The stored bytes (`range_serialize` after the flags are settled).
    pub fn encode(&self, info: &RangeInfo) -> Datum {
        let flags = self.flags();
        let mut v = info.typid.to_le_bytes().to_vec();
        // `pos` counts the 4-byte varlena header
        if has_lbound(flags) {
            write_bound(&mut v, &self.lower.val, info);
        }
        if has_ubound(flags) {
            write_bound(&mut v, &self.upper.val, info);
        }
        v.push(flags);
        Datum::from_bytes(v)
    }

    /// `range_deserialize`.
    pub fn decode(b: &[u8], info: &RangeInfo) -> Result<Range> {
        let flags = *b.last().ok_or_else(corrupt)?;
        let body = b.get(4..b.len() - 1).ok_or_else(corrupt)?;
        Range::decode_body(flags, body, info).map(|r| r.0)
    }

    /// Bounds from `body` (the bytes between the type OID and the flags;
    /// they start 8 bytes into the value for alignment purposes) and the
    /// number of bytes they use.
    pub fn decode_body(flags: u8, body: &[u8], info: &RangeInfo) -> Result<(Range, usize)> {
        let mut p = 0;
        let mut lval = Datum::ByVal(0);
        let mut uval = Datum::ByVal(0);
        if has_lbound(flags) {
            lval = read_bound(body, &mut p, info)?;
        }
        if has_ubound(flags) {
            uval = read_bound(body, &mut p, info)?;
        }
        let empty = flags & RANGE_EMPTY != 0;
        Ok((
            Range {
                empty,
                lower: Bound {
                    val: lval,
                    infinite: flags & RANGE_LB_INF != 0,
                    inclusive: flags & RANGE_LB_INC != 0,
                    lower: true,
                },
                upper: Bound {
                    val: uval,
                    infinite: flags & RANGE_UB_INF != 0,
                    inclusive: flags & RANGE_UB_INC != 0,
                    lower: false,
                },
            },
            p,
        ))
    }
}

/// `datum_write`: a bound at the end of `v` (value offset `8 + v.len()`... the
/// vector starts at the type OID, so offset `v.len() + 4`).
fn write_bound(v: &mut Vec<u8>, d: &Datum, info: &RangeInfo) {
    let e = &info.elem;
    let a = alignby(e.align);
    let pad = |v: &mut Vec<u8>| {
        while !(v.len() + 4).is_multiple_of(a) {
            v.push(0);
        }
    };
    match e.len {
        -1 => {
            let p = d.as_bytes();
            if info.storage != b'p' && varlena::can_make_short(p.len()) {
                varlena::write_short(v, p);
            } else {
                pad(v);
                varlena::write_4b(v, p);
            }
        }
        -2 => {
            v.extend_from_slice(d.as_bytes());
            v.push(0);
        }
        l if e.byval => {
            pad(v);
            v.extend_from_slice(&d.word().to_le_bytes()[..l as usize]);
        }
        _ => {
            pad(v);
            v.extend_from_slice(d.as_bytes());
        }
    }
}

/// `att_align_pointer` then `fetch_att`/`att_addlength_pointer`; `body`
/// starts at value offset 8 and `p` is the offset into it.
fn read_bound(body: &[u8], p: &mut usize, info: &RangeInfo) -> Result<Datum> {
    let e = &info.elem;
    let a = alignby(e.align);
    let align = e.len != -2 && (e.len != -1 || body.get(*p).ok_or_else(corrupt)? == &0);
    if align {
        while !(*p + 8).is_multiple_of(a) {
            *p += 1;
        }
    }
    let rest = body.get(*p..).ok_or_else(corrupt)?;
    let (d, size) = match e.len {
        -1 => {
            let (pl, n) = varlena::decode(rest)?;
            (Datum::from_bytes(pl.into_owned()), n)
        }
        -2 => {
            let z = rest.iter().position(|&c| c == 0).ok_or_else(corrupt)?;
            (Datum::from_bytes(&rest[..z]), z + 1)
        }
        l if e.byval => {
            let l = l as usize;
            let mut w = [0u8; 8];
            w[..l].copy_from_slice(rest.get(..l).ok_or_else(corrupt)?);
            (Datum::ByVal(u64::from_le_bytes(w)), l)
        }
        l => {
            let l = l as usize;
            (Datum::from_bytes(rest.get(..l).ok_or_else(corrupt)?), l)
        }
    };
    *p += size;
    Ok(d)
}

// --- comparison ------------------------------------------------------------

/// `range_cmp_bounds`.
pub fn cmp_bounds(info: &RangeInfo, b1: &Bound, b2: &Bound) -> Result<i32> {
    if b1.infinite && b2.infinite {
        return Ok(if b1.lower == b2.lower {
            0
        } else if b1.lower {
            -1
        } else {
            1
        });
    } else if b1.infinite {
        return Ok(if b1.lower { -1 } else { 1 });
    } else if b2.infinite {
        return Ok(if b2.lower { 1 } else { -1 });
    }
    let result = (info.cmp)(&b1.val, &b2.val)?;
    if result == 0 {
        return Ok(if !b1.inclusive && !b2.inclusive {
            if b1.lower == b2.lower {
                0
            } else if b1.lower {
                1
            } else {
                -1
            }
        } else if !b1.inclusive {
            if b1.lower { 1 } else { -1 }
        } else if !b2.inclusive {
            if b2.lower { -1 } else { 1 }
        } else {
            0
        });
    }
    Ok(result)
}

/// `range_cmp_bound_values`.
pub fn cmp_bound_values(info: &RangeInfo, b1: &Bound, b2: &Bound) -> Result<i32> {
    if b1.infinite && b2.infinite {
        return Ok(if b1.lower == b2.lower {
            0
        } else if b1.lower {
            -1
        } else {
            1
        });
    } else if b1.infinite {
        return Ok(if b1.lower { -1 } else { 1 });
    } else if b2.infinite {
        return Ok(if b2.lower { 1 } else { -1 });
    }
    (info.cmp)(&b1.val, &b2.val)
}

// --- construction ----------------------------------------------------------

/// `range_serialize`: settle the flags (and check the bounds), without
/// canonicalizing.
pub fn serialize(info: &RangeInfo, lower: Bound, upper: Bound, empty: bool) -> Result<Range> {
    if empty {
        return Ok(Range::empty());
    }
    let cmp = cmp_bound_values(info, &lower, &upper)?;
    if cmp > 0 {
        return Err(error!(
            sqlstate::DATA_EXCEPTION,
            "range lower bound must be less than or equal to range upper bound"
        ));
    }
    if cmp == 0 && !(lower.inclusive && upper.inclusive) {
        return Ok(Range::empty());
    }
    let norm = |mut b: Bound| {
        if b.infinite {
            b.inclusive = false;
        }
        b
    };
    Ok(Range {
        empty: false,
        lower: norm(lower),
        upper: norm(upper),
    })
}

/// `make_range`: serialize and canonicalize.
pub fn make_range(info: &RangeInfo, lower: Bound, upper: Bound, empty: bool) -> Result<Range> {
    let r = serialize(info, lower, upper, empty)?;
    if r.empty || info.canonical == Canonical::None {
        return Ok(r);
    }
    canonicalize(info, r)
}

/// `int4range_canonical`, `int8range_canonical`, `daterange_canonical`.
fn canonicalize(info: &RangeInfo, mut r: Range) -> Result<Range> {
    let step = |b: &mut Bound| -> Result<()> {
        let v = &b.val;
        let nv = match info.canonical {
            Canonical::Int4 => {
                let x = v.as_i32();
                if x == i32::MAX {
                    return Err(error!(
                        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                        "integer out of range"
                    ));
                }
                Datum::from_i32(x + 1)
            }
            Canonical::Int8 => {
                let x = v.as_i64();
                if x == i64::MAX {
                    return Err(error!(
                        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                        "bigint out of range"
                    ));
                }
                Datum::from_i64(x + 1)
            }
            Canonical::Date => {
                let x = v.as_i32();
                if x == crate::datetime::DATEVAL_NOEND || x == crate::datetime::DATEVAL_NOBEGIN {
                    return Ok(());
                }
                let x = x.wrapping_add(1);
                if !crate::datetime::is_valid_date(x as i64) {
                    return Err(error!(
                        sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
                        "date out of range"
                    ));
                }
                Datum::from_i32(x)
            }
            Canonical::None => unreachable!(),
        };
        b.val = nv;
        b.inclusive = !b.inclusive;
        Ok(())
    };
    if !r.lower.infinite && !r.lower.inclusive {
        step(&mut r.lower)?;
    }
    if !r.upper.infinite && r.upper.inclusive {
        step(&mut r.upper)?;
    }
    serialize(info, r.lower, r.upper, false)
}

/// `range_constructor2` / `range_constructor3` (`flags` = `"[)"` for two).
pub fn range_constructor(
    info: &RangeInfo,
    lower: Option<Datum>,
    upper: Option<Datum>,
    flags: &str,
) -> Result<Range> {
    let f = parse_flags(flags)?;
    make_range(
        info,
        Bound::new(lower, f & RANGE_LB_INC != 0, true),
        Bound::new(upper, f & RANGE_UB_INC != 0, false),
        false,
    )
}

/// `range_parse_flags`.
pub fn parse_flags(s: &str) -> Result<u8> {
    let bad = || {
        error!(sqlstate::SYNTAX_ERROR, "invalid range bound flags").hint(
            "Valid values are \"[]\", \"[)\", \"(]\", and \"()\".",
            args![],
        )
    };
    let b = s.as_bytes();
    if b.len() != 2 {
        return Err(bad());
    }
    let mut f = 0;
    match b[0] {
        b'[' => f |= RANGE_LB_INC,
        b'(' => {}
        _ => return Err(bad()),
    }
    match b[1] {
        b']' => f |= RANGE_UB_INC,
        b')' => {}
        _ => return Err(bad()),
    }
    Ok(f)
}

// --- text I/O --------------------------------------------------------------

fn malformed(s: &str, detail: &'static str) -> errors::PgError {
    error!(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        "malformed range literal: \"%s\"", s
    )
    .detail(detail, args![])
}

fn skip_space(b: &[u8], p: &mut usize) {
    while *p < b.len() && is_space(b[*p]) {
        *p += 1;
    }
}

/// `range_parse_bound`: the bound's text, `None` if empty and unquoted.
fn parse_bound(s: &str, p: &mut usize) -> Result<Option<String>> {
    let b = s.as_bytes();
    let at = |p: usize| b.get(p).copied().unwrap_or(0);
    if matches!(at(*p), b',' | b')' | b']') {
        return Ok(None);
    }
    let mut buf = Vec::new();
    let mut inquote = false;
    while inquote || !matches!(at(*p), b',' | b')' | b']') {
        let ch = at(*p);
        *p += 1;
        if ch == 0 {
            return Err(malformed(s, "Unexpected end of input."));
        }
        if ch == b'\\' {
            if at(*p) == 0 {
                return Err(malformed(s, "Unexpected end of input."));
            }
            buf.push(b[*p]);
            *p += 1;
        } else if ch == b'"' {
            if !inquote {
                inquote = true;
            } else if at(*p) == b'"' {
                buf.push(b'"');
                *p += 1;
            } else {
                inquote = false;
            }
        } else {
            buf.push(ch);
        }
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

/// `range_parse`: flags and the two bounds' text.
fn parse(s: &str) -> Result<(u8, Option<String>, Option<String>)> {
    let b = s.as_bytes();
    let mut p = 0;
    skip_space(b, &mut p);
    let n = RANGE_EMPTY_LITERAL.len();
    if b.len() >= p + n && b[p..p + n].eq_ignore_ascii_case(RANGE_EMPTY_LITERAL.as_bytes()) {
        p += n;
        skip_space(b, &mut p);
        if p < b.len() {
            return Err(malformed(s, "Junk after \"empty\" key word."));
        }
        return Ok((RANGE_EMPTY, None, None));
    }
    let mut flags = 0;
    match b.get(p) {
        Some(b'[') => {
            flags |= RANGE_LB_INC;
            p += 1;
        }
        Some(b'(') => p += 1,
        _ => return Err(malformed(s, "Missing left parenthesis or bracket.")),
    }
    let lb = parse_bound(s, &mut p)?;
    if lb.is_none() {
        flags |= RANGE_LB_INF;
    }
    if b.get(p) == Some(&b',') {
        p += 1;
    } else {
        return Err(malformed(s, "Missing comma after lower bound."));
    }
    let ub = parse_bound(s, &mut p)?;
    if ub.is_none() {
        flags |= RANGE_UB_INF;
    }
    match b.get(p) {
        Some(b']') => {
            flags |= RANGE_UB_INC;
            p += 1;
        }
        Some(b')') => p += 1,
        _ => return Err(malformed(s, "Too many commas.")),
    }
    skip_space(b, &mut p);
    if p < b.len() {
        return Err(malformed(s, "Junk after right parenthesis or bracket."));
    }
    Ok((flags, lb, ub))
}

/// `range_in`.
pub fn range_in(
    s: &str,
    info: &RangeInfo,
    input: &mut dyn FnMut(&str) -> Result<Datum>,
) -> Result<Datum> {
    let (flags, lb, ub) = parse(s)?;
    let lower = match (has_lbound(flags), lb) {
        (true, Some(t)) => Some(input(&t)?),
        _ => None,
    };
    let upper = match (has_ubound(flags), ub) {
        (true, Some(t)) => Some(input(&t)?),
        _ => None,
    };
    let r = make_range(
        info,
        Bound::new(lower, flags & RANGE_LB_INC != 0, true),
        Bound::new(upper, flags & RANGE_UB_INC != 0, false),
        flags & RANGE_EMPTY != 0,
    )?;
    Ok(r.encode(info))
}

/// `range_bound_escape`.
fn bound_escape(v: &str) -> String {
    let nq = v.is_empty()
        || v.bytes()
            .any(|c| matches!(c, b'"' | b'\\' | b'(' | b')' | b'[' | b']' | b',') || is_space(c));
    let mut o = String::new();
    if nq {
        o.push('"');
    }
    for c in v.chars() {
        if c == '"' || c == '\\' {
            o.push(c);
        }
        o.push(c);
    }
    if nq {
        o.push('"');
    }
    o
}

/// `range_deparse`.
pub fn deparse(flags: u8, lb: Option<&str>, ub: Option<&str>) -> String {
    if flags & RANGE_EMPTY != 0 {
        return RANGE_EMPTY_LITERAL.into();
    }
    let mut o = String::new();
    o.push(if flags & RANGE_LB_INC != 0 { '[' } else { '(' });
    if let (true, Some(l)) = (has_lbound(flags), lb) {
        o.push_str(&bound_escape(l));
    }
    o.push(',');
    if let (true, Some(u)) = (has_ubound(flags), ub) {
        o.push_str(&bound_escape(u));
    }
    o.push(if flags & RANGE_UB_INC != 0 { ']' } else { ')' });
    o
}

/// `range_out`.
pub fn range_out(
    b: &[u8],
    info: &RangeInfo,
    output: &mut dyn FnMut(&Datum) -> Result<String>,
) -> Result<String> {
    let r = Range::decode(b, info)?;
    let flags = range_flags(b);
    let l = if has_lbound(flags) {
        Some(output(&r.lower.val)?)
    } else {
        None
    };
    let u = if has_ubound(flags) {
        Some(output(&r.upper.val)?)
    } else {
        None
    };
    Ok(deparse(flags, l.as_deref(), u.as_deref()))
}

// --- binary I/O ------------------------------------------------------------

/// `range_recv`.
pub fn range_recv(
    buf: &mut &[u8],
    info: &RangeInfo,
    recv: &mut dyn FnMut(&mut &[u8]) -> Result<Datum>,
) -> Result<Datum> {
    let flags =
        getbyte(buf)? & (RANGE_EMPTY | RANGE_LB_INC | RANGE_LB_INF | RANGE_UB_INC | RANGE_UB_INF);
    let mut bound = |buf: &mut &[u8]| -> Result<Datum> {
        let n = u32::from_be_bytes(getarray(buf)?) as usize;
        let mut data = getbytes(buf, n)?;
        recv(&mut data)
    };
    let lower = if has_lbound(flags) {
        Some(bound(buf)?)
    } else {
        None
    };
    let upper = if has_ubound(flags) {
        Some(bound(buf)?)
    } else {
        None
    };
    if !buf.is_empty() {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid message format"
        ));
    }
    let r = make_range(
        info,
        Bound::new(lower, flags & RANGE_LB_INC != 0, true),
        Bound::new(upper, flags & RANGE_UB_INC != 0, false),
        flags & RANGE_EMPTY != 0,
    )?;
    Ok(r.encode(info))
}

/// `range_send`.
pub fn range_send(
    b: &[u8],
    info: &RangeInfo,
    send: &mut dyn FnMut(&Datum) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let r = Range::decode(b, info)?;
    let flags = range_flags(b);
    let mut o = vec![flags];
    for (has, d) in [
        (has_lbound(flags), &r.lower.val),
        (has_ubound(flags), &r.upper.val),
    ] {
        if has {
            let s = send(d)?;
            o.extend_from_slice(&(s.len() as u32).to_be_bytes());
            o.extend_from_slice(&s);
        }
    }
    Ok(o)
}

// --- operators -------------------------------------------------------------

/// `range_eq_internal`.
pub fn range_eq(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<bool> {
    if r1.empty && r2.empty {
        return Ok(true);
    }
    if r1.empty != r2.empty {
        return Ok(false);
    }
    Ok(
        cmp_bounds(info, &r1.lower, &r2.lower)? == 0
            && cmp_bounds(info, &r1.upper, &r2.upper)? == 0,
    )
}

/// `range_contains_internal`.
pub fn range_contains(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<bool> {
    if r2.empty {
        return Ok(true);
    } else if r1.empty {
        return Ok(false);
    }
    Ok(
        cmp_bounds(info, &r1.lower, &r2.lower)? <= 0
            && cmp_bounds(info, &r1.upper, &r2.upper)? >= 0,
    )
}

/// `range_contains_elem_internal`.
pub fn range_contains_elem(info: &RangeInfo, r: &Range, val: &Datum) -> Result<bool> {
    if r.empty {
        return Ok(false);
    }
    if !r.lower.infinite {
        let c = (info.cmp)(&r.lower.val, val)?;
        if c > 0 || (c == 0 && !r.lower.inclusive) {
            return Ok(false);
        }
    }
    if !r.upper.infinite {
        let c = (info.cmp)(&r.upper.val, val)?;
        if c < 0 || (c == 0 && !r.upper.inclusive) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn range_before(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<bool> {
    if r1.empty || r2.empty {
        return Ok(false);
    }
    Ok(cmp_bounds(info, &r1.upper, &r2.lower)? < 0)
}

pub fn range_after(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<bool> {
    if r1.empty || r2.empty {
        return Ok(false);
    }
    Ok(cmp_bounds(info, &r1.lower, &r2.upper)? > 0)
}

/// `bounds_adjacent`.
pub fn bounds_adjacent(info: &RangeInfo, mut a: Bound, mut b: Bound) -> Result<bool> {
    let cmp = cmp_bound_values(info, &a, &b)?;
    if cmp < 0 {
        if info.canonical == Canonical::None {
            return Ok(false);
        }
        a.inclusive = !a.inclusive;
        b.inclusive = !b.inclusive;
        a.lower = true;
        b.lower = false;
        Ok(make_range(info, a, b, false)?.empty)
    } else if cmp == 0 {
        Ok(a.inclusive != b.inclusive)
    } else {
        Ok(false)
    }
}

pub fn range_adjacent(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<bool> {
    if r1.empty || r2.empty {
        return Ok(false);
    }
    Ok(bounds_adjacent(info, r1.upper.clone(), r2.lower.clone())?
        || bounds_adjacent(info, r2.upper.clone(), r1.lower.clone())?)
}

/// `range_bounds_overlaps` (multirangetypes.c).
pub fn bounds_overlap(
    info: &RangeInfo,
    l1: &Bound,
    u1: &Bound,
    l2: &Bound,
    u2: &Bound,
) -> Result<bool> {
    Ok(
        (cmp_bounds(info, l1, l2)? >= 0 && cmp_bounds(info, l1, u2)? <= 0)
            || (cmp_bounds(info, l2, l1)? >= 0 && cmp_bounds(info, l2, u1)? <= 0),
    )
}

/// `range_bounds_contains` (multirangetypes.c).
pub fn bounds_contain(
    info: &RangeInfo,
    l1: &Bound,
    u1: &Bound,
    l2: &Bound,
    u2: &Bound,
) -> Result<bool> {
    Ok(cmp_bounds(info, l1, l2)? <= 0 && cmp_bounds(info, u1, u2)? >= 0)
}

pub fn range_overlaps(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<bool> {
    if r1.empty || r2.empty {
        return Ok(false);
    }
    bounds_overlap(info, &r1.lower, &r1.upper, &r2.lower, &r2.upper)
}

pub fn range_overleft(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<bool> {
    if r1.empty || r2.empty {
        return Ok(false);
    }
    Ok(cmp_bounds(info, &r1.upper, &r2.upper)? <= 0)
}

pub fn range_overright(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<bool> {
    if r1.empty || r2.empty {
        return Ok(false);
    }
    Ok(cmp_bounds(info, &r1.lower, &r2.lower)? >= 0)
}

fn flip(mut b: Bound, lower: bool) -> Bound {
    b.inclusive = !b.inclusive;
    b.lower = lower;
    b
}

/// `range_minus_internal`.
pub fn range_minus(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<Range> {
    if r1.empty || r2.empty {
        return Ok(r1.clone());
    }
    let cmp_l1l2 = cmp_bounds(info, &r1.lower, &r2.lower)?;
    let cmp_l1u2 = cmp_bounds(info, &r1.lower, &r2.upper)?;
    let cmp_u1l2 = cmp_bounds(info, &r1.upper, &r2.lower)?;
    let cmp_u1u2 = cmp_bounds(info, &r1.upper, &r2.upper)?;
    if cmp_l1l2 < 0 && cmp_u1u2 > 0 {
        return Err(error!(
            sqlstate::DATA_EXCEPTION,
            "result of range difference would not be contiguous"
        ));
    }
    if cmp_l1u2 > 0 || cmp_u1l2 < 0 {
        return Ok(r1.clone());
    }
    if cmp_l1l2 >= 0 && cmp_u1u2 <= 0 {
        return make_range(
            info,
            Bound::new(None, false, true),
            Bound::new(None, false, false),
            true,
        );
    }
    if cmp_l1l2 <= 0 && cmp_u1l2 >= 0 && cmp_u1u2 <= 0 {
        return make_range(info, r1.lower.clone(), flip(r2.lower.clone(), false), false);
    }
    if cmp_l1l2 >= 0 && cmp_u1u2 >= 0 && cmp_l1u2 <= 0 {
        return make_range(info, flip(r2.upper.clone(), true), r1.upper.clone(), false);
    }
    Err(error!(
        sqlstate::INTERNAL_ERROR,
        "unexpected case in range_minus"
    ))
}

/// `range_union_internal`.
pub fn range_union(info: &RangeInfo, r1: &Range, r2: &Range, strict: bool) -> Result<Range> {
    if r1.empty {
        return Ok(r2.clone());
    }
    if r2.empty {
        return Ok(r1.clone());
    }
    if strict && !range_overlaps(info, r1, r2)? && !range_adjacent(info, r1, r2)? {
        return Err(error!(
            sqlstate::DATA_EXCEPTION,
            "result of range union would not be contiguous"
        ));
    }
    let lo = if cmp_bounds(info, &r1.lower, &r2.lower)? < 0 {
        &r1.lower
    } else {
        &r2.lower
    };
    let up = if cmp_bounds(info, &r1.upper, &r2.upper)? > 0 {
        &r1.upper
    } else {
        &r2.upper
    };
    make_range(info, lo.clone(), up.clone(), false)
}

/// `range_intersect_internal`.
pub fn range_intersect(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<Range> {
    if r1.empty || r2.empty || !range_overlaps(info, r1, r2)? {
        return make_range(
            info,
            Bound::new(None, false, true),
            Bound::new(None, false, false),
            true,
        );
    }
    let lo = if cmp_bounds(info, &r1.lower, &r2.lower)? >= 0 {
        &r1.lower
    } else {
        &r2.lower
    };
    let up = if cmp_bounds(info, &r1.upper, &r2.upper)? <= 0 {
        &r1.upper
    } else {
        &r2.upper
    };
    make_range(info, lo.clone(), up.clone(), false)
}

/// `range_split_internal`: `r1` minus `r2` as two pieces, if `r2` is inside.
pub fn range_split(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<Option<(Range, Range)>> {
    if cmp_bounds(info, &r1.lower, &r2.lower)? < 0 && cmp_bounds(info, &r1.upper, &r2.upper)? > 0 {
        let a = make_range(info, r1.lower.clone(), flip(r2.lower.clone(), false), false)?;
        let b = make_range(info, flip(r2.upper.clone(), true), r1.upper.clone(), false)?;
        return Ok(Some((a, b)));
    }
    Ok(None)
}

/// `range_minus_multi_internal`: zero, one or two ranges.
pub fn range_minus_multi(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<Vec<Range>> {
    if r1.empty {
        return Ok(vec![]);
    } else if r2.empty {
        return Ok(vec![r1.clone()]);
    }
    let cmp_l1l2 = cmp_bounds(info, &r1.lower, &r2.lower)?;
    let cmp_l1u2 = cmp_bounds(info, &r1.lower, &r2.upper)?;
    let cmp_u1l2 = cmp_bounds(info, &r1.upper, &r2.lower)?;
    let cmp_u1u2 = cmp_bounds(info, &r1.upper, &r2.upper)?;
    if cmp_l1l2 < 0 && cmp_u1u2 > 0 {
        let a = make_range(info, r1.lower.clone(), flip(r2.lower.clone(), false), false)?;
        let b = make_range(info, flip(r2.upper.clone(), true), r1.upper.clone(), false)?;
        Ok(vec![a, b])
    } else if cmp_l1u2 > 0 || cmp_u1l2 < 0 {
        Ok(vec![r1.clone()])
    } else if cmp_l1l2 >= 0 && cmp_u1u2 <= 0 {
        Ok(vec![])
    } else if cmp_l1l2 <= 0 && cmp_u1l2 >= 0 && cmp_u1u2 <= 0 {
        Ok(vec![make_range(
            info,
            r1.lower.clone(),
            flip(r2.lower.clone(), false),
            false,
        )?])
    } else if cmp_l1l2 >= 0 && cmp_u1u2 >= 0 && cmp_l1u2 <= 0 {
        Ok(vec![make_range(
            info,
            flip(r2.upper.clone(), true),
            r1.upper.clone(),
            false,
        )?])
    } else {
        Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unexpected case in range_minus_multi"
        ))
    }
}

/// `range_cmp` (and `range_compare`).
pub fn range_cmp(info: &RangeInfo, r1: &Range, r2: &Range) -> Result<i32> {
    Ok(if r1.empty && r2.empty {
        0
    } else if r1.empty {
        -1
    } else if r2.empty {
        1
    } else {
        match cmp_bounds(info, &r1.lower, &r2.lower)? {
            0 => cmp_bounds(info, &r1.upper, &r2.upper)?,
            c => c,
        }
    })
}

/// `hash_range`.
pub fn hash_range(info: &RangeInfo, r: &Range) -> Result<u32> {
    let Some(h) = info.hash else {
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "could not identify a hash function for type %s", info.elem.typ
        ));
    };
    let flags = r.flags();
    let lh = if has_lbound(flags) {
        h(&r.lower.val)?
    } else {
        0
    };
    let uh = if has_ubound(flags) {
        h(&r.upper.val)?
    } else {
        0
    };
    let mut result = hashfn::hash_bytes(&(flags as u32).to_le_bytes());
    result ^= lh;
    result = result.rotate_left(1);
    result ^= uh;
    Ok(result)
}

/// `hash_range_extended`, given the subtype's extended hash `h`.
pub fn hash_range_extended(r: &Range, seed: i64, h: &dyn Fn(&Datum) -> Result<u64>) -> Result<u64> {
    let flags = r.flags();
    let lh = if has_lbound(flags) {
        h(&r.lower.val)?
    } else {
        0
    };
    let uh = if has_ubound(flags) {
        h(&r.upper.val)?
    } else {
        0
    };
    let mut result = hashfn::hash_bytes_extended(&(flags as u32).to_le_bytes(), seed as u64);
    result ^= lh;
    // ROTATE_HIGH_AND_LOW_32BITS
    result = ((result << 1) & 0xfffffffe_fffffffe) | ((result >> 31) & 0x00000001_00000001);
    result ^= uh;
    Ok(result)
}

// --- catalog-free support for the built-in range types ------------------------

/// The built-in range types: range OID, subtype, multirange OID.
const BUILTIN_RANGES: [(Oid, Oid, Oid); 6] = [
    (3904, 23, 4451),
    (3906, 1700, 4532),
    (3908, 1114, 4533),
    (3910, 1184, 4534),
    (3912, 1082, 4535),
    (3926, 20, 4536),
];

/// Run `f` with the [`RangeInfo`] of built-in range type `typ` (or the
/// built-in multirange type's range), which needs no catalog.
fn with_builtin<R>(typ: Oid, f: impl FnOnce(&RangeInfo, Oid) -> Result<R>) -> Result<R> {
    let (rng, sub, multi) = *BUILTIN_RANGES
        .iter()
        .find(|r| r.0 == typ || r.2 == typ)
        .ok_or_else(|| {
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "this operation on user-defined range types is not supported yet"
            )
        })?;
    let ops = crate::array::elem_ops(sub).ok_or_else(|| {
        error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "this operation on range types of this subtype is not supported yet"
        )
    })?;
    let cmp = |a: &Datum, b: &Datum| (ops.cmp)(&[a.clone(), b.clone()]).map(|d| d.as_i32());
    let hash = |d: &Datum| {
        let h = ops.hash.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_FUNCTION,
                "could not identify a hash function for type %u", sub
            )
        })?;
        h(std::slice::from_ref(d)).map(|d| d.as_i32() as u32)
    };
    let info = RangeInfo {
        typid: rng,
        elem: ops.elem,
        storage: match ops.elem.len {
            -1 => b'x',
            _ => b'p',
        },
        cmp: &cmp,
        canonical: match rng {
            3904 => Canonical::Int4,
            3926 => Canonical::Int8,
            3912 => Canonical::Date,
            _ => Canonical::None,
        },
        hash: Some(&hash),
    };
    f(&info, multi)
}

/// `range_agg` / `multirange_agg` over the built-in range types: the
/// multirange of `inputs` (ranges, or multiranges when `from_multi`; an
/// empty multirange counts as one empty range), `None` if there are none.
pub fn builtin_range_agg(typ: Oid, from_multi: bool, inputs: &[Datum]) -> Result<Option<Datum>> {
    use crate::multirange as mr;
    if inputs.is_empty() {
        return Ok(None);
    }
    with_builtin(typ, |i, multi| {
        let mut all = Vec::new();
        for d in inputs {
            if from_multi {
                let m = mr::decode(d.as_bytes(), i)?;
                if m.is_empty() {
                    all.push(Range::empty());
                }
                all.extend(m);
            } else {
                all.push(Range::decode(d.as_bytes(), i)?);
            }
        }
        mr::make_multirange(multi, i, all).map(Some)
    })
}

/// The comparison, equality and hash functions of range, multirange and
/// enum types as plain built-ins, for sort keys, hashing and the like,
/// which call functions without a catalog. Ranges: the built-in types only.
/// Enums compare by OID, which is right for labels made by CREATE TYPE and
/// appended by ALTER TYPE ... ADD VALUE (even OIDs, see pg_enum.c).
// ponytail: user-defined range types, and enum labels added BEFORE/AFTER
// (odd OIDs), need a context-carrying function type in the executor.
pub fn sort_builtin(prosrc: &str) -> Option<crate::Builtin> {
    use crate::multirange as mr;
    macro_rules! b {
        ($($n:literal => $e:expr),* $(,)?) => {
            match prosrc { $($n => Some($e as crate::Builtin),)* _ => None }
        };
    }
    fn rng(a: &[Datum], f: impl Fn(&RangeInfo, &Range, &Range) -> Result<Datum>) -> Result<Datum> {
        with_builtin(range_typid(a[0].as_bytes()), |i, _| {
            f(
                i,
                &Range::decode(a[0].as_bytes(), i)?,
                &Range::decode(a[1].as_bytes(), i)?,
            )
        })
    }
    fn mrg(
        a: &[Datum],
        f: impl Fn(&RangeInfo, &[Range], &[Range]) -> Result<Datum>,
    ) -> Result<Datum> {
        with_builtin(mr::multirange_typid(a[0].as_bytes()), |i, _| {
            f(
                i,
                &mr::decode(a[0].as_bytes(), i)?,
                &mr::decode(a[1].as_bytes(), i)?,
            )
        })
    }
    b! {
        "range_cmp" => |a: &[Datum]| rng(a, |i, x, y| Ok(Datum::from_i32(range_cmp(i, x, y)?))),
        "range_intersect_agg_transfn" => |a: &[Datum]| {
            with_builtin(range_typid(a[0].as_bytes()), |i, _| {
                let r = range_intersect(i, &Range::decode(a[0].as_bytes(), i)?, &Range::decode(a[1].as_bytes(), i)?)?;
                Ok(r.encode(i))
            })
        },
        "multirange_intersect_agg_transfn" => |a: &[Datum]| {
            with_builtin(mr::multirange_typid(a[0].as_bytes()), |i, multi| {
                let r = mr::mr_intersect(i, &mr::decode(a[0].as_bytes(), i)?, &mr::decode(a[1].as_bytes(), i)?)?;
                mr::make_multirange(multi, i, r)
            })
        },
        "range_eq" => |a: &[Datum]| rng(a, |i, x, y| Ok(Datum::from_bool(range_eq(i, x, y)?))),
        "range_ne" => |a: &[Datum]| rng(a, |i, x, y| Ok(Datum::from_bool(!range_eq(i, x, y)?))),
        "range_lt" => |a: &[Datum]| rng(a, |i, x, y| Ok(Datum::from_bool(range_cmp(i, x, y)? < 0))),
        "range_le" => |a: &[Datum]| rng(a, |i, x, y| Ok(Datum::from_bool(range_cmp(i, x, y)? <= 0))),
        "range_ge" => |a: &[Datum]| rng(a, |i, x, y| Ok(Datum::from_bool(range_cmp(i, x, y)? >= 0))),
        "range_gt" => |a: &[Datum]| rng(a, |i, x, y| Ok(Datum::from_bool(range_cmp(i, x, y)? > 0))),
        "hash_range" => |a: &[Datum]| with_builtin(range_typid(a[0].as_bytes()), |i, _| {
            Ok(Datum::from_i32(hash_range(i, &Range::decode(a[0].as_bytes(), i)?)? as i32))
        }),
        "multirange_cmp" => |a: &[Datum]| mrg(a, |i, x, y| Ok(Datum::from_i32(mr::multirange_cmp(i, x, y)?))),
        "multirange_eq" => |a: &[Datum]| mrg(a, |i, x, y| Ok(Datum::from_bool(mr::multirange_eq(i, x, y)?))),
        "multirange_ne" => |a: &[Datum]| mrg(a, |i, x, y| Ok(Datum::from_bool(!mr::multirange_eq(i, x, y)?))),
        "multirange_lt" => |a: &[Datum]| mrg(a, |i, x, y| Ok(Datum::from_bool(mr::multirange_cmp(i, x, y)? < 0))),
        "multirange_le" => |a: &[Datum]| mrg(a, |i, x, y| Ok(Datum::from_bool(mr::multirange_cmp(i, x, y)? <= 0))),
        "multirange_ge" => |a: &[Datum]| mrg(a, |i, x, y| Ok(Datum::from_bool(mr::multirange_cmp(i, x, y)? >= 0))),
        "multirange_gt" => |a: &[Datum]| mrg(a, |i, x, y| Ok(Datum::from_bool(mr::multirange_cmp(i, x, y)? > 0))),
        "hash_multirange" => |a: &[Datum]| with_builtin(mr::multirange_typid(a[0].as_bytes()), |i, _| {
            Ok(Datum::from_i32(mr::hash_multirange(i, &mr::decode(a[0].as_bytes(), i)?)? as i32))
        }),
        "enum_eq" => |a: &[Datum]| Ok(Datum::from_bool(a[0].as_oid() == a[1].as_oid())),
        "enum_ne" => |a: &[Datum]| Ok(Datum::from_bool(a[0].as_oid() != a[1].as_oid())),
        "enum_lt" => |a: &[Datum]| Ok(Datum::from_bool(a[0].as_oid() < a[1].as_oid())),
        "enum_le" => |a: &[Datum]| Ok(Datum::from_bool(a[0].as_oid() <= a[1].as_oid())),
        "enum_ge" => |a: &[Datum]| Ok(Datum::from_bool(a[0].as_oid() >= a[1].as_oid())),
        "enum_gt" => |a: &[Datum]| Ok(Datum::from_bool(a[0].as_oid() > a[1].as_oid())),
        "enum_smaller" => |a: &[Datum]| Ok(if a[0].as_oid() <= a[1].as_oid() { a[0].clone() } else { a[1].clone() }),
        "enum_larger" => |a: &[Datum]| Ok(if a[0].as_oid() >= a[1].as_oid() { a[0].clone() } else { a[1].clone() }),
        "enum_cmp" => |a: &[Datum]| Ok(Datum::from_i32(a[0].as_oid().cmp(&a[1].as_oid()) as i32)),
        "hashenum" => |a: &[Datum]| {
            Ok(Datum::from_i32(hashfn::hash_bytes(&a[0].as_oid().to_le_bytes()) as i32))
        },
    }
}
