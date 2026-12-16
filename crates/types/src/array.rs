//! Arrays: src/backend/utils/adt/arrayfuncs.c, array_userfuncs.c,
//! arrayutils.c and arraysubs.c, over the on-disk layout of
//! src/include/utils/array.h.
//!
//! # Layout
//!
//! An array datum is a varlena; as a [`Datum::ByRef`] it is the bytes after
//! the 4-byte varlena header: `ndim`, `dataoffset` (0 = no NULL bitmap),
//! `elemtype`, `dims[ndim]`, `lbounds[ndim]`, the NULL bitmap (bit set =
//! not NULL), then the elements from `ARR_DATA_OFFSET`, each aligned to
//! the element's `typalign`. Offsets count from the varlena header, which
//! stock always has at 4 bytes when it reads an array (`DatumGetArrayTypeP`
//! detoasts short headers away), so alignment is computed as if it were
//! there. Varlena elements keep a 4-byte header. An empty array has
//! `ndim = 0` and nothing after `elemtype`.
//!
//! # Working with arrays
//!
//! [`Array::decode`] unpacks a datum into dims, lower bounds and elements
//! (`deconstruct_array`); [`Array::encode`] packs one (`construct_md_array`).
//! Both need the element's storage properties ([`Elem`], from its
//! `pg_type` row). Text and binary I/O ([`array_in`], [`array_out`],
//! [`array_recv`], [`array_send`]) call the element type's own I/O through a
//! closure the caller passes in.
//!
//! The comparison built-ins (`array_eq`, `btarraycmp`, `hash_array`,
//! `arraycontains`, ...) are plain [`crate::Builtin`]s and find the
//! element's storage and comparison function by the array's `elemtype` in
//! a table of the built-in types ([`elem_ops`]).

use crate::{Builtin, Datum, Oid, Result, getarray, getbytes, is_space, typoid};
use errors::{PgError, args, error, sqlstate};
use std::cmp::Ordering;

/// `MAXDIM`.
pub const MAXDIM: usize = 6;
/// `MaxAllocSize`.
pub(crate) const MAX_ALLOC_SIZE: usize = 0x3fff_ffff;
/// mcxt.c `palloc` of `size` bytes: the request size check.
pub fn palloc_check(size: usize) -> Result<()> {
    if size > MAX_ALLOC_SIZE {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "invalid memory alloc request size %zu", size as i64
        ));
    }
    Ok(())
}

/// stringinfo.c `enlargeStringInfo`: room for `needed` more bytes in a
/// buffer holding `len`.
pub fn enlarge_string_info(len: usize, needed: usize) -> Result<()> {
    if needed >= MAX_ALLOC_SIZE.saturating_sub(len) {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "string buffer exceeds maximum allowed length (%zu bytes)", MAX_ALLOC_SIZE as i64
        )
        .detail(
            "Cannot enlarge string buffer containing %d bytes by %d more bytes.",
            args![len as i32, needed as i32],
        ));
    }
    Ok(())
}

/// `MaxArraySize` (`MaxAllocSize / sizeof(Datum)`).
pub const MAX_ARRAY_SIZE: usize = MAX_ALLOC_SIZE / 8;
/// The varlena header the header offsets count.
const HDR: usize = 4;

/// An element type's storage properties (`typlen`, `typbyval`,
/// `typalign`, `typdelim`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Elem {
    pub typ: Oid,
    pub len: i16,
    pub byval: bool,
    pub align: u8,
    pub delim: u8,
}

impl Elem {
    fn alignby(&self) -> usize {
        match self.align {
            b's' => 2,
            b'i' => 4,
            b'd' => 8,
            _ => 1,
        }
    }
}

/// An unpacked array: `dims`/`lbounds` have one entry per dimension (none
/// for an empty array), `items` are row-major.
#[derive(Clone, Debug, PartialEq)]
pub struct Array {
    pub elemtype: Oid,
    pub dims: Vec<i32>,
    pub lbounds: Vec<i32>,
    pub items: Vec<Option<Datum>>,
}

fn corrupt() -> PgError {
    error!(sqlstate::DATA_CORRUPTED, "invalid array value")
}

fn too_big() -> PgError {
    error!(
        sqlstate::PROGRAM_LIMIT_EXCEEDED,
        "array size exceeds the maximum allowed (%zu)", MAX_ARRAY_SIZE
    )
}

/// `ArrayGetNItems`.
pub fn get_nitems(dims: &[i32]) -> Result<usize> {
    if dims.is_empty() {
        return Ok(0);
    }
    let limit = || {
        error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "array size exceeds the maximum allowed (%d)", MAX_ARRAY_SIZE as i64
        )
    };
    let mut n: i32 = 1;
    for &d in dims {
        if d < 0 {
            return Err(limit());
        }
        n = n.checked_mul(d).ok_or_else(limit)?;
    }
    if n as usize > MAX_ARRAY_SIZE {
        return Err(limit());
    }
    Ok(n as usize)
}

/// `ArrayCheckBounds`.
pub fn check_bounds(dims: &[i32], lbs: &[i32]) -> Result<()> {
    for (d, l) in dims.iter().zip(lbs) {
        if d.checked_add(*l).is_none() {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "array lower bound is too large: %d", *l
            ));
        }
    }
    Ok(())
}

fn word(b: &[u8], off: usize) -> Result<i32> {
    b.get(off..off + 4)
        .map(|w| i32::from_le_bytes(w.try_into().unwrap()))
        .ok_or_else(corrupt)
}

/// `ARR_NDIM`.
pub fn ndim(b: &[u8]) -> usize {
    word(b, 0).map_or(0, |n| n.clamp(0, MAXDIM as i32) as usize)
}

/// `ARR_ELEMTYPE`.
pub fn elemtype(b: &[u8]) -> Oid {
    word(b, 8).map_or(0, |w| w as Oid)
}

/// `ARR_DIMS` and `ARR_LBOUND`.
pub fn bounds(b: &[u8]) -> (Vec<i32>, Vec<i32>) {
    let n = ndim(b);
    let w = |i: usize| word(b, 12 + 4 * i).unwrap_or(0);
    ((0..n).map(w).collect(), (n..2 * n).map(w).collect())
}

/// `ARR_HASNULL`: has a NULL bitmap.
pub fn has_null_bitmap(b: &[u8]) -> bool {
    word(b, 4).is_ok_and(|w| w != 0)
}

fn maxalign(n: usize) -> usize {
    n.next_multiple_of(8)
}

/// `ARR_OVERHEAD_NONULLS`.
fn overhead_nonulls(ndim: usize) -> usize {
    maxalign(16 + 8 * ndim)
}

/// `ARR_OVERHEAD_WITHNULLS`.
fn overhead_withnulls(ndim: usize, nitems: usize) -> usize {
    maxalign(16 + 8 * ndim + nitems.div_ceil(8))
}

impl Array {
    /// `construct_empty_array`.
    pub fn empty(elemtype: Oid) -> Array {
        Array {
            elemtype,
            dims: Vec::new(),
            lbounds: Vec::new(),
            items: Vec::new(),
        }
    }

    /// A one-dimensional array with lower bound 1 (empty if no items).
    pub fn from_items(elemtype: Oid, items: Vec<Option<Datum>>) -> Array {
        if items.is_empty() {
            return Array::empty(elemtype);
        }
        Array {
            elemtype,
            dims: vec![items.len() as i32],
            lbounds: vec![1],
            items,
        }
    }

    pub fn ndim(&self) -> usize {
        self.dims.len()
    }

    /// `deconstruct_array`, keeping the shape.
    pub fn decode(b: &[u8], e: &Elem) -> Result<Array> {
        let n = word(b, 0)?;
        if !(0..=MAXDIM as i32).contains(&n) {
            return Err(corrupt());
        }
        let n = n as usize;
        let dataoffset = word(b, 4)? as usize;
        let elemtype = word(b, 8)? as Oid;
        let (dims, lbounds) = bounds(b);
        if dims.len() != n || lbounds.len() != n {
            return Err(corrupt());
        }
        let nitems = get_nitems(&dims)?;
        let bitmap = 16 + 8 * n;
        let mut off = if dataoffset != 0 {
            dataoffset
        } else {
            overhead_nonulls(n)
        };
        let a = e.alignby();
        let mut items = Vec::with_capacity(nitems.min(b.len()));
        for i in 0..nitems {
            if dataoffset != 0
                && b.get(bitmap - HDR + i / 8).ok_or_else(corrupt)? & (1 << (i % 8)) == 0
            {
                items.push(None);
                continue;
            }
            off = off.next_multiple_of(a);
            let rest = b.get(off - HDR..).ok_or_else(corrupt)?;
            let (d, size) = match e.len {
                1 | 2 | 4 | 8 if e.byval => {
                    let len = e.len as usize;
                    let mut w = [0u8; 8];
                    w[..len].copy_from_slice(rest.get(..len).ok_or_else(corrupt)?);
                    (Datum::ByVal(u64::from_le_bytes(w)), len)
                }
                -1 => {
                    let (p, size) = crate::varlena::decode(rest)?;
                    (Datum::from_slice(&p), size)
                }
                -2 => {
                    let z = rest.iter().position(|&c| c == 0).ok_or_else(corrupt)?;
                    (Datum::from_slice(&rest[..z]), z + 1)
                }
                l if l > 0 => {
                    let l = l as usize;
                    (Datum::from_slice(rest.get(..l).ok_or_else(corrupt)?), l)
                }
                _ => return Err(corrupt()),
            };
            off += size;
            items.push(Some(d));
        }
        Ok(Array {
            elemtype,
            dims,
            lbounds,
            items,
        })
    }

    /// `construct_md_array`: the datum. An array with no items is the
    /// empty array.
    pub fn encode(&self, e: &Elem) -> Datum {
        let ndim = if self.items.is_empty() {
            0
        } else {
            self.dims.len()
        };
        let hasnulls = self.items.iter().any(Option::is_none);
        let dataoffset = if hasnulls {
            overhead_withnulls(ndim, self.items.len())
        } else {
            0
        };
        let start = if ndim == 0 {
            16
        } else if hasnulls {
            dataoffset
        } else {
            overhead_nonulls(ndim)
        };
        let mut v = vec![0u8; start - HDR];
        v[0..4].copy_from_slice(&(ndim as i32).to_le_bytes());
        v[4..8].copy_from_slice(&(dataoffset as i32).to_le_bytes());
        v[8..12].copy_from_slice(&self.elemtype.to_le_bytes());
        if ndim == 0 {
            return Datum::from_bytes(v);
        }
        for (i, (d, l)) in self.dims.iter().zip(&self.lbounds).enumerate() {
            v[12 + 4 * i..16 + 4 * i].copy_from_slice(&d.to_le_bytes());
            let o = 12 + 4 * (ndim + i);
            v[o..o + 4].copy_from_slice(&l.to_le_bytes());
        }
        if hasnulls {
            let bitmap = 16 + 8 * ndim - HDR;
            for (i, it) in self.items.iter().enumerate() {
                if it.is_some() {
                    v[bitmap + i / 8] |= 1 << (i % 8);
                }
            }
        }
        let a = e.alignby();
        for it in self.items.iter().flatten() {
            put_elem(&mut v, it, e);
            v.resize((v.len() + HDR).next_multiple_of(a) - HDR, 0);
        }
        Datum::from_bytes(v)
    }

    /// Check the shape against the item count and bounds, then encode.
    pub fn build(&self, e: &Elem) -> Result<Datum> {
        if self.items.len() != get_nitems(&self.dims)? {
            return Err(corrupt());
        }
        check_bounds(&self.dims, &self.lbounds)?;
        // construct_md_array: the data must fit a palloc
        let mut bytes = overhead_withnulls(self.dims.len(), self.items.len());
        for d in self.items.iter().flatten() {
            bytes += match e.len {
                -1 | -2 => d.as_bytes().len() + 4,
                l => l as usize,
            };
            if bytes > MAX_ALLOC_SIZE {
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "array size exceeds the maximum allowed (%zu)", MAX_ALLOC_SIZE as i64
                ));
            }
        }
        Ok(self.encode(e))
    }
}

/// `ArrayCastAndSet`: an element's stored bytes.
fn put_elem(v: &mut Vec<u8>, d: &Datum, e: &Elem) {
    match (e.len, d) {
        (-1, _) => crate::varlena::write_4b(v, d.as_bytes()),
        (-2, _) => {
            v.extend_from_slice(d.as_bytes());
            v.push(0);
        }
        (l, Datum::ByVal(w)) => v.extend_from_slice(&w.to_le_bytes()[..l as usize]),
        (_, d) => v.extend_from_slice(d.as_bytes()),
    }
}

// --- text I/O -------------------------------------------------------------

fn malformed(s: &str) -> PgError {
    error!(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        "malformed array literal: \"%s\"", s
    )
}

fn unexpected(s: &str, c: u8) -> PgError {
    malformed(s).detail(
        "Unexpected \"%c\" character.",
        args![(c as char).to_string()],
    )
}

fn detail(s: &str, d: &'static str) -> PgError {
    malformed(s).detail(d, vec![])
}

/// `ReadDimensionInt`: an optionally signed integer (`strtol`), `None` if
/// there are no digits.
fn read_dim_int(b: &[u8], p: &mut usize) -> Result<Option<i32>> {
    let start = *p;
    let mut i = *p;
    if i < b.len() && matches!(b[i], b'+' | b'-') {
        i += 1;
    }
    let digits = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    if i == digits {
        // strtol consumes nothing; a lone sign is no number either.
        return Ok(None);
    }
    let v: i64 = std::str::from_utf8(&b[start..i])
        .unwrap()
        .parse()
        .unwrap_or(i64::MAX);
    if v > i32::MAX as i64 || v < i32::MIN as i64 {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "array bound is out of integer range"
        ));
    }
    *p = i;
    Ok(Some(v as i32))
}

/// `ReadArrayDimensions`: the `[m:n]` items, if any.
fn read_dims(s: &str, b: &[u8], p: &mut usize) -> Result<(Vec<i32>, Vec<i32>)> {
    let (mut dims, mut lbs) = (Vec::new(), Vec::new());
    loop {
        while *p < b.len() && is_space(b[*p]) {
            *p += 1;
        }
        if b.get(*p) != Some(&b'[') {
            break;
        }
        *p += 1;
        if dims.len() >= MAXDIM {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "number of array dimensions exceeds the maximum allowed (%d)", MAXDIM as i32
            ));
        }
        let Some(i) = read_dim_int(b, p)? else {
            return Err(detail(
                s,
                "\"[\" must introduce explicitly-specified array dimensions.",
            ));
        };
        let (lb, ub) = if b.get(*p) == Some(&b':') {
            *p += 1;
            match read_dim_int(b, p)? {
                Some(ub) => (i, ub),
                None => return Err(detail(s, "Missing array dimension value.")),
            }
        } else {
            (1, i)
        };
        if b.get(*p) != Some(&b']') {
            return Err(malformed(s).detail("Missing \"%s\" after array dimensions.", args!["]"]));
        }
        *p += 1;
        if ub < lb {
            return Err(error!(
                sqlstate::ARRAY_SUBSCRIPT_ERROR,
                "upper bound cannot be less than lower bound"
            ));
        }
        if ub == i32::MAX {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "array upper bound is too large: %d", ub
            ));
        }
        let n = ub
            .checked_sub(lb)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(too_big)?;
        dims.push(n);
        lbs.push(lb);
    }
    Ok((dims, lbs))
}

enum Token {
    LevelStart,
    LevelEnd,
    Delim,
    Elem(String),
    Null,
}

/// `ReadArrayToken`.
fn read_token(s: &str, b: &[u8], p: &mut usize, delim: u8) -> Result<Token> {
    let end = || detail(s, "Unexpected end of input.");
    loop {
        match b.get(*p) {
            None => return Err(end()),
            Some(b'{') => {
                *p += 1;
                return Ok(Token::LevelStart);
            }
            Some(b'}') => {
                *p += 1;
                return Ok(Token::LevelEnd);
            }
            Some(&c) if c == delim => {
                *p += 1;
                return Ok(Token::Delim);
            }
            Some(&c) if is_space(c) => *p += 1,
            Some(_) => break,
        }
    }
    let mut out: Vec<u8> = Vec::new();
    let text = |v: Vec<u8>| {
        String::from_utf8(v).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into())
    };
    if b[*p] == b'"' {
        *p += 1;
        loop {
            match b.get(*p) {
                None => return Err(end()),
                Some(b'\\') => {
                    *p += 1;
                    out.push(*b.get(*p).ok_or_else(end)?);
                    *p += 1;
                }
                Some(b'"') => {
                    *p += 1;
                    while let Some(&c) = b.get(*p) {
                        if c == delim || c == b'}' || c == b'{' {
                            return Ok(Token::Elem(text(out)));
                        }
                        if !is_space(c) {
                            return Err(detail(s, "Incorrectly quoted array element."));
                        }
                        *p += 1;
                    }
                    return Err(end());
                }
                Some(&c) => {
                    out.push(c);
                    *p += 1;
                }
            }
        }
    }
    // Unquoted: trailing whitespace is dropped, escapes count as text.
    let mut keep = 0;
    let mut escapes = false;
    loop {
        match b.get(*p) {
            None => return Err(end()),
            Some(b'{') => return Err(unexpected(s, b'{')),
            Some(b'"') => return Err(detail(s, "Incorrectly quoted array element.")),
            Some(b'\\') => {
                *p += 1;
                out.push(*b.get(*p).ok_or_else(end)?);
                *p += 1;
                keep = out.len();
                escapes = true;
            }
            Some(&c) if c == delim || c == b'}' => {
                out.truncate(keep);
                // ponytail: the array_nulls GUC is taken as on.
                if !escapes && out.eq_ignore_ascii_case(b"NULL") {
                    return Ok(Token::Null);
                }
                return Ok(Token::Elem(text(out)));
            }
            Some(&c) => {
                out.push(c);
                if !is_space(c) {
                    keep = out.len();
                }
                *p += 1;
            }
        }
    }
}

/// `array_in`: `input` is the element type's input function (with the
/// column's typmod applied by the caller).
pub fn array_in(s: &str, e: &Elem, input: &mut dyn FnMut(&str) -> Result<Datum>) -> Result<Datum> {
    let b = s.as_bytes();
    let mut p = 0;
    let (mut dims, lbs) = read_dims(s, b, &mut p)?;
    let specified = !dims.is_empty();
    if !specified {
        if b.get(p) != Some(&b'{') {
            return Err(detail(
                s,
                "Array value must start with \"{\" or dimension information.",
            ));
        }
    } else {
        if b.get(p) != Some(&b'=') {
            return Err(malformed(s).detail("Missing \"%s\" after array dimensions.", args!["="]));
        }
        p += 1;
        while p < b.len() && is_space(b[p]) {
            p += 1;
        }
        if b.get(p) != Some(&b'{') {
            return Err(detail(s, "Array contents must start with \"{\"."));
        }
    }
    // ReadArrayStr
    let mut ndim = dims.len();
    let mut known: Vec<i32> = dims.clone();
    known.resize(MAXDIM, -1);
    let mut nelems = [0i32; MAXDIM];
    let mut level = 0usize;
    let mut frozen = specified;
    let mut expect_delim = false;
    let mut items: Vec<Option<Datum>> = Vec::new();
    let dim_error = || {
        if specified {
            detail(s, "Specified array dimensions do not match array contents.")
        } else {
            detail(
                s,
                "Multidimensional arrays must have sub-arrays with matching dimensions.",
            )
        }
    };
    loop {
        match read_token(s, b, &mut p, e.delim)? {
            Token::LevelStart => {
                if expect_delim {
                    return Err(unexpected(s, b'{'));
                }
                if level >= MAXDIM {
                    return Err(error!(
                        sqlstate::PROGRAM_LIMIT_EXCEEDED,
                        "number of array dimensions exceeds the maximum allowed (%d)",
                        MAXDIM as i32
                    ));
                }
                nelems[level] = 0;
                level += 1;
                if level > ndim {
                    if frozen {
                        return Err(dim_error());
                    }
                    ndim = level;
                }
            }
            Token::LevelEnd => {
                if nelems[level - 1] > 0 && !expect_delim {
                    return Err(unexpected(s, b'}'));
                }
                level -= 1;
                if level > 0 {
                    nelems[level - 1] += 1;
                }
                if known[level] < 0 {
                    known[level] = nelems[level];
                } else if nelems[level] != known[level] {
                    return Err(dim_error());
                }
                expect_delim = true;
                if level == 0 {
                    break;
                }
            }
            Token::Delim => {
                if !expect_delim {
                    return Err(unexpected(s, e.delim));
                }
                expect_delim = false;
            }
            t @ (Token::Elem(_) | Token::Null) => {
                if expect_delim {
                    return Err(detail(s, "Unexpected array element."));
                }
                if items.len() >= MAX_ARRAY_SIZE {
                    return Err(too_big());
                }
                items.push(match t {
                    Token::Elem(v) => Some(input(&v)?),
                    _ => None,
                });
                frozen = true;
                if level != ndim {
                    return Err(dim_error());
                }
                nelems[level - 1] += 1;
                expect_delim = true;
            }
        }
    }
    if b[p..].iter().any(|&c| !is_space(c)) {
        return Err(detail(s, "Junk after closing right brace."));
    }
    if items.is_empty() {
        return Ok(Array::empty(e.typ).encode(e));
    }
    if !specified {
        dims = known[..ndim].to_vec();
    }
    let lbounds = if specified { lbs } else { vec![1; ndim] };
    Ok(Array {
        elemtype: e.typ,
        dims,
        lbounds,
        items,
    }
    .encode(e))
}

/// `array_out`: `output` is the element type's output function.
pub fn array_out(
    b: &[u8],
    e: &Elem,
    output: &mut dyn FnMut(&Datum) -> Result<String>,
) -> Result<String> {
    let a = Array::decode(b, e)?;
    if a.items.is_empty() {
        return Ok("{}".into());
    }
    let delim = e.delim as char;
    let mut strs = Vec::with_capacity(a.items.len());
    for it in &a.items {
        strs.push(match it {
            None => "NULL".to_string(),
            Some(v) => {
                let s = output(v)?;
                let needs = s.is_empty()
                    || s.eq_ignore_ascii_case("NULL")
                    || s.bytes().any(|c| {
                        matches!(c, b'"' | b'\\' | b'{' | b'}') || c == e.delim || is_space(c)
                    });
                if needs {
                    let mut q = String::with_capacity(s.len() + 2);
                    q.push('"');
                    for c in s.chars() {
                        if c == '"' || c == '\\' {
                            q.push('\\');
                        }
                        q.push(c);
                    }
                    q.push('"');
                    q
                } else {
                    s
                }
            }
        });
    }
    let mut out = String::new();
    if a.lbounds.iter().any(|&l| l != 1) {
        for (d, l) in a.dims.iter().zip(&a.lbounds) {
            out.push_str(&format!("[{}:{}]", l, *l as i64 + *d as i64 - 1));
        }
        out.push('=');
    }
    fn emit(out: &mut String, dims: &[i32], strs: &mut std::vec::IntoIter<String>, delim: char) {
        out.push('{');
        for i in 0..dims[0] {
            if i > 0 {
                out.push(delim);
            }
            if dims.len() == 1 {
                out.push_str(&strs.next().unwrap_or_default());
            } else {
                emit(out, &dims[1..], strs, delim);
            }
        }
        out.push('}');
    }
    emit(&mut out, &a.dims, &mut strs.into_iter(), delim);
    Ok(out)
}

// --- binary I/O -----------------------------------------------------------

/// `array_recv`. `e.typ` is the expected element type; `type_name` formats
/// a type for the mismatch error.
pub fn array_recv(
    buf: &mut &[u8],
    e: &Elem,
    recv: &mut dyn FnMut(&mut &[u8]) -> Result<Datum>,
    type_name: &dyn Fn(Oid) -> String,
) -> Result<Datum> {
    let int = |buf: &mut &[u8]| -> Result<i32> { Ok(i32::from_be_bytes(getarray(buf)?)) };
    let ndim = int(buf)?;
    if ndim < 0 {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid number of dimensions: %d", ndim
        ));
    }
    if ndim > MAXDIM as i32 {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "number of array dimensions (%d) exceeds the maximum allowed (%d)", ndim, MAXDIM as i32
        ));
    }
    let flags = int(buf)?;
    if flags != 0 && flags != 1 {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid array flags"
        ));
    }
    let elemtype = int(buf)? as Oid;
    // FirstGenbkiObjectId: only built-in OIDs are stable enough to check.
    if elemtype != e.typ && elemtype < 10000 && e.typ < 10000 {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "binary data has array element type %u (%s) instead of expected %u (%s)",
            elemtype,
            type_name(elemtype),
            e.typ,
            type_name(e.typ)
        ));
    }
    let (mut dims, mut lbs) = (Vec::new(), Vec::new());
    for _ in 0..ndim {
        dims.push(int(buf)?);
        lbs.push(int(buf)?);
    }
    let nitems = get_nitems(&dims)?;
    check_bounds(&dims, &lbs)?;
    if nitems == 0 {
        return Ok(Array::empty(e.typ).encode(e));
    }
    let mut items = Vec::with_capacity(nitems);
    for i in 0..nitems {
        let len = int(buf)?;
        if len < -1 || len as i64 > buf.len() as i64 {
            return Err(error!(
                sqlstate::INVALID_BINARY_REPRESENTATION,
                "insufficient data left in message"
            ));
        }
        if len == -1 {
            items.push(None);
            continue;
        }
        let mut elem = getbytes(buf, len as usize)?;
        items.push(Some(recv(&mut elem)?));
        if !elem.is_empty() {
            return Err(error!(
                sqlstate::INVALID_BINARY_REPRESENTATION,
                "improper binary format in array element %d",
                i as i32 + 1
            ));
        }
    }
    Ok(Array {
        elemtype: e.typ,
        dims,
        lbounds: lbs,
        items,
    }
    .encode(e))
}

/// `array_send`: `send` is the element type's send function.
pub fn array_send(
    b: &[u8],
    e: &Elem,
    send: &mut dyn FnMut(&Datum) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let a = Array::decode(b, e)?;
    let mut out = Vec::new();
    let put = |out: &mut Vec<u8>, v: i32| out.extend(v.to_be_bytes());
    put(&mut out, a.ndim() as i32);
    put(&mut out, has_null_bitmap(b) as i32);
    put(&mut out, a.elemtype as i32);
    for (d, l) in a.dims.iter().zip(&a.lbounds) {
        put(&mut out, *d);
        put(&mut out, *l);
    }
    for it in &a.items {
        match it {
            None => put(&mut out, -1),
            Some(v) => {
                let bytes = send(v)?;
                put(&mut out, bytes.len() as i32);
                out.extend(bytes);
            }
        }
    }
    Ok(out)
}

// --- element operations for the built-in types ----------------------------

/// What the comparison built-ins need of a built-in element type: its
/// storage, btree comparison and hash function.
#[derive(Clone, Copy)]
pub struct ElemOps {
    pub elem: Elem,
    pub cmp: Builtin,
    pub hash: Option<Builtin>,
}

/// The [`ElemOps`] of a built-in type (the typcache lookups of
/// `array_eq`/`array_cmp`/`hash_array`), `None` for others.
// ponytail: built-in types only; user types (enums, composites, domains)
// need the catalog's typcache.
pub fn elem_ops(typ: Oid) -> Option<ElemOps> {
    use typoid::*;
    let (len, byval, align, cmp, hash) = match typ {
        BOOL => (1, true, b'c', "btboolcmp", "hashbool"),
        CHAR => (1, true, b'c', "btcharcmp", "hashchar"),
        NAME => (64, false, b'c', "btnamecmp", "hashname"),
        INT8 => (8, true, b'd', "btint8cmp", "hashint8"),
        INT2 => (2, true, b's', "btint2cmp", "hashint2"),
        INT4 => (4, true, b'i', "btint4cmp", "hashint4"),
        TEXT | VARCHAR => (-1, false, b'i', "bttextcmp", "hashtext"),
        OID => (4, true, b'i', "btoidcmp", "hashoid"),
        FLOAT4 => (4, true, b'i', "btfloat4cmp", "hashfloat4"),
        FLOAT8 => (8, true, b'd', "btfloat8cmp", "hashfloat8"),
        BPCHAR => (-1, false, b'i', "bpcharcmp", "hashbpchar"),
        BYTEA => (-1, false, b'i', "byteacmp", "hashbytea"),
        DATE => (4, true, b'i', "date_cmp", "hashdate"),
        TIME => (8, true, b'd', "time_cmp", "hashint8"),
        TIMESTAMP | TIMESTAMPTZ => (8, true, b'd', "timestamp_cmp", "hashint8"),
        INTERVAL => (16, false, b'd', "interval_cmp", ""),
        TIMETZ => (12, false, b'd', "timetz_cmp", ""),
        NUMERIC => (-1, false, b'i', "numeric_cmp", "hash_numeric"),
        JSONB => (-1, false, b'i', "jsonb_cmp", "jsonb_hash"),
        _ => return None,
    };
    Some(ElemOps {
        elem: Elem {
            typ,
            len,
            byval,
            align,
            delim: b',',
        },
        cmp: crate::builtin(cmp)?,
        hash: crate::builtin(hash),
    })
}

fn no_ops(what: &'static str, typ: Oid) -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "%s of arrays of type %u is not supported yet", what, typ
    )
}

/// The two arrays of a comparison, decoded, with their element ops.
fn pair(a: &Datum, b: &Datum) -> Result<(Array, Array, ElemOps)> {
    let (t1, t2) = (elemtype(a.as_bytes()), elemtype(b.as_bytes()));
    if t1 != t2 {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "cannot compare arrays of different element types"
        ));
    }
    let ops = elem_ops(t1).ok_or_else(|| no_ops("comparison", t1))?;
    Ok((
        Array::decode(a.as_bytes(), &ops.elem)?,
        Array::decode(b.as_bytes(), &ops.elem)?,
        ops,
    ))
}

fn elem_cmp(ops: &ElemOps, x: &Datum, y: &Datum) -> Result<i32> {
    Ok((ops.cmp)(&[x.clone(), y.clone()])?.as_i32())
}

/// `array_eq`: same shape and pairwise equal (two NULLs are equal).
pub fn array_eq(a: &Datum, b: &Datum) -> Result<bool> {
    if let Some(eq) = aclitem_array_eq(a, b) {
        return eq;
    }
    let (x, y, ops) = pair(a, b)?;
    eq_items(&x, &y, &|p, q| elem_cmp(&ops, p, q))
}

/// `array_eq` of two aclitem[] (`aclitem` has only a hash opclass, whose
/// `aclitemeq` compares all of its 16 bytes): `None` for other arrays.
pub fn aclitem_array_eq(a: &Datum, b: &Datum) -> Option<Result<bool>> {
    const ACLITEM: Oid = 1033;
    let (ta, tb) = (elemtype(a.as_bytes()), elemtype(b.as_bytes()));
    if ta != ACLITEM || tb != ACLITEM {
        return None;
    }
    let e = Elem {
        typ: ACLITEM,
        len: 16,
        byval: false,
        align: b'd',
        delim: b',',
    };
    let eq = |p: &Datum, q: &Datum| Ok(if p.as_bytes() == q.as_bytes() { 0 } else { 1 });
    Some((|| {
        eq_items(
            &Array::decode(a.as_bytes(), &e)?,
            &Array::decode(b.as_bytes(), &e)?,
            &eq,
        )
    })())
}

/// `array_eq` of two decoded arrays with the element comparison `cmp`.
pub fn eq_items(x: &Array, y: &Array, cmp: ElemCmp) -> Result<bool> {
    if x.dims != y.dims || x.lbounds != y.lbounds {
        return Ok(false);
    }
    for (p, q) in x.items.iter().zip(&y.items) {
        match (p, q) {
            (None, None) => {}
            (Some(p), Some(q)) if cmp(p, q)? == 0 => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// `array_cmp` (`btarraycmp`): element by element (NULL sorts last), then
/// item count, dimensionality, dims and lower bounds.
pub fn array_cmp(a: &Datum, b: &Datum) -> Result<Ordering> {
    let (x, y, ops) = pair(a, b)?;
    cmp_items(&x, &y, &|p, q| elem_cmp(&ops, p, q))
}

/// An element comparison (a btree support function for the element type).
pub type ElemCmp<'a> = &'a dyn Fn(&Datum, &Datum) -> Result<i32>;

/// The built-in comparison of element type `typ`, failing when used for a
/// type [`elem_ops`] doesn't know.
pub fn builtin_elem_cmp(typ: Oid) -> impl Fn(&Datum, &Datum) -> Result<i32> {
    let ops = elem_ops(typ);
    move |x, y| elem_cmp(ops.as_ref().ok_or_else(|| no_ops("comparison", typ))?, x, y)
}

/// `array_cmp` of two decoded arrays with the element comparison `cmp`.
pub fn cmp_items(x: &Array, y: &Array, cmp: ElemCmp) -> Result<Ordering> {
    for (p, q) in x.items.iter().zip(&y.items) {
        let c = match (p, q) {
            (None, None) => Ordering::Equal,
            (None, _) => Ordering::Greater,
            (_, None) => Ordering::Less,
            (Some(p), Some(q)) => cmp(p, q)?.cmp(&0),
        };
        if c != Ordering::Equal {
            return Ok(c);
        }
    }
    Ok(x.items
        .len()
        .cmp(&y.items.len())
        .then(x.ndim().cmp(&y.ndim()))
        .then_with(|| x.dims.cmp(&y.dims))
        .then_with(|| x.lbounds.cmp(&y.lbounds)))
}

/// `hash_array`.
pub fn hash_array(a: &Datum) -> Result<u32> {
    let t = elemtype(a.as_bytes());
    let ops = elem_ops(t).ok_or_else(|| no_ops("hashing", t))?;
    let Some(h) = ops.hash else {
        return Err(no_ops("hashing", t));
    };
    let x = Array::decode(a.as_bytes(), &ops.elem)?;
    let mut r: u32 = 1;
    for it in &x.items {
        let eh = match it {
            None => 0,
            Some(v) => h(std::slice::from_ref(v))?.as_i32() as u32,
        };
        r = (r << 5).wrapping_sub(r).wrapping_add(eh);
    }
    Ok(r)
}

/// `array_contain_compare`: every (`all`) or some element of `a` equals
/// an element of `b`; NULLs match nothing.
pub fn array_contain_compare(a: &Datum, b: &Datum, all: bool) -> Result<bool> {
    let (x, y, ops) = pair(a, b)?;
    contain_items(&x, &y, all, &|p, q| elem_cmp(&ops, p, q))
}

/// [`array_contain_compare`] of decoded arrays with the element comparison `cmp`.
pub fn contain_items(x: &Array, y: &Array, all: bool, cmp: ElemCmp) -> Result<bool> {
    for p in &x.items {
        let Some(p) = p else {
            if all {
                return Ok(false);
            }
            continue;
        };
        let mut found = false;
        for q in y.items.iter().flatten() {
            if cmp(p, q)? == 0 {
                found = true;
                break;
            }
        }
        if found && !all {
            return Ok(true);
        }
        if !found && all {
            return Ok(false);
        }
    }
    Ok(all)
}

// --- dimensions -----------------------------------------------------------

/// `array_ndims`: NULL for an empty array.
pub fn array_ndims(b: &[u8]) -> Option<i32> {
    let n = ndim(b);
    (n > 0).then_some(n as i32)
}

/// `array_dims`: `[1:3][0:1]`, NULL for an empty array.
pub fn array_dims(b: &[u8]) -> Option<String> {
    let (d, l) = bounds(b);
    if d.is_empty() {
        return None;
    }
    let mut s = String::new();
    for (d, l) in d.iter().zip(&l) {
        s.push_str(&format!("[{}:{}]", l, *l as i64 + *d as i64 - 1));
    }
    Some(s)
}

/// `array_lower` / `array_upper` / `array_length` of dimension `dim`
/// (1-based): NULL if there is no such dimension.
pub fn array_bound(b: &[u8], dim: i32, which: Bound) -> Option<i32> {
    let (d, l) = bounds(b);
    if dim < 1 || dim as usize > d.len() {
        return None;
    }
    let i = dim as usize - 1;
    Some(match which {
        Bound::Lower => l[i],
        Bound::Upper => d[i] + l[i] - 1,
        Bound::Length => d[i],
    })
}

#[derive(Clone, Copy)]
pub enum Bound {
    Lower,
    Upper,
    Length,
}

/// `array_cardinality`.
pub fn cardinality(b: &[u8]) -> Result<i32> {
    Ok(get_nitems(&bounds(b).0)? as i32)
}

// --- building -------------------------------------------------------------

fn concat_error(d: &'static str, a: Vec<errors::Arg>) -> PgError {
    error!(
        sqlstate::ARRAY_SUBSCRIPT_ERROR,
        "cannot concatenate incompatible arrays"
    )
    .detail(d, a)
}

/// `array_cat` of two non-NULL arrays of the same element type (the caller
/// checks that and NULLs).
pub fn array_cat(x: Array, y: Array) -> Result<Array> {
    if x.ndim() == 0 {
        return Ok(y);
    }
    if y.ndim() == 0 {
        return Ok(x);
    }
    let (n1, n2) = (x.ndim(), y.ndim());
    if n1 != n2 && n1 + 1 != n2 && n1 != n2 + 1 {
        return Err(concat_error(
            "Arrays of %d and %d dimensions are not compatible for concatenation.",
            args![n1 as i32, n2 as i32],
        ));
    }
    let (mut dims, lbs);
    if n1 == n2 {
        dims = x.dims.clone();
        lbs = x.lbounds.clone();
        dims[0] = x.dims[0].wrapping_add(y.dims[0]);
        if x.dims[1..] != y.dims[1..] || x.lbounds[1..] != y.lbounds[1..] {
            return Err(concat_error(
                "Arrays with differing element dimensions are not compatible for concatenation.",
                vec![],
            ));
        }
    } else {
        let (big, small) = if n1 < n2 { (&y, &x) } else { (&x, &y) };
        dims = big.dims.clone();
        lbs = big.lbounds.clone();
        dims[0] = dims[0].wrapping_add(1);
        if big.dims[1..] != small.dims[..] || big.lbounds[1..] != small.lbounds[..] {
            return Err(concat_error(
                "Arrays with differing dimensions are not compatible for concatenation.",
                vec![],
            ));
        }
    }
    get_nitems(&dims)?;
    check_bounds(&dims, &lbs)?;
    let mut items = x.items;
    items.extend(y.items);
    Ok(Array {
        elemtype: x.elemtype,
        dims,
        lbounds: lbs,
        items,
    })
}

fn not_1d() -> PgError {
    error!(
        sqlstate::DATA_EXCEPTION,
        "argument must be empty or one-dimensional array"
    )
}

/// `array_append`.
pub fn array_append(a: Array, v: Option<Datum>) -> Result<Array> {
    let indx = match a.ndim() {
        0 => 1,
        1 => a.lbounds[0]
            .checked_add(a.dims[0])
            .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range"))?,
        _ => return Err(not_1d()),
    };
    set_element(a, &[indx], v)
}

/// `array_prepend`: the lower bound stays where it was.
pub fn array_prepend(v: Option<Datum>, a: Array) -> Result<Array> {
    let (indx, lb0) = match a.ndim() {
        0 => (1, 1),
        1 => (
            a.lbounds[0].checked_sub(1).ok_or_else(|| {
                error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range")
            })?,
            a.lbounds[0],
        ),
        _ => return Err(not_1d()),
    };
    let mut r = set_element(a, &[indx], v)?;
    r.lbounds[0] = lb0;
    Ok(r)
}

/// `ArrayGetOffset`: the row-major position of `indx`.
fn offset(dims: &[i32], lbs: &[i32], indx: &[i32]) -> usize {
    let mut off = 0i64;
    let mut scale = 1i64;
    for i in (0..dims.len()).rev() {
        off += (indx[i] as i64 - lbs[i] as i64) * scale;
        scale *= dims[i] as i64;
    }
    off as usize
}

/// `array_get_element`: NULL when the subscripts don't fit.
pub fn get_element(a: &Array, indx: &[i32]) -> Option<Datum> {
    let n = a.ndim();
    if n != indx.len() || n == 0 {
        return None;
    }
    for ((&x, &d), &l) in indx.iter().zip(&a.dims).zip(&a.lbounds) {
        if x < l || x as i64 >= d as i64 + l as i64 {
            return None;
        }
    }
    a.items[offset(&a.dims, &a.lbounds, indx)].clone()
}

/// Every index tuple of the box `lo..=hi`, row-major.
fn each_index(lo: &[i32], hi: &[i32], mut f: impl FnMut(&[i32])) {
    if lo.iter().zip(hi).any(|(l, h)| l > h) {
        return;
    }
    let mut ix = lo.to_vec();
    loop {
        f(&ix);
        let mut i = ix.len();
        loop {
            if i == 0 {
                return;
            }
            i -= 1;
            if ix[i] < hi[i] {
                ix[i] += 1;
                break;
            }
            ix[i] = lo[i];
        }
    }
}

/// `array_get_slice`: missing bounds are the array's; the result starts
/// at 1 in every dimension.
pub fn get_slice(a: &Array, upper: &[Option<i32>], lower: &[Option<i32>]) -> Array {
    let n = a.ndim();
    let empty = || Array::empty(a.elemtype);
    if n < upper.len() || n == 0 {
        return empty();
    }
    let (mut lo, mut hi) = (vec![0; n], vec![0; n]);
    for i in 0..n {
        let top = a.dims[i] + a.lbounds[i] - 1;
        (lo[i], hi[i]) = (a.lbounds[i], top);
        if i < upper.len() {
            if let Some(l) = lower.get(i).copied().flatten()
                && l >= a.lbounds[i]
            {
                lo[i] = l;
            }
            if let Some(u) = upper[i]
                && u < top
            {
                hi[i] = u;
            }
        }
        if lo[i] > hi[i] {
            return empty();
        }
    }
    let mut items = Vec::new();
    each_index(&lo, &hi, |ix| {
        items.push(a.items[offset(&a.dims, &a.lbounds, ix)].clone())
    });
    Array {
        elemtype: a.elemtype,
        dims: lo.iter().zip(&hi).map(|(l, h)| h - l + 1).collect(),
        lbounds: vec![1; n],
        items,
    }
}

fn wrong_subscripts() -> PgError {
    error!(
        sqlstate::ARRAY_SUBSCRIPT_ERROR,
        "wrong number of array subscripts"
    )
}

fn out_of_range() -> PgError {
    error!(
        sqlstate::ARRAY_SUBSCRIPT_ERROR,
        "array subscript out of range"
    )
}

/// A copy of `a` reshaped to `dims`/`lbs` (which contain the old box),
/// new positions NULL.
fn regrid(a: Array, dims: Vec<i32>, lbs: Vec<i32>) -> Result<Array> {
    let n = get_nitems(&dims)?;
    check_bounds(&dims, &lbs)?;
    let mut items = vec![None; n];
    let hi: Vec<i32> = a
        .dims
        .iter()
        .zip(&a.lbounds)
        .map(|(d, l)| d + l - 1)
        .collect();
    let mut old = a.items.into_iter();
    each_index(&a.lbounds, &hi, |ix| {
        items[offset(&dims, &lbs, ix)] = old.next().flatten();
    });
    Ok(Array {
        elemtype: a.elemtype,
        dims,
        lbounds: lbs,
        items,
    })
}

/// `array_set_element`: a one-dimensional array grows to take the
/// subscript (gaps are NULL); others must contain it.
pub fn set_element(a: Array, indx: &[i32], v: Option<Datum>) -> Result<Array> {
    if indx.is_empty() || indx.len() > MAXDIM {
        return Err(wrong_subscripts());
    }
    let n = a.ndim();
    if n == 0 {
        return Ok(Array {
            elemtype: a.elemtype,
            dims: vec![1; indx.len()],
            lbounds: indx.to_vec(),
            items: vec![v],
        });
    }
    if n != indx.len() {
        return Err(wrong_subscripts());
    }
    let (mut dims, mut lbs) = (a.dims.clone(), a.lbounds.clone());
    if n == 1 {
        if indx[0] < lbs[0] {
            let added = lbs[0].checked_sub(indx[0]).ok_or_else(too_big)?;
            dims[0] = dims[0].checked_add(added).ok_or_else(too_big)?;
            lbs[0] = indx[0];
        }
        if indx[0] as i64 >= dims[0] as i64 + lbs[0] as i64 {
            let added = indx[0]
                .checked_sub(dims[0] + lbs[0])
                .and_then(|x| x.checked_add(1))
                .ok_or_else(too_big)?;
            dims[0] = dims[0].checked_add(added).ok_or_else(too_big)?;
        }
    } else {
        for i in 0..n {
            if indx[i] < lbs[i] || indx[i] as i64 >= dims[i] as i64 + lbs[i] as i64 {
                return Err(out_of_range());
            }
        }
    }
    let mut r = if dims != a.dims || lbs != a.lbounds {
        regrid(a, dims, lbs)?
    } else {
        a
    };
    let off = offset(&r.dims, &r.lbounds, indx);
    r.items[off] = v;
    Ok(r)
}

/// `array_set_slice`: `src`'s items fill the slice in order (extra ones
/// are ignored). A NULL `src` is the caller's job (no change).
pub fn set_slice(
    a: Array,
    upper: &[Option<i32>],
    lower: &[Option<i32>],
    src: &Array,
) -> Result<Array> {
    let nsub = upper.len();
    let n = a.ndim();
    let src_items = || src.items.iter().cloned();
    if n == 0 {
        let mut dims = Vec::with_capacity(nsub);
        let mut lbs = Vec::with_capacity(nsub);
        for (i, &u) in upper.iter().enumerate() {
            let (Some(u), Some(l)) = (u, lower.get(i).copied().flatten()) else {
                return Err(error!(
                    sqlstate::ARRAY_SUBSCRIPT_ERROR,
                    "array slice subscript must provide both boundaries"
                )
                .detail(
                    "When assigning to a slice of an empty array value, slice boundaries must be fully specified.",
                    vec![],
                ));
            };
            dims.push(
                u.checked_sub(l)
                    .and_then(|d| d.checked_add(1))
                    .ok_or_else(too_big)?,
            );
            lbs.push(l);
        }
        let need = get_nitems(&dims)?;
        if src.items.len() < need {
            return Err(error!(
                sqlstate::ARRAY_SUBSCRIPT_ERROR,
                "source array too small"
            ));
        }
        check_bounds(&dims, &lbs)?;
        return Ok(Array {
            elemtype: a.elemtype,
            dims,
            lbounds: lbs,
            items: src_items().take(need).collect(),
        });
    }
    if n < nsub || n > MAXDIM {
        return Err(wrong_subscripts());
    }
    let (mut dims, mut lbs) = (a.dims.clone(), a.lbounds.clone());
    let (mut lo, mut hi) = (vec![0; n], vec![0; n]);
    let bad_bounds = || {
        error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "upper bound cannot be less than lower bound"
        )
    };
    if n == 1 {
        lo[0] = lower.first().copied().flatten().unwrap_or(lbs[0]);
        hi[0] = upper[0].unwrap_or(dims[0] + lbs[0] - 1);
        if lo[0] > hi[0] {
            return Err(bad_bounds());
        }
        if lo[0] < lbs[0] {
            let added = lbs[0].checked_sub(lo[0]).ok_or_else(too_big)?;
            dims[0] = dims[0].checked_add(added).ok_or_else(too_big)?;
            lbs[0] = lo[0];
        }
        if hi[0] as i64 >= dims[0] as i64 + lbs[0] as i64 {
            let added = hi[0]
                .checked_sub(dims[0] + lbs[0])
                .and_then(|x| x.checked_add(1))
                .ok_or_else(too_big)?;
            dims[0] = dims[0].checked_add(added).ok_or_else(too_big)?;
        }
    } else {
        for i in 0..n {
            let top = dims[i] + lbs[i] - 1;
            if i < nsub {
                lo[i] = lower.get(i).copied().flatten().unwrap_or(lbs[i]);
                hi[i] = upper[i].unwrap_or(top);
                if lo[i] > hi[i] {
                    return Err(bad_bounds());
                }
                if lo[i] < lbs[i] || hi[i] > top {
                    return Err(out_of_range());
                }
            } else {
                (lo[i], hi[i]) = (lbs[i], top);
                if lo[i] > hi[i] {
                    return Err(bad_bounds());
                }
            }
        }
    }
    get_nitems(&dims)?;
    check_bounds(&dims, &lbs)?;
    let span: Vec<i32> = lo.iter().zip(&hi).map(|(l, h)| h - l + 1).collect();
    if get_nitems(&span)? > src.items.len() {
        return Err(error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "source array too small"
        ));
    }
    let mut r = if dims != a.dims || lbs != a.lbounds {
        regrid(a, dims, lbs)?
    } else {
        a
    };
    let mut it = src_items();
    each_index(&lo, &hi, |ix| {
        let off = offset(&r.dims, &r.lbounds, ix);
        r.items[off] = it.next().flatten();
    });
    Ok(r)
}

/// `array_fill_internal`: `dims`/`lbs` are the (1-D, NULL-free) int4
/// arrays; `None` lbs means all 1.
pub fn array_fill(
    elemtype: Oid,
    v: Option<Datum>,
    dims: &Array,
    lbs: Option<&Array>,
) -> Result<Array> {
    let wrong = |d: &'static str| {
        error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "wrong number of array subscripts"
        )
        .detail(d, vec![])
    };
    if dims.ndim() > 1 {
        return Err(wrong("Dimension array must be one dimensional."));
    }
    if dims.items.iter().any(Option::is_none) {
        return Err(error!(
            sqlstate::NULL_VALUE_NOT_ALLOWED,
            "dimension values cannot be null"
        ));
    }
    let d: Vec<i32> = dims.items.iter().flatten().map(Datum::as_i32).collect();
    if d.len() > MAXDIM {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "number of array dimensions (%d) exceeds the maximum allowed (%d)",
            d.len() as i32,
            MAXDIM as i32
        ));
    }
    let l: Vec<i32> = match lbs {
        Some(lbs) => {
            if lbs.ndim() > 1 {
                return Err(wrong("Dimension array must be one dimensional."));
            }
            if lbs.items.iter().any(Option::is_none) {
                return Err(error!(
                    sqlstate::NULL_VALUE_NOT_ALLOWED,
                    "dimension values cannot be null"
                ));
            }
            if lbs.items.len() != d.len() {
                return Err(wrong(
                    "Low bound array has different size than dimensions array.",
                ));
            }
            lbs.items.iter().flatten().map(Datum::as_i32).collect()
        }
        None => vec![1; d.len()],
    };
    let n = get_nitems(&d)?;
    check_bounds(&d, &l)?;
    if n == 0 {
        return Ok(Array::empty(elemtype));
    }
    Ok(Array {
        elemtype,
        dims: d,
        lbounds: l,
        items: vec![v; n],
    })
}

/// `string_to_array(str, sep [, null_str])` (varlena.c `split_text`): a
/// NULL `sep` splits into characters, an empty one gives `str` whole; an
/// empty `str` gives an empty array. Elements equal to `null` are NULL.
pub fn string_to_array(s: &[u8], sep: Option<&[u8]>, null: Option<&[u8]>) -> Array {
    string_to_array_coll(s, sep, null, None)
}

/// [`string_to_array`] under a collation's equality (separator and NULL
/// string matched as varlena.c text_position / text_isequal do).
pub fn string_to_array_coll(
    s: &[u8],
    sep: Option<&[u8]>,
    null: Option<&[u8]>,
    eq: Option<crate::CollEq>,
) -> Array {
    string_to_array_cancel(s, sep, null, eq, &|| false).expect("never canceled")
}

/// [`string_to_array_coll`] polling `cancel` every few thousand fields
/// (`CHECK_FOR_INTERRUPTS` in `split_text`).
pub fn string_to_array_cancel(
    s: &[u8],
    sep: Option<&[u8]>,
    null: Option<&[u8]>,
    eq: Option<crate::CollEq>,
    cancel: &dyn Fn() -> bool,
) -> Result<Array> {
    let mut fields: Vec<&[u8]> = Vec::new();
    if !s.is_empty() {
        match sep {
            Some([]) => fields.push(s),
            Some(sep) => {
                let mut start = 0;
                while let Some((p, n)) = crate::strfuncs::find_coll(s, sep, start, eq, true) {
                    if fields.len() % 4096 == 4095 && cancel() {
                        return Err(crate::regexp::canceled());
                    }
                    fields.push(&s[start..p]);
                    start = p + n;
                }
                fields.push(&s[start..]);
            }
            None => {
                let st = String::from_utf8_lossy(s);
                let mut i = 0;
                for c in st.chars() {
                    fields.push(&s[i..i + c.len_utf8()]);
                    i += c.len_utf8();
                }
            }
        }
    }
    let items = fields
        .into_iter()
        .map(|f| {
            let is_null = null.is_some_and(|n| match eq {
                Some(eq) => eq(n, f),
                None => n == f,
            });
            (!is_null).then(|| Datum::from_bytes(f))
        })
        .collect();
    Ok(Array::from_items(typoid::TEXT, items))
}

/// `array_to_text_internal`: elements' text joined by `sep`, NULLs left
/// out or replaced by `null`.
pub fn array_to_string(
    a: &Array,
    sep: &[u8],
    null: Option<&[u8]>,
    output: &mut dyn FnMut(&Datum) -> Result<String>,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut first = true;
    for it in &a.items {
        let s = match it {
            None => match null {
                Some(n) => n.to_vec(),
                None => continue,
            },
            Some(v) => output(v)?.into_bytes(),
        };
        if !first {
            enlarge_string_info(out.len(), sep.len())?;
            out.extend_from_slice(sep);
        }
        enlarge_string_info(out.len(), s.len())?;
        out.extend(s);
        first = false;
    }
    Ok(out)
}

/// Items of a one-dimensional array for searching (`array_position`):
/// errors for more dimensions.
fn search_1d(a: &Array) -> Result<()> {
    if a.ndim() > 1 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "searching for elements in multidimensional arrays is not supported"
        ));
    }
    Ok(())
}

/// `IS NOT DISTINCT FROM` with the element's comparison.
fn same(cmp: ElemCmp, x: &Option<Datum>, y: &Option<Datum>) -> Result<bool> {
    Ok(match (x, y) {
        (None, None) => true,
        (Some(x), Some(y)) => cmp(x, y)? == 0,
        _ => false,
    })
}

/// `array_position(a, v [, start])`: the subscript of the first element
/// not distinct from `v`, from `start` on.
pub fn array_position(
    a: &Array,
    v: &Option<Datum>,
    start: Option<i32>,
    cmp: ElemCmp,
) -> Result<Option<i32>> {
    search_1d(a)?;
    if a.ndim() == 0 {
        return Ok(None);
    }
    let lb = a.lbounds[0];
    let from = start.map_or(0, |s| (s as i64 - lb as i64).max(0) as usize);
    for (i, it) in a.items.iter().enumerate().skip(from) {
        if same(cmp, it, v)? {
            return Ok(Some(lb + i as i32));
        }
    }
    Ok(None)
}

/// `array_positions`: every such subscript.
pub fn array_positions(a: &Array, v: &Option<Datum>, cmp: ElemCmp) -> Result<Vec<i32>> {
    search_1d(a)?;
    let lb = a.lbounds.first().copied().unwrap_or(1);
    let mut out = Vec::new();
    for (i, it) in a.items.iter().enumerate() {
        if same(cmp, it, v)? {
            out.push(lb + i as i32);
        }
    }
    Ok(out)
}

/// `array_replace_internal`: elements not distinct from `search` become
/// `replace` (`remove`: are dropped, one-dimensional arrays only).
pub fn array_replace(
    mut a: Array,
    search: &Option<Datum>,
    replace: Option<&Option<Datum>>,
    cmp: ElemCmp,
) -> Result<Array> {
    if a.ndim() == 0 {
        return Ok(a);
    }
    if replace.is_none() && a.ndim() > 1 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "removing elements from multidimensional arrays is not supported"
        ));
    }
    let mut out = Vec::with_capacity(a.items.len());
    for it in std::mem::take(&mut a.items) {
        if same(cmp, &it, search)? {
            if let Some(r) = replace {
                out.push(r.clone());
            }
        } else {
            out.push(it);
        }
    }
    if out.is_empty() {
        return Ok(Array::empty(a.elemtype));
    }
    a.dims[0] = out.len() as i32 / a.dims[1..].iter().product::<i32>().max(1);
    a.items = out;
    Ok(a)
}

/// `trim_array(a, n)`: drop the last `n` items of the first dimension.
pub fn trim_array(a: &Array, n: i32) -> Result<Array> {
    let d0 = a.dims.first().copied().unwrap_or(0);
    if n < 0 || n > d0 {
        return Err(error!(
            sqlstate::ARRAY_ELEMENT_ERROR,
            "number of elements to trim must be between 0 and %d", d0
        ));
    }
    if a.ndim() == 0 {
        return Ok(a.clone());
    }
    // A slice: the bounds restart at 1.
    let upper = vec![Some(a.lbounds[0] + d0 - n - 1)];
    let lower = vec![Some(a.lbounds[0])];
    Ok(get_slice(a, &upper, &lower))
}

/// `array_reverse`: the first dimension's sub-arrays in reverse order.
pub fn array_reverse(a: &Array) -> Array {
    if a.ndim() == 0 {
        return a.clone();
    }
    let per = a.items.len() / a.dims[0] as usize;
    let mut r = a.clone();
    r.items = a.items.chunks(per).rev().flatten().cloned().collect();
    r
}

/// `array_sort(a [, descending [, nulls_first]])`: the first dimension's
/// sub-arrays sorted (by `btarraycmp` for more dimensions).
pub fn array_sort(
    a: &Array,
    descending: bool,
    nulls_first: bool,
    e: &Elem,
    cmp: ElemCmp,
) -> Result<Array> {
    if a.items.len() < 2 {
        return Ok(a.clone());
    }
    let per = a.items.len() / a.dims[0] as usize;
    let sub = |c: &[Option<Datum>]| -> Option<Datum> {
        if a.ndim() == 1 {
            return c[0].clone();
        }
        Some(
            Array {
                elemtype: a.elemtype,
                dims: a.dims[1..].to_vec(),
                lbounds: vec![1; a.ndim() - 1],
                items: c.to_vec(),
            }
            .encode(e),
        )
    };
    let mut keyed: Vec<(Option<Datum>, &[Option<Datum>])> =
        a.items.chunks(per).map(|c| (sub(c), c)).collect();
    let mut err = None;
    let multi = a.ndim() > 1;
    keyed.sort_by(|(x, _), (y, _)| match (x, y) {
        (None, None) => Ordering::Equal,
        (None, _) => {
            if nulls_first {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        (_, None) => {
            if nulls_first {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        (Some(x), Some(y)) => {
            let r = if multi {
                Array::decode(x.as_bytes(), e)
                    .and_then(|x| cmp_items(&x, &Array::decode(y.as_bytes(), e)?, cmp))
            } else {
                cmp(x, y).map(|c| c.cmp(&0))
            };
            let c = r.unwrap_or_else(|e| {
                err.get_or_insert(e);
                Ordering::Equal
            });
            if descending { c.reverse() } else { c }
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    let mut r = a.clone();
    r.items = keyed
        .into_iter()
        .flat_map(|(_, c)| c.iter().cloned())
        .collect();
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INT4: Elem = Elem {
        typ: typoid::INT4,
        len: 4,
        byval: true,
        align: b'i',
        delim: b',',
    };
    const TEXT: Elem = Elem {
        typ: typoid::TEXT,
        len: -1,
        byval: false,
        align: b'i',
        delim: b',',
    };

    fn int_in(s: &str) -> Result<Datum> {
        crate::int4in(s).map(Datum::from_i32)
    }

    fn round(s: &str, e: &Elem) -> Result<String> {
        let d = if e.len == 4 {
            array_in(s, e, &mut int_in)?
        } else {
            array_in(s, e, &mut |s| Ok(Datum::from_bytes(s.as_bytes())))?
        };
        if e.len == 4 {
            array_out(d.as_bytes(), e, &mut |d| Ok(d.as_i32().to_string()))
        } else {
            array_out(d.as_bytes(), e, &mut |d| {
                Ok(String::from_utf8(d.as_bytes().to_vec()).unwrap())
            })
        }
    }

    #[test]
    fn text_io() {
        assert_eq!(round("{1,2,3}", &INT4).unwrap(), "{1,2,3}");
        assert_eq!(round(" { 1 , null ,3 } ", &INT4).unwrap(), "{1,NULL,3}");
        assert_eq!(round("[0:1]={1,2}", &INT4).unwrap(), "[0:1]={1,2}");
        assert_eq!(round("{{1,2},{3,4}}", &INT4).unwrap(), "{{1,2},{3,4}}");
        assert_eq!(round("{}", &INT4).unwrap(), "{}");
        assert_eq!(round("{{},{}}", &TEXT).unwrap(), "{}");
        assert_eq!(
            round("{null,n\\ull,\"null\"}", &TEXT).unwrap(),
            "{NULL,\"null\",\"null\"}"
        );
        assert_eq!(
            round("{ ab\\c , \"ab\\\"c\" }", &TEXT).unwrap(),
            "{abc,\"ab\\\"c\"}"
        );
        let e = round("{1,2", &INT4).unwrap_err();
        assert_eq!(e.message.render(), "malformed array literal: \"{1,2\"");
        assert_eq!(
            e.detail.clone().unwrap().render(),
            "Unexpected end of input."
        );
        let e = round("{{1,{2}},{2,3}}", &TEXT).unwrap_err();
        assert_eq!(
            e.detail.clone().unwrap().render(),
            "Multidimensional arrays must have sub-arrays with matching dimensions."
        );
        let e = round("{foo{}}", &TEXT).unwrap_err();
        assert_eq!(
            e.detail.clone().unwrap().render(),
            "Unexpected \"{\" character."
        );
        let e = round("[1:]={1}", &INT4).unwrap_err();
        assert_eq!(
            e.detail.clone().unwrap().render(),
            "Missing array dimension value."
        );
    }

    #[test]
    fn layout_matches_stock() {
        // select '{1,NULL,3}'::int4[]::bytea minus the varlena header.
        let d = array_in("{1,NULL,3}", &INT4, &mut int_in).unwrap();
        // ARR_OVERHEAD_WITHNULLS(1, 3) = MAXALIGN(16 + 8 + 1) = 32.
        let mut want = vec![
            1, 0, 0, 0, 32, 0, 0, 0, 23, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0, 5,
        ];
        want.resize(28, 0);
        want.extend([1, 0, 0, 0, 3, 0, 0, 0]);
        assert_eq!(d.as_bytes(), &want[..]);
    }

    #[test]
    fn binary_round_trip() {
        let d = array_in("[0:1][1:2]={{1,NULL},{3,4}}", &INT4, &mut int_in).unwrap();
        let wire = array_send(d.as_bytes(), &INT4, &mut |v| {
            Ok(crate::int4send(v.as_i32()))
        })
        .unwrap();
        // ndim 2, hasnull 1, elemtype 23, then (dim, lbound) pairs.
        assert_eq!(&wire[..12], &[0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 23]);
        let mut buf = &wire[..];
        let back = array_recv(
            &mut buf,
            &INT4,
            &mut |b| crate::int4recv(b).map(Datum::from_i32),
            &|t| t.to_string(),
        )
        .unwrap();
        assert!(buf.is_empty());
        assert_eq!(back, d);
        let mut buf = &wire[..];
        let e =
            array_recv(&mut buf, &TEXT, &mut |_| unreachable!(), &|t| t.to_string()).unwrap_err();
        assert_eq!(
            e.message.render(),
            "binary data has array element type 23 (23) instead of expected 25 (25)"
        );
    }

    #[test]
    fn slices_and_assignment() {
        let a = Array::decode(
            array_in("{1,2,3,4,5}", &INT4, &mut int_in)
                .unwrap()
                .as_bytes(),
            &INT4,
        )
        .unwrap();
        let s = get_slice(&a, &[Some(3)], &[Some(2)]);
        assert_eq!(
            s.items,
            vec![Some(Datum::from_i32(2)), Some(Datum::from_i32(3))]
        );
        let b = set_element(a.clone(), &[8], Some(Datum::from_i32(8))).unwrap();
        assert_eq!(b.dims, vec![8]);
        assert_eq!(b.items[5], None);
        let c = set_element(a, &[-1], Some(Datum::from_i32(0))).unwrap();
        assert_eq!((c.dims[0], c.lbounds[0]), (7, -1));
    }
}
