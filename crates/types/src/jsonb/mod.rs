//! jsonb: the in-memory value tree, the on-disk format, text/binary I/O,
//! comparison, hashing and containment. Matches
//! src/backend/utils/adt/jsonb.c, jsonb_util.c and jsonb_op.c.
//!
//! # On-disk format (src/include/utils/jsonb.h)
//!
//! A jsonb datum (after its varlena header) is one container: a `u32`
//! header (count | `JB_FARRAY`/`JB_FOBJECT` | `JB_FSCALAR` for a raw
//! scalar, stored as a one-element array), one `JEntry` per child (objects:
//! all keys, then all values), then the children's data. A `JEntry` holds
//! the child's type and either its length or, every `JB_OFFSET_STRIDE`th
//! child, its end offset (`JENTRY_HAS_OFF`). Numerics (with a 4-byte
//! varlena header) and nested containers are padded to 4-byte alignment;
//! the padding counts in the child's length. Object keys are sorted by
//! (length, bytes) and unique, the last duplicate winning.
//!
//! Functions here decode a datum into a [`Jv`] tree, work on the tree and
//! encode the result; the encoding is byte-identical to stock's.

pub mod funcs;

use std::cmp::Ordering;

use crate::json::lex::{self, Lexer, Sem, Tok};
use crate::{Datum, Oid, PgError, Result, getbyte, getmsgtext, hashfn, typoid};
use errors::{args, error, sqlstate};

/// A jsonb value (`JsonbValue`). `Object` keys are sorted by
/// (length, bytes) and unique once built (see [`Builder`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Jv {
    Null,
    String(String),
    /// Numeric datum bytes (see [`crate::numeric_in`]).
    Numeric(Vec<u8>),
    Bool(bool),
    Array(Vec<Jv>),
    Object(Vec<(String, Jv)>),
    /// jsonpath `.datetime()` results (`jbvDatetime`); stored as strings.
    Datetime(Datetime),
}

/// Deep trees drop without recursion (a nested value nests as deep as
/// `max_stack_depth` allows; recursive drop would overflow the stack).
impl Drop for Jv {
    fn drop(&mut self) {
        let mut stack: Vec<Jv> = match self {
            Jv::Array(a) if a.iter().any(|x| !x.is_scalar()) => std::mem::take(a),
            Jv::Object(p) if p.iter().any(|x| !x.1.is_scalar()) => {
                std::mem::take(p).into_iter().map(|x| x.1).collect()
            }
            _ => return,
        };
        while let Some(mut x) = stack.pop() {
            match &mut x {
                Jv::Array(a) => stack.append(a),
                Jv::Object(p) => stack.extend(std::mem::take(p).into_iter().map(|x| x.1)),
                _ => {}
            }
        }
    }
}

/// A `jbvDatetime` value.
#[derive(Clone, Debug, PartialEq)]
pub struct Datetime {
    /// DATE, TIME, TIMETZ, TIMESTAMP or TIMESTAMPTZ.
    pub typ: Oid,
    pub typmod: i32,
    pub value: Datum,
    /// The zone offset (seconds west) a timestamptz is shown in.
    pub tz: i32,
}

const JENTRY_OFFLENMASK: u32 = 0x0FFF_FFFF;
const JENTRY_TYPEMASK: u32 = 0x7000_0000;
const JENTRY_HAS_OFF: u32 = 0x8000_0000;
const JENTRY_ISSTRING: u32 = 0x0000_0000;
const JENTRY_ISNUMERIC: u32 = 0x1000_0000;
const JENTRY_ISBOOL_FALSE: u32 = 0x2000_0000;
const JENTRY_ISBOOL_TRUE: u32 = 0x3000_0000;
const JENTRY_ISNULL: u32 = 0x4000_0000;
const JENTRY_ISCONTAINER: u32 = 0x5000_0000;
const JB_OFFSET_STRIDE: usize = 32;
const JB_CMASK: u32 = 0x0FFF_FFFF;
pub const JB_FSCALAR: u32 = 0x1000_0000;
pub const JB_FOBJECT: u32 = 0x2000_0000;
pub const JB_FARRAY: u32 = 0x4000_0000;

impl Jv {
    pub fn is_scalar(&self) -> bool {
        !matches!(self, Jv::Array(_) | Jv::Object(_))
    }
    pub fn string(s: impl Into<String>) -> Jv {
        Jv::String(s.into())
    }

    /// `JsonbTypeName`.
    pub fn type_name(&self) -> &'static str {
        match self {
            Jv::Object(_) => "object",
            Jv::Array(_) => "array",
            Jv::Numeric(_) => "number",
            Jv::String(_) => "string",
            Jv::Bool(_) => "boolean",
            Jv::Null => "null",
            Jv::Datetime(d) => match d.typ {
                typoid::DATE => "date",
                typoid::TIME => "time without time zone",
                typoid::TIMETZ => "time with time zone",
                typoid::TIMESTAMP => "timestamp without time zone",
                _ => "timestamp with time zone",
            },
        }
    }

    /// The `jbvType` code, which orders values of different types.
    fn type_code(&self) -> u8 {
        match self {
            Jv::Null => 0,
            Jv::String(_) => 1,
            Jv::Numeric(_) => 2,
            Jv::Bool(_) => 3,
            Jv::Array(_) => 0x10,
            Jv::Object(_) => 0x11,
            Jv::Datetime(_) => 0x20,
        }
    }

    /// `getKeyJsonValueFromContainer`.
    pub fn get_key(&self, key: &str) -> Option<&Jv> {
        let Jv::Object(p) = self else { return None };
        // Keys are in the database encoding's order (key_cmp): UTF8's unless
        // some are non-ASCII in another encoding, so a miss looks on.
        // ponytail: linear on a miss; pass the encoding in if that is slow
        let i = (p.binary_search_by(|(k, _)| key_cmp(k, key, "UTF8")).ok())
            .or_else(|| p.iter().position(|(k, _)| k == key))?;
        Some(&p[i].1)
    }
}

/// `lengthCompareJsonbString`: the storage order of keys, by their bytes in
/// database encoding `enc` (P1-350e).
pub fn key_cmp(a: &str, b: &str, enc: &str) -> Ordering {
    if crate::mb::stored_differently(enc) && !(a.is_ascii() && b.is_ascii()) {
        let st = |s: &str| crate::mb::to_server(enc, s.as_bytes()).unwrap_or_else(|_| s.into());
        let (x, y) = (st(a), st(b));
        return x.len().cmp(&y.len()).then_with(|| x.cmp(&y));
    }
    a.len()
        .cmp(&b.len())
        .then_with(|| a.as_bytes().cmp(b.as_bytes()))
}

/// `uniqueifyJsonbObject`: sort the pairs by key, keep the last of each
/// duplicate, optionally drop null values.
pub fn uniqueify(
    mut pairs: Vec<(String, Jv)>,
    unique_keys: bool,
    skip_nulls: bool,
    enc: &str,
) -> Result<Vec<(String, Jv)>> {
    let n = pairs.len();
    let mut has_non_uniq = false;
    if n > 1 {
        let mut idx: Vec<(usize, (String, Jv))> = pairs.into_iter().enumerate().collect();
        idx.sort_by(|a, b| {
            let r = key_cmp(&a.1.0, &b.1.0, enc);
            if r == Ordering::Equal {
                has_non_uniq = true;
                b.0.cmp(&a.0)
            } else {
                r
            }
        });
        pairs = idx.into_iter().map(|p| p.1).collect();
    }
    if has_non_uniq && unique_keys {
        return Err(error!(
            sqlstate::DUPLICATE_JSON_OBJECT_KEY_VALUE,
            "duplicate JSON object key value"
        ));
    }
    if has_non_uniq || skip_nulls {
        let mut out: Vec<(String, Jv)> = Vec::with_capacity(pairs.len());
        for p in pairs {
            if out.last().is_some_and(|l| l.0 == p.0) {
                continue;
            }
            if skip_nulls && p.1 == Jv::Null {
                continue;
            }
            out.push(p);
        }
        return Ok(out);
    }
    Ok(pairs)
}

// ---- building (pushJsonbValue) -------------------------------------------

#[derive(Clone)]
enum Frame {
    Array(Vec<Jv>),
    Object {
        pairs: Vec<(String, Jv)>,
        key: Option<String>,
        unique_keys: bool,
        skip_nulls: bool,
    },
}

/// `JsonbInState`: builds a value from begin/key/value/end calls.
#[derive(Clone)]
pub struct Builder {
    stack: Vec<Frame>,
    pub result: Option<Jv>,
    /// Applies to objects begun from now on.
    pub unique_keys: bool,
    pub skip_nulls: bool,
    /// The database encoding, which orders object keys ([`key_cmp`]).
    pub enc: &'static str,
}

impl Builder {
    /// A builder for a database of encoding `enc`.
    pub fn new(enc: &'static str) -> Builder {
        Builder {
            stack: Vec::new(),
            result: None,
            unique_keys: false,
            skip_nulls: false,
            enc,
        }
    }
    pub fn depth(&self) -> usize {
        self.stack.len()
    }
    pub fn begin_array(&mut self) {
        self.stack.push(Frame::Array(vec![]));
    }
    pub fn begin_object(&mut self) {
        self.stack.push(Frame::Object {
            pairs: vec![],
            key: None,
            unique_keys: self.unique_keys,
            skip_nulls: self.skip_nulls,
        });
    }
    /// `WJB_BEGIN_OBJECT` with this object's own unique/skip-nulls flags.
    pub fn begin_object_with(&mut self, unique_keys: bool, skip_nulls: bool) {
        self.stack.push(Frame::Object {
            pairs: vec![],
            key: None,
            unique_keys,
            skip_nulls,
        });
    }
    /// The value as if every open container were closed now.
    pub fn snapshot(&self) -> Result<Jv> {
        let mut b = Builder {
            stack: self.stack.clone(),
            result: self.result.clone(),
            unique_keys: false,
            skip_nulls: false,
            enc: self.enc,
        };
        while !b.stack.is_empty() {
            b.end()?;
        }
        Ok(b.into_result())
    }
    pub fn key(&mut self, k: String) {
        if let Some(Frame::Object { key, .. }) = self.stack.last_mut() {
            *key = Some(k);
        }
    }
    /// A value (WJB_VALUE / WJB_ELEM, or the whole result at top level).
    /// A container value is taken as is (objects in it are already
    /// unique).
    pub fn value(&mut self, v: Jv) {
        match self.stack.last_mut() {
            None => self.result = Some(v),
            Some(Frame::Array(a)) => a.push(v),
            Some(Frame::Object { pairs, key, .. }) => {
                pairs.push((key.take().unwrap_or_default(), v));
            }
        }
    }
    pub fn end(&mut self) -> Result<()> {
        let v = match self.stack.pop() {
            Some(Frame::Array(a)) => Jv::Array(a),
            Some(Frame::Object {
                pairs,
                unique_keys,
                skip_nulls,
                ..
            }) => Jv::Object(uniqueify(pairs, unique_keys, skip_nulls, self.enc)?),
            None => return Ok(()),
        };
        self.value(v);
        Ok(())
    }
    /// The value being built at the innermost level is an object.
    pub fn in_object(&self) -> bool {
        matches!(self.stack.last(), Some(Frame::Object { .. }))
    }
    pub fn into_result(self) -> Jv {
        self.result.unwrap_or(Jv::Null)
    }
}

/// `checkStringLen`.
pub fn check_string_len(len: usize) -> Result<()> {
    if len > JENTRY_OFFLENMASK as usize {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "string too long to represent as jsonb string"
        )
        .detail(
            "Due to an implementation restriction, jsonb strings cannot exceed %d bytes.",
            args![JENTRY_OFFLENMASK as i32],
        ));
    }
    Ok(())
}

/// The jsonb_in semantic actions.
struct InSem {
    b: Builder,
}

impl Sem for InSem {
    fn object_start(&mut self, _: &Lexer) -> Result<()> {
        self.b.begin_object();
        Ok(())
    }
    fn object_end(&mut self, _: &Lexer) -> Result<()> {
        self.b.end()
    }
    fn array_start(&mut self, _: &Lexer) -> Result<()> {
        self.b.begin_array();
        Ok(())
    }
    fn array_end(&mut self, _: &Lexer) -> Result<()> {
        self.b.end()
    }
    fn object_field_start(&mut self, _: &Lexer, fname: &str, _: bool) -> Result<()> {
        check_string_len(fname.len())?;
        self.b.key(fname.to_string());
        Ok(())
    }
    fn scalar(&mut self, _: &Lexer, token: Option<String>, tt: Tok) -> Result<()> {
        let token = token.unwrap_or_default();
        let v = match tt {
            Tok::String => {
                check_string_len(token.len())?;
                Jv::String(token)
            }
            Tok::Number => Jv::Numeric(crate::numeric_in(&token, -1)?),
            Tok::True => Jv::Bool(true),
            Tok::False => Jv::Bool(false),
            _ => Jv::Null,
        };
        self.b.value(v);
        Ok(())
    }
}

/// Parses JSON text into a jsonb value (`jsonb_from_cstring`).
pub fn parse(s: &str, unique_keys: bool, max_stack_kb: i32, enc: &'static str) -> Result<Jv> {
    let mut lex = Lexer::with_depth(s, true, max_stack_kb);
    let mut sem = InSem {
        b: Builder {
            unique_keys,
            ..Builder::new(enc)
        },
    };
    lex::parse_or_error(&mut lex, &mut sem)?;
    Ok(sem.b.into_result())
}

// ---- encoding (convertToJsonb) -------------------------------------------

fn pad_to_int(buf: &mut Vec<u8>) -> u32 {
    let pad = (4 - buf.len() % 4) % 4;
    buf.resize(buf.len() + pad, 0);
    pad as u32
}

fn too_big(what: &'static str) -> PgError {
    if what == "array" {
        error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "total size of jsonb array elements exceeds the maximum of %d bytes",
            JENTRY_OFFLENMASK as i32
        )
    } else {
        error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "total size of jsonb object elements exceeds the maximum of %d bytes",
            JENTRY_OFFLENMASK as i32
        )
    }
}

/// `convertJsonbScalar`: appends the value's data, returns its JEntry.
fn encode_scalar(buf: &mut Vec<u8>, v: &Jv, sc: Sc) -> u32 {
    match v {
        Jv::Null => JENTRY_ISNULL,
        Jv::String(s) => {
            let n = buf.len();
            match sc {
                Some(f) => buf.extend_from_slice(&f(s)),
                None => buf.extend_from_slice(s.as_bytes()),
            }
            (buf.len() - n) as u32
        }
        Jv::Numeric(n) => {
            let pad = pad_to_int(buf);
            let len = n.len() + 4;
            buf.extend_from_slice(&((len as u32) << 2).to_le_bytes());
            buf.extend_from_slice(n);
            JENTRY_ISNUMERIC | (pad + len as u32)
        }
        Jv::Bool(b) => {
            if *b {
                JENTRY_ISBOOL_TRUE
            } else {
                JENTRY_ISBOOL_FALSE
            }
        }
        Jv::Datetime(d) => {
            // ponytail: encodes with the default session settings; jsonpath
            // results carry their zone in `tz`.
            let s = crate::json::encode_datetime(
                &d.value,
                d.typ,
                Some(d.tz),
                &crate::DateTimeConfig::default(),
            )
            .unwrap_or_default();
            buf.extend_from_slice(s.as_bytes());
            s.len() as u32
        }
        _ => unreachable!(),
    }
}

fn encode_value(buf: &mut Vec<u8>, v: &Jv, raw_scalar: bool, sc: Sc) -> Result<u32> {
    match v {
        Jv::Array(elems) => encode_container(buf, elems.iter(), None, raw_scalar, sc),
        Jv::Object(pairs) => {
            let keys: Vec<Jv> = pairs.iter().map(|p| Jv::String(p.0.clone())).collect();
            encode_container(buf, pairs.iter().map(|p| &p.1), Some(&keys), false, sc)
        }
        _ => Ok(encode_scalar(buf, v, sc)),
    }
}

/// `convertJsonbArray` / `convertJsonbObject` (`keys` given).
fn encode_container<'a>(
    buf: &mut Vec<u8>,
    vals: impl ExactSizeIterator<Item = &'a Jv>,
    keys: Option<&[Jv]>,
    raw_scalar: bool,
    sc: Sc,
) -> Result<u32> {
    let is_obj = keys.is_some();
    let keys = keys.unwrap_or(&[]);
    let base = buf.len();
    pad_to_int(buf);
    let n = vals.len();
    let what = if is_obj { "object" } else { "array" };
    let mut header = n as u32 | if is_obj { JB_FOBJECT } else { JB_FARRAY };
    if raw_scalar {
        header |= JB_FSCALAR;
    }
    buf.extend_from_slice(&header.to_le_bytes());
    let mut jentry_off = buf.len();
    buf.resize(buf.len() + 4 * (n + keys.len()), 0);
    let mut totallen: u32 = 0;
    let mut put = |buf: &mut Vec<u8>, meta: u32, i: usize, totallen: &mut u32| -> Result<()> {
        let len = meta & JENTRY_OFFLENMASK;
        *totallen += len;
        if *totallen > JENTRY_OFFLENMASK {
            return Err(too_big(what));
        }
        let meta = if i.is_multiple_of(JB_OFFSET_STRIDE) {
            (meta & JENTRY_TYPEMASK) | *totallen | JENTRY_HAS_OFF
        } else {
            meta
        };
        buf[jentry_off..jentry_off + 4].copy_from_slice(&meta.to_le_bytes());
        jentry_off += 4;
        Ok(())
    };
    for (i, k) in keys.iter().enumerate() {
        let meta = encode_scalar(buf, k, sc);
        put(buf, meta, i, &mut totallen)?;
    }
    for (i, v) in vals.enumerate() {
        let meta = encode_value(buf, v, false, sc)?;
        put(buf, meta, i + keys.len(), &mut totallen)?;
    }
    let total = buf.len() - base;
    if total > JENTRY_OFFLENMASK as usize {
        return Err(too_big(what));
    }
    Ok(JENTRY_ISCONTAINER | total as u32)
}

/// The nesting depth of a value (iterative).
pub fn depth(v: &Jv) -> usize {
    let mut max = 0;
    let mut stack = vec![(v, 1usize)];
    while let Some((x, d)) = stack.pop() {
        max = max.max(d);
        match x {
            Jv::Array(a) => stack.extend(a.iter().map(|e| (e, d + 1))),
            Jv::Object(p) => stack.extend(p.iter().map(|e| (&e.1, d + 1))),
            _ => {}
        }
    }
    max
}

/// A datum this big may nest deeper than the caller's stack allows
/// (each level takes at least 8 bytes).
pub(crate) fn deep_bytes(n: usize) -> bool {
    n > 8 * crate::json::lex::SHALLOW
}

/// `JsonbValueToJsonb`: the datum bytes (without varlena header).
pub fn encode(v: &Jv) -> Result<Vec<u8>> {
    encode_sc(v, None)
}

/// How string bytes are written (the database encoding's, P1-350).
type Sc<'a> = Option<&'a (dyn Fn(&str) -> Vec<u8> + Sync)>;

fn encode_sc(v: &Jv, sc: Sc) -> Result<Vec<u8>> {
    let deep = depth(v) > crate::json::lex::SHALLOW;
    crate::json::lex::maybe_deep(deep, || encode_shallow(v, sc))
}

fn encode_shallow(v: &Jv, sc: Sc) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    if v.is_scalar() {
        encode_container(&mut buf, std::iter::once(v), None, true, sc)?;
    } else {
        encode_value(&mut buf, v, false, sc)?;
    }
    Ok(buf)
}

/// [`encode`] as a datum.
pub fn to_datum(v: &Jv) -> Result<Datum> {
    Ok(Datum::from_bytes(encode(v)?))
}

// ---- decoding ------------------------------------------------------------

fn corrupt() -> PgError {
    error!(sqlstate::DATA_CORRUPTED, "invalid jsonb value")
}

fn rd_u32(b: &[u8], at: usize) -> Result<u32> {
    b.get(at..at + 4)
        .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
        .ok_or_else(corrupt)
}

type Dc<'a> = Option<&'a (dyn Fn(&[u8]) -> Result<String> + Sync)>;

/// The container at `b[0..]` (4-byte aligned relative to the datum).
fn decode_container(b: &[u8], base: usize) -> Result<Jv> {
    decode_container_with(b, base, None)
}

/// `dc`: converts string bytes to UTF8 (stored in another encoding).
fn decode_container_with(b: &[u8], base: usize, dc: Dc) -> Result<Jv> {
    let header = rd_u32(b, base)?;
    let n = (header & JB_CMASK) as usize;
    let is_obj = header & JB_FOBJECT != 0;
    let nent = if is_obj { 2 * n } else { n };
    let children = base + 4;
    let data = children + 4 * nent;
    let mut ents = Vec::with_capacity(nent);
    for i in 0..nent {
        ents.push(rd_u32(b, children + 4 * i)?);
    }
    let mut out = Vec::with_capacity(nent);
    let mut off: usize = 0;
    for &je in &ents {
        let end = if je & JENTRY_HAS_OFF != 0 {
            (je & JENTRY_OFFLENMASK) as usize
        } else {
            off + (je & JENTRY_OFFLENMASK) as usize
        };
        let start = data + off;
        let stop = data + end;
        if stop > b.len() || start > stop {
            return Err(corrupt());
        }
        let v = match je & JENTRY_TYPEMASK {
            JENTRY_ISNULL => Jv::Null,
            JENTRY_ISSTRING => Jv::String(match dc {
                Some(f) => f(&b[start..stop])?,
                None => String::from_utf8(b[start..stop].to_vec()).map_err(|_| corrupt())?,
            }),
            JENTRY_ISNUMERIC => {
                let a = data + off.next_multiple_of(4);
                let len = (rd_u32(b, a)? >> 2) as usize;
                if a + len > b.len() || len < 4 {
                    return Err(corrupt());
                }
                Jv::Numeric(b[a + 4..a + len].to_vec())
            }
            JENTRY_ISBOOL_TRUE => Jv::Bool(true),
            JENTRY_ISBOOL_FALSE => Jv::Bool(false),
            JENTRY_ISCONTAINER => decode_container_with(b, data + off.next_multiple_of(4), dc)?,
            _ => return Err(corrupt()),
        };
        out.push(v);
        off = end;
    }
    if is_obj {
        let vals = out.split_off(n);
        let pairs = out
            .into_iter()
            .zip(vals)
            .map(|(k, v)| match &k {
                Jv::String(s) => Ok((s.clone(), v)),
                _ => Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unexpected jsonb type as object key"
                )),
            })
            .collect::<Result<_>>()?;
        Ok(Jv::Object(pairs))
    } else if header & JB_FSCALAR != 0 && n == 1 {
        Ok(out.pop().unwrap())
    } else {
        Ok(Jv::Array(out))
    }
}

/// jsonb datum bytes with strings and keys passed through `to` (UTF8 to the
/// database encoding's bytes; an error if unrepresentable), or, `!disk`, the
/// bytes in that encoding back to UTF8 through `from`. Keys are re-sorted
/// since (length, bytes) order depends on the encoding (P1-350).
pub fn transcode(
    b: &[u8],
    disk: bool,
    to: &(dyn Fn(&str) -> Result<Vec<u8>> + Sync),
    from: &(dyn Fn(&[u8]) -> Result<String> + Sync),
) -> Result<Vec<u8>> {
    fn sort(v: &mut Jv, lt: &dyn Fn(&str, &str) -> Ordering) {
        match v {
            Jv::Array(a) => a.iter_mut().for_each(|x| sort(x, lt)),
            Jv::Object(p) => {
                p.iter_mut().for_each(|x| sort(&mut x.1, lt));
                p.sort_by(|x, y| lt(&x.0, &y.0));
            }
            _ => {}
        }
    }
    let deep = deep_bytes(b.len());
    let mut v = crate::json::lex::maybe_deep(deep, || {
        decode_container_with(b, 0, (!disk).then_some(from))
    })?;
    if !disk {
        // keys stay in the stored (length, bytes) order, the in-memory one
        return encode(&v);
    }
    let err = std::sync::Mutex::new(None);
    let conv = |s: &str| {
        to(s).unwrap_or_else(|e| {
            err.lock().unwrap().get_or_insert(e);
            Vec::new()
        })
    };
    // keys in the database encoding's (length, bytes) order
    let bytes = |s: &str| to(s).unwrap_or_default();
    sort(&mut v, &|x, y| {
        let (x, y) = (bytes(x), bytes(y));
        x.len().cmp(&y.len()).then_with(|| x.cmp(&y))
    });
    let out = encode_sc(&v, Some(&conv))?;
    err.into_inner().unwrap().map_or(Ok(out), Err)
}

/// `v` as a database storing text in another encoding compares and hashes
/// it (P1-350b): each string holds its stored bytes `to(s)`, one char per
/// byte (U+0000..U+00FF order like the bytes; [`jsonb_hash_image`] hashes
/// the bytes), object keys in the stored (length, bytes) order.
pub fn stored_image(v: &Jv, to: &dyn Fn(&str) -> Result<Vec<u8>>) -> Result<Jv> {
    let img = |x: &str| -> Result<(usize, String)> {
        let b = to(x)?;
        Ok((b.len(), b.iter().map(|&c| c as char).collect()))
    };
    Ok(match v {
        Jv::String(x) => Jv::String(img(x)?.1),
        Jv::Array(a) => Jv::Array(
            a.iter()
                .map(|e| stored_image(e, to))
                .collect::<Result<_>>()?,
        ),
        Jv::Object(p) => {
            let mut q = (p.iter())
                .map(|(k, e)| Ok((img(k)?, stored_image(e, to)?)))
                .collect::<Result<Vec<_>>>()?;
            q.sort_by(|a, b| a.0.cmp(&b.0));
            Jv::Object(q.into_iter().map(|((_, k), e)| (k, e)).collect())
        }
        o => o.clone(),
    })
}

/// Decodes datum bytes; a raw scalar comes back as the scalar.
pub fn decode(b: &[u8]) -> Result<Jv> {
    crate::json::lex::maybe_deep(deep_bytes(b.len()), || decode_container(b, 0))
}

/// [`decode`] of a datum.
pub fn from_datum(d: &Datum) -> Result<Jv> {
    decode(d.as_bytes())
}

/// The root header flags of datum bytes.
pub fn root_header(b: &[u8]) -> u32 {
    b.get(..4)
        .map_or(0, |w| u32::from_le_bytes(w.try_into().unwrap()))
}

// ---- output (JsonbToCStringWorker) ---------------------------------------

/// `jsonb_put_escaped_value`.
fn put_scalar(out: &mut String, v: &Jv) {
    match v {
        Jv::Null => out.push_str("null"),
        Jv::String(s) => lex::escape_json(out, s),
        Jv::Numeric(n) => out.push_str(&crate::numeric_out(n)),
        Jv::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Jv::Datetime(d) => {
            let s = crate::json::encode_datetime(
                &d.value,
                d.typ,
                Some(d.tz),
                &crate::DateTimeConfig::default(),
            )
            .unwrap_or_default();
            lex::escape_json(out, &s)
        }
        _ => {}
    }
}

struct Printer {
    out: String,
    first: bool,
    level: usize,
    ispaces: usize,
    use_indent: bool,
    indent: bool,
    raw_scalar: bool,
    last_was_key: bool,
}

impl Printer {
    fn add_indent(&mut self, on: bool, level: usize) {
        if on {
            self.out.push('\n');
            for _ in 0..level * 4 {
                self.out.push(' ');
            }
        }
    }
    fn comma(&mut self) {
        if !self.first {
            self.out.push_str(&", "[..self.ispaces]);
        }
    }
    /// End of one iteration of the C loop.
    fn step(&mut self, redo: bool) {
        self.use_indent = self.indent;
        self.last_was_key = redo;
    }
    fn begin_array(&mut self, raw: bool) {
        self.comma();
        if !raw {
            self.add_indent(self.use_indent && !self.last_was_key, self.level);
            self.out.push('[');
        } else {
            self.raw_scalar = true;
        }
        self.first = true;
        self.level += 1;
        self.step(false);
    }
    fn begin_object(&mut self) {
        self.comma();
        self.add_indent(self.use_indent && !self.last_was_key, self.level);
        self.out.push('{');
        self.first = true;
        self.level += 1;
        self.step(false);
    }
    fn end_array(&mut self) {
        self.level -= 1;
        if !self.raw_scalar {
            self.add_indent(self.use_indent, self.level);
            self.out.push(']');
        }
        self.first = false;
        self.step(false);
    }
    fn end_object(&mut self) {
        self.level -= 1;
        self.add_indent(self.use_indent, self.level);
        self.out.push('}');
        self.first = false;
        self.step(false);
    }
    fn elem(&mut self, v: &Jv) {
        self.comma();
        self.first = false;
        if !self.raw_scalar {
            self.add_indent(self.use_indent, self.level);
        }
        put_scalar(&mut self.out, v);
        self.step(false);
    }
    fn walk(&mut self, v: &Jv, raw: bool) {
        match v {
            Jv::Array(a) => {
                self.begin_array(raw);
                for e in a {
                    if e.is_scalar() {
                        self.elem(e);
                    } else {
                        self.walk(e, false);
                    }
                }
                self.end_array();
            }
            Jv::Object(p) => {
                self.begin_object();
                for (k, val) in p {
                    // WJB_KEY, with its scalar value in the same step
                    self.comma();
                    self.first = true;
                    self.add_indent(self.use_indent, self.level);
                    lex::escape_json(&mut self.out, k);
                    self.out.push_str(": ");
                    if val.is_scalar() {
                        self.first = false;
                        put_scalar(&mut self.out, val);
                        self.step(false);
                    } else {
                        self.step(true);
                        self.walk(val, false);
                    }
                }
                self.end_object();
            }
            s => {
                // a raw scalar root
                self.begin_array(true);
                self.elem(s);
                self.end_array();
            }
        }
    }
}

fn to_cstring(v: &Jv, indent: bool) -> String {
    let deep = depth(v) > crate::json::lex::SHALLOW;
    crate::json::lex::maybe_deep(deep, || to_cstring_shallow(v, indent))
}

fn to_cstring_shallow(v: &Jv, indent: bool) -> String {
    let mut p = Printer {
        out: String::new(),
        first: true,
        level: 0,
        ispaces: if indent { 1 } else { 2 },
        use_indent: false,
        indent,
        raw_scalar: false,
        last_was_key: false,
    };
    p.walk(v, false);
    p.out
}

/// `JsonbToCString`.
pub fn to_string(v: &Jv) -> String {
    to_cstring(v, false)
}

/// `JsonbToCStringIndent` (`jsonb_pretty`).
pub fn to_string_indent(v: &Jv) -> String {
    to_cstring(v, true)
}

// ---- comparison and hashing ----------------------------------------------

/// `compareJsonbScalarValue` (C collation: strings give the raw `memcmp`
/// difference, like stock on macOS).
fn cmp_scalar(a: &Jv, b: &Jv, sb: Sb) -> i32 {
    match (a, b) {
        (Jv::String(x), Jv::String(y)) => crate::memcmp(&sb(x), &sb(y)),
        (Jv::Numeric(x), Jv::Numeric(y)) => crate::numeric_cmp(x, y) as i32,
        (Jv::Bool(x), Jv::Bool(y)) => x.cmp(y) as i32,
        _ => 0,
    }
}

fn sign(a: usize, b: usize) -> i32 {
    if a > b { 1 } else { -1 }
}

fn cmp_value(a: &Jv, araw: bool, b: &Jv, braw: bool, sb: Sb) -> i32 {
    let (ta, tb) = (a.type_code(), b.type_code());
    if ta != tb {
        return if ta > tb { 1 } else { -1 };
    }
    match (a, b) {
        (Jv::Array(x), Jv::Array(y)) => {
            let mut res = 0;
            if araw != braw {
                res = if araw { -1 } else { 1 };
            }
            if x.len() != y.len() {
                res = sign(x.len(), y.len());
            }
            if res != 0 {
                return res;
            }
            for (e, f) in x.iter().zip(y) {
                let r = cmp_value(e, false, f, false, sb);
                if r != 0 {
                    return r;
                }
            }
            0
        }
        (Jv::Object(x), Jv::Object(y)) => {
            if x.len() != y.len() {
                return sign(x.len(), y.len());
            }
            for ((k1, v1), (k2, v2)) in x.iter().zip(y) {
                let r = crate::memcmp(&sb(k1), &sb(k2));
                if r != 0 {
                    return r;
                }
                let r = cmp_value(v1, false, v2, false, sb);
                if r != 0 {
                    return r;
                }
            }
            0
        }
        _ => cmp_scalar(a, b, sb),
    }
}

fn wrap_raw(v: &Jv) -> (std::borrow::Cow<'_, Jv>, bool) {
    if v.is_scalar() {
        (std::borrow::Cow::Owned(Jv::Array(vec![v.clone()])), true)
    } else {
        (std::borrow::Cow::Borrowed(v), false)
    }
}

/// `compareJsonbContainers` of two root values (`jsonb_cmp`'s result).
pub fn compare_int(a: &Jv, b: &Jv) -> i32 {
    deep2(a, b, || compare_shallow(a, b, &as_is))
}

/// [`compare_int`] of two [`stored_image`]s.
pub fn compare_int_image(a: &Jv, b: &Jv) -> i32 {
    deep2(a, b, || compare_shallow(a, b, &image_bytes))
}

/// `f` on a big stack if either value nests deeply.
fn deep2<T: Send>(a: &Jv, b: &Jv, f: impl FnOnce() -> T + Send) -> T {
    let deep = depth(a).max(depth(b)) > crate::json::lex::SHALLOW;
    crate::json::lex::maybe_deep(deep, f)
}

fn compare_shallow(a: &Jv, b: &Jv, sb: Sb) -> i32 {
    let (a, ar) = wrap_raw(a);
    let (b, br) = wrap_raw(b);
    cmp_value(&a, ar, &b, br, sb)
}

/// [`compare_int`] as an ordering.
pub fn compare(a: &Jv, b: &Jv) -> Ordering {
    compare_int(a, b).cmp(&0)
}

/// `equalsJsonbScalarValue`.
pub fn scalar_eq(a: &Jv, b: &Jv) -> bool {
    match (a, b) {
        (Jv::Null, Jv::Null) => true,
        (Jv::String(x), Jv::String(y)) => x == y,
        (Jv::Numeric(x), Jv::Numeric(y)) => crate::numeric_cmp(x, y) == Ordering::Equal,
        (Jv::Bool(x), Jv::Bool(y)) => x == y,
        _ => false,
    }
}

/// The bytes of a string as hashed: as is, or those of a [`stored_image`].
type Sb<'a> = &'a dyn Fn(&str) -> std::borrow::Cow<'_, [u8]>;

fn as_is(s: &str) -> std::borrow::Cow<'_, [u8]> {
    s.as_bytes().into()
}

fn image_bytes(s: &str) -> std::borrow::Cow<'_, [u8]> {
    s.chars().map(|c| c as u8).collect::<Vec<u8>>().into()
}

/// `JsonbHashScalarValue`.
pub fn hash_scalar(v: &Jv, hash: &mut u32) {
    hash_scalar_sb(v, hash, &as_is)
}

/// [`hash_scalar`] of the bytes a database storing text in `enc` has (P1-350d).
pub fn hash_scalar_enc(v: &Jv, hash: &mut u32, enc: &str) {
    hash_scalar_sb(
        v,
        hash,
        &|s| match crate::mb::to_server(enc, s.as_bytes()) {
            Ok(b) => b.into(),
            Err(_) => s.as_bytes().into(),
        },
    )
}

fn hash_scalar_sb(v: &Jv, hash: &mut u32, sb: Sb) {
    let tmp = match v {
        Jv::Null => 0x01,
        Jv::String(s) => hashfn::hash_bytes(&sb(s)),
        Jv::Numeric(n) => crate::hash_numeric(n) as u32,
        Jv::Bool(b) => {
            if *b {
                0x02
            } else {
                0x04
            }
        }
        _ => 0,
    };
    *hash = hash.rotate_left(1) ^ tmp;
}

fn hash_scalar_ext(v: &Jv, hash: &mut u64, seed: u64, sb: Sb) {
    let tmp = match v {
        Jv::Null => seed.wrapping_add(0x01),
        Jv::String(s) => hashfn::hash_bytes_extended(&sb(s), seed),
        Jv::Numeric(n) => crate::hash_numeric_extended(n, seed as i64) as u64,
        Jv::Bool(b) => {
            if seed != 0 {
                hashfn::hash_bytes_extended(&(*b as u32).to_le_bytes(), seed)
            } else if *b {
                0x02
            } else {
                0x04
            }
        }
        _ => 0,
    };
    // ROTATE_HIGH_AND_LOW_32BITS
    let h = *hash;
    let rot = ((h << 1) & 0xffff_fffe_ffff_fffe) | ((h >> 31) & 0x0000_0001_0000_0001);
    *hash = rot ^ tmp;
}

fn hash_walk(v: &Jv, hash: &mut u32, sb: Sb) {
    match v {
        Jv::Array(a) => {
            *hash ^= JB_FARRAY;
            for e in a {
                hash_walk(e, hash, sb);
            }
        }
        Jv::Object(p) => {
            *hash ^= JB_FOBJECT;
            for (k, val) in p {
                hash_scalar_sb(&Jv::String(k.clone()), hash, sb);
                hash_walk(val, hash, sb);
            }
        }
        s => hash_scalar_sb(s, hash, sb),
    }
}

fn hash_walk_ext(v: &Jv, hash: &mut u64, seed: u64, sb: Sb) {
    match v {
        Jv::Array(a) => {
            *hash ^= ((JB_FARRAY as u64) << 32) | JB_FARRAY as u64;
            for e in a {
                hash_walk_ext(e, hash, seed, sb);
            }
        }
        Jv::Object(p) => {
            *hash ^= ((JB_FOBJECT as u64) << 32) | JB_FOBJECT as u64;
            for (k, val) in p {
                hash_scalar_ext(&Jv::String(k.clone()), hash, seed, sb);
                hash_walk_ext(val, hash, seed, sb);
            }
        }
        s => hash_scalar_ext(s, hash, seed, sb),
    }
}

fn root_count(v: &Jv) -> usize {
    match v {
        Jv::Array(a) => a.len(),
        Jv::Object(p) => p.len(),
        _ => 1,
    }
}

/// `jsonb_hash`.
pub fn jsonb_hash(v: &Jv) -> i32 {
    deep2(v, &Jv::Null, || hash_shallow(v, &as_is))
}

/// `jsonb_hash` of a [`stored_image`]: of the stored bytes.
pub fn jsonb_hash_image(v: &Jv) -> i32 {
    deep2(v, &Jv::Null, || hash_shallow(v, &image_bytes))
}

fn hash_shallow(v: &Jv, sb: Sb) -> i32 {
    if root_count(v) == 0 {
        return 0;
    }
    let mut h = 0u32;
    let (w, _) = wrap_raw(v);
    hash_walk(&w, &mut h, sb);
    h as i32
}

/// `jsonb_hash_extended`.
pub fn jsonb_hash_extended(v: &Jv, seed: i64) -> i64 {
    deep2(v, &Jv::Null, || hash_ext_shallow(v, seed, &as_is))
}

/// `jsonb_hash_extended` of a [`stored_image`].
pub fn jsonb_hash_extended_image(v: &Jv, seed: i64) -> i64 {
    deep2(v, &Jv::Null, || hash_ext_shallow(v, seed, &image_bytes))
}

fn hash_ext_shallow(v: &Jv, seed: i64, sb: Sb) -> i64 {
    if root_count(v) == 0 {
        return seed;
    }
    let mut h = 0u64;
    let (w, _) = wrap_raw(v);
    hash_walk_ext(&w, &mut h, seed as u64, sb);
    h as i64
}

// ---- containment (JsonbDeepContains) -------------------------------------

fn deep_contains(val: &Jv, vraw: bool, cont: &Jv, craw: bool) -> bool {
    match (val, cont) {
        (Jv::Object(lhs), Jv::Object(rhs)) => {
            if lhs.len() < rhs.len() {
                return false;
            }
            for (k, cv) in rhs {
                let Some(lv) = val.get_key(k) else {
                    return false;
                };
                let _ = lhs;
                match (lv.is_scalar(), cv.is_scalar()) {
                    (true, true) => {
                        if lv.type_code() != cv.type_code() || !scalar_eq(lv, cv) {
                            return false;
                        }
                    }
                    (false, false) => {
                        if !deep_contains(lv, false, cv, false) {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
            true
        }
        (Jv::Array(lhs), Jv::Array(rhs)) => {
            if vraw && !craw {
                return false;
            }
            let lconts: Vec<&Jv> = lhs.iter().filter(|e| !e.is_scalar()).collect();
            for c in rhs {
                if c.is_scalar() {
                    if !lhs
                        .iter()
                        .any(|e| e.type_code() == c.type_code() && scalar_eq(e, c))
                    {
                        return false;
                    }
                } else {
                    if lconts.is_empty() {
                        return false;
                    }
                    if !lconts.iter().any(|l| deep_contains(l, false, c, false)) {
                        return false;
                    }
                }
            }
            true
        }
        _ => false,
    }
}

/// `jsonb_contains`: `a @> b`.
pub fn contains(a: &Jv, b: &Jv) -> bool {
    deep2(a, b, || contains_shallow(a, b))
}

fn contains_shallow(a: &Jv, b: &Jv) -> bool {
    if matches!(a, Jv::Object(_)) != matches!(b, Jv::Object(_)) {
        return false;
    }
    let (a, ar) = wrap_raw(a);
    let (b, br) = wrap_raw(b);
    deep_contains(&a, ar, &b, br)
}

/// `findJsonbValueFromContainer(JB_FOBJECT | JB_FARRAY)` for a string:
/// a key of an object or a string element of an array (`?`).
pub fn exists(v: &Jv, key: &str) -> bool {
    match v {
        Jv::Object(_) => v.get_key(key).is_some(),
        Jv::Array(a) => a.iter().any(|e| matches!(e, Jv::String(s) if s == key)),
        Jv::String(s) => s == key,
        _ => false,
    }
}

// ---- type I/O ------------------------------------------------------------

/// `jsonb_in`.
pub fn jsonb_in(s: &str, max_stack_kb: i32, enc: &'static str) -> Result<Vec<u8>> {
    encode(&parse(s, false, max_stack_kb, enc)?)
}

/// `jsonb_out`.
pub fn jsonb_out(b: &[u8]) -> String {
    decode(b).map_or_else(|e| e.message.render(), |v| to_string(&v))
}

/// `jsonb_send`: version 1, then the text.
pub fn jsonb_send(b: &[u8]) -> Vec<u8> {
    let mut out = vec![1u8];
    out.extend_from_slice(jsonb_out(b).as_bytes());
    out
}

/// `jsonb_recv`.
pub fn jsonb_recv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    let version = getbyte(buf)?;
    if version != 1 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unsupported jsonb version number %d", version as i32
        ));
    }
    let s = getmsgtext(buf)?;
    jsonb_in(s, lex::DEFAULT_MAX_STACK_KB, "UTF8") // ponytail: recv has no session (key order of a non-UTF8 db)
}

/// `jsonb_typeof`.
pub fn jsonb_typeof(v: &Jv) -> &'static str {
    v.type_name()
}

/// `cannotCastJsonbValue`.
pub fn cannot_cast(v: &Jv, sqltype: &str) -> PgError {
    let m: &'static str = match v {
        Jv::Null => "cannot cast jsonb null to type %s",
        Jv::String(_) => "cannot cast jsonb string to type %s",
        Jv::Numeric(_) => "cannot cast jsonb numeric to type %s",
        Jv::Bool(_) => "cannot cast jsonb boolean to type %s",
        Jv::Array(_) => "cannot cast jsonb array to type %s",
        Jv::Object(_) => "cannot cast jsonb object to type %s",
        Jv::Datetime(_) => "cannot cast jsonb array or object to type %s",
    };
    PgError::new(
        errors::Severity::Error,
        sqlstate::INVALID_PARAMETER_VALUE,
        m,
        args![sqltype],
    )
}

/// The scalar of a raw-scalar jsonb for a cast to `sqltype`: `Ok(None)` for
/// null (the cast returns NULL).
fn cast_scalar<'a>(v: &'a Jv, sqltype: &str) -> Result<Option<&'a Jv>> {
    match v {
        Jv::Array(_) | Jv::Object(_) => Err(cannot_cast(v, sqltype)),
        Jv::Null => Ok(None),
        s => Ok(Some(s)),
    }
}

/// `jsonb_bool`.
pub fn jsonb_bool(v: &Jv) -> Result<Option<bool>> {
    match cast_scalar(v, "boolean")? {
        None => Ok(None),
        Some(Jv::Bool(b)) => Ok(Some(*b)),
        Some(s) => Err(cannot_cast(s, "boolean")),
    }
}

/// The numeric of a jsonb number for casts (`jsonb_numeric`, `jsonb_int4`,
/// ...); `sqltype` names the target in errors.
pub fn jsonb_num<'a>(v: &'a Jv, sqltype: &str) -> Result<Option<&'a [u8]>> {
    match cast_scalar(v, sqltype)? {
        None => Ok(None),
        Some(Jv::Numeric(n)) => Ok(Some(n)),
        Some(s) => Err(cannot_cast(s, sqltype)),
    }
}

/// `JsonbUnquote`.
pub fn unquote(v: &Jv) -> String {
    match v {
        Jv::String(s) => s.clone(),
        Jv::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Jv::Numeric(n) => crate::numeric_out(n),
        Jv::Null => "null".to_string(),
        _ => to_string(v),
    }
}

// ---- containers in place (jbvBinary) -------------------------------------

/// A container inside a jsonb datum, by buffer and byte offset
/// (`jbvBinary`); the jsonpath executor works on these so `.keyvalue()`
/// ids (container offsets) match stock.
#[derive(Clone, Debug)]
pub struct Bin {
    pub buf: std::sync::Arc<[u8]>,
    pub off: usize,
}

/// A child of a container: a scalar, or a nested container.
#[derive(Clone, Debug)]
pub enum Child {
    Scalar(Jv),
    Bin(Bin),
}

impl Bin {
    /// The root container of datum bytes.
    pub fn root(buf: std::sync::Arc<[u8]>) -> Bin {
        Bin { buf, off: 0 }
    }
    pub fn header(&self) -> u32 {
        rd_u32(&self.buf, self.off).unwrap_or(0)
    }
    pub fn count(&self) -> usize {
        (self.header() & JB_CMASK) as usize
    }
    pub fn is_object(&self) -> bool {
        self.header() & JB_FOBJECT != 0
    }
    pub fn is_array(&self) -> bool {
        self.header() & JB_FARRAY != 0
    }
    pub fn is_scalar(&self) -> bool {
        self.header() & JB_FSCALAR != 0
    }
    fn data(&self) -> usize {
        let n = self.count();
        self.off + 4 + 4 * if self.is_object() { 2 * n } else { n }
    }
    /// (JEntry, start, end) of every child, start/end absolute.
    fn ents(&self) -> Result<Vec<(u32, usize, usize)>> {
        let n = self.count();
        let nent = if self.is_object() { 2 * n } else { n };
        let data = self.data();
        let mut off = 0usize;
        let mut v = Vec::with_capacity(nent);
        for i in 0..nent {
            let je = rd_u32(&self.buf, self.off + 4 + 4 * i)?;
            let end = if je & JENTRY_HAS_OFF != 0 {
                (je & JENTRY_OFFLENMASK) as usize
            } else {
                off + (je & JENTRY_OFFLENMASK) as usize
            };
            v.push((je, data + off, data + end));
            off = end;
        }
        Ok(v)
    }
    fn child(&self, data: usize, (je, start, end): (u32, usize, usize)) -> Result<Child> {
        let b = &self.buf;
        if end > b.len() || start > end {
            return Err(corrupt());
        }
        Ok(Child::Scalar(match je & JENTRY_TYPEMASK {
            JENTRY_ISNULL => Jv::Null,
            JENTRY_ISSTRING => {
                Jv::String(String::from_utf8(b[start..end].to_vec()).map_err(|_| corrupt())?)
            }
            JENTRY_ISNUMERIC => {
                let a = data + (start - data).next_multiple_of(4);
                let len = (rd_u32(b, a)? >> 2) as usize;
                Jv::Numeric(b.get(a + 4..a + len).ok_or_else(corrupt)?.to_vec())
            }
            JENTRY_ISBOOL_TRUE => Jv::Bool(true),
            JENTRY_ISBOOL_FALSE => Jv::Bool(false),
            JENTRY_ISCONTAINER => {
                return Ok(Child::Bin(Bin {
                    buf: self.buf.clone(),
                    off: data + (start - data).next_multiple_of(4),
                }));
            }
            _ => return Err(corrupt()),
        }))
    }
    /// Array elements (`WJB_ELEM`s with skipNested).
    pub fn elems(&self) -> Result<Vec<Child>> {
        let d = self.data();
        self.ents()?.into_iter().map(|e| self.child(d, e)).collect()
    }
    /// Object pairs in storage order.
    pub fn pairs(&self) -> Result<Vec<(String, Child)>> {
        let d = self.data();
        let ents = self.ents()?;
        let n = self.count();
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let c = self.child(d, ents[i])?;
            let Child::Scalar(Jv::String(k)) = &c else {
                return Err(corrupt());
            };
            out.push((k.clone(), self.child(d, ents[i + n])?));
        }
        Ok(out)
    }
    /// Element `i` of an array (`getIthJsonbValueFromContainer`).
    pub fn get_index(&self, i: usize) -> Result<Option<Child>> {
        let d = self.data();
        let ents = self.ents()?;
        ents.get(i).map(|&e| self.child(d, e)).transpose()
    }
    /// The value of `key` in an object (`getKeyJsonValueFromContainer`).
    pub fn get_key(&self, key: &str) -> Result<Option<Child>> {
        Ok(self
            .pairs()?
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|p| p.1))
    }
    /// The container as a tree (a raw scalar comes back as the scalar).
    pub fn to_jv(&self) -> Result<Jv> {
        crate::json::lex::maybe_deep(deep_bytes(self.buf.len() - self.off), || {
            decode_container(&self.buf, self.off)
        })
    }
}

impl Child {
    pub fn to_jv(&self) -> Result<Jv> {
        match self {
            Child::Scalar(v) => Ok(v.clone()),
            Child::Bin(b) => b.to_jv(),
        }
    }
}
