//! contrib/hstore: hstore_io.c, hstore_op.c, hstore_gist.c, hstore_gin.c.
//! The datum is the bytes after the varlena header of stock's `HStore`:
//! `size_` (count | HS_FLAG_NEWVERSION), then an `HEntry` (u32 end offset,
//! HENTRY_ISFIRST on the first, HENTRY_ISNULL on a null value's) for each
//! key and each value, then the key and value bytes back to back.

use ext::old::array::{Array, Elem};
use ext::old::gin::{GinOpclass, GinQuery, SEARCH_MODE_ALL, SEARCH_MODE_DEFAULT};
use ext::old::gist::{GistOpclass, Split, int_option};
use ext::old::util::{hash_bytes, hash_bytes_extended};
use ext::old::{
    Builtin, Cx, Datum, Function, Library, Oid, PgError, Registry, Result, Rows, Subscripting,
    error, sqlstate,
};
use std::cmp::Ordering;
use std::sync::Arc;

const HENTRY_ISFIRST: u32 = 0x8000_0000;
const HENTRY_ISNULL: u32 = 0x4000_0000;
const HENTRY_POSMASK: u32 = 0x3FFF_FFFF;
const HS_FLAG_NEWVERSION: u32 = 0x8000_0000;
const HS_COUNT_MASK: u32 = 0x0FFF_FFFF;

pub const TEXT: Elem = Elem {
    typ: 25,
    len: -1,
    byval: false,
    align: b'i',
    delim: b',',
};

/// One key/value pair (`Pairs`); a null value is `None`.
pub type Pair = (Vec<u8>, Option<Vec<u8>>);

/// An hstore: pairs sorted by (key length, key bytes), keys unique.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hs(pub Vec<Pair>);

impl Hs {
    /// Parse the datum bytes (`hstoreUpgrade` for a current-format value).
    pub fn read(d: &Datum) -> Hs {
        let b = d.as_bytes();
        let word = |i: usize| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap());
        let count = (word(0) & HS_COUNT_MASK) as usize;
        let base = 4 + 8 * count;
        let end = |i: usize| (word(1 + i) & HENTRY_POSMASK) as usize;
        let mut v = Vec::with_capacity(count);
        for i in 0..count {
            let kstart = if i == 0 { 0 } else { end(2 * i - 1) };
            let (kend, vend) = (end(2 * i), end(2 * i + 1));
            let key = b[base + kstart..base + kend].to_vec();
            let val = if word(1 + 2 * i + 1) & HENTRY_ISNULL != 0 {
                None
            } else {
                Some(b[base + kend..base + vend].to_vec())
            };
            v.push((key, val));
        }
        Hs(v)
    }

    /// `hstorePairs`: the datum (the pairs must be sorted and unique).
    pub fn datum(&self) -> Datum {
        let count = self.0.len();
        let mut entries = Vec::with_capacity(2 * count);
        let mut buf = Vec::new();
        for (key, val) in &self.0 {
            buf.extend_from_slice(key);
            entries.push(buf.len() as u32 & HENTRY_POSMASK);
            match val {
                Some(v) => {
                    buf.extend_from_slice(v);
                    entries.push(buf.len() as u32 & HENTRY_POSMASK);
                }
                None => entries.push((buf.len() as u32 & HENTRY_POSMASK) | HENTRY_ISNULL),
            }
        }
        if let Some(e) = entries.first_mut() {
            *e |= HENTRY_ISFIRST;
        }
        let mut out = Vec::with_capacity(4 + 8 * count + buf.len());
        out.extend_from_slice(&(count as u32 | HS_FLAG_NEWVERSION).to_le_bytes());
        for e in entries {
            out.extend_from_slice(&e.to_le_bytes());
        }
        out.extend_from_slice(&buf);
        Datum::from_bytes(out)
    }

    /// `hstoreUniquePairs`: sort by (length, bytes) and keep the first of
    /// equal keys.
    pub fn from_pairs(mut p: Vec<Pair>) -> Hs {
        p.sort_by(|a, b| key_cmp(&a.0, &b.0));
        p.dedup_by(|b, a| a.0 == b.0);
        Hs(p)
    }

    /// `hstoreFindKey`
    pub fn find(&self, key: &[u8]) -> Option<usize> {
        self.0.binary_search_by(|p| key_cmp(&p.0, key)).ok()
    }
}

fn key_cmp(a: &[u8], b: &[u8]) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

fn too_long(what: &'static str) -> PgError {
    match what {
        "key" => error!(
            sqlstate::STRING_DATA_RIGHT_TRUNCATION,
            "string too long for hstore key"
        ),
        _ => error!(
            sqlstate::STRING_DATA_RIGHT_TRUNCATION,
            "string too long for hstore value"
        ),
    }
}

/// `hstoreCheckKeyLen` / `hstoreCheckValLen`
pub fn check_pair(key: &[u8], val: Option<&[u8]>) -> Result<()> {
    if key.len() > HENTRY_POSMASK as usize {
        return Err(too_long("key"));
    }
    if val.is_some_and(|v| v.len() > HENTRY_POSMASK as usize) {
        return Err(too_long("value"));
    }
    Ok(())
}

// --- input / output ---

fn is_space(c: u8) -> bool {
    // scanner_isspace
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

struct Parser<'a> {
    s: &'a [u8],
    ptr: usize,
}

impl Parser<'_> {
    fn at(&self) -> u8 {
        self.s.get(self.ptr).copied().unwrap_or(0)
    }
    fn eof(&self) -> bool {
        self.ptr >= self.s.len()
    }
    fn syntax(&self) -> PgError {
        // pg_mblen of the character at ptr
        let rest = &self.s[self.ptr..];
        let n = match rest[0] {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => 1,
        }
        .min(rest.len());
        error!(
            sqlstate::SYNTAX_ERROR,
            "syntax error in hstore, near \"%.*s\" at position %d",
            n as i32,
            String::from_utf8_lossy(&rest[..n]).as_ref(),
            self.ptr as i32
        )
    }
    fn unexpected_eof() -> PgError {
        error!(
            sqlstate::SYNTAX_ERROR,
            "syntax error in hstore: unexpected end of string"
        )
    }

    /// `get_val`: Ok(None) at the end of the string; else the word and
    /// whether it was quoted.
    fn get_val(&mut self, ignoreeq: bool) -> Result<Option<(Vec<u8>, bool)>> {
        #[derive(PartialEq)]
        enum St {
            WaitVal,
            InVal,
            InEscVal,
            WaitEscIn,
            WaitEscEscIn,
        }
        let mut st = St::WaitVal;
        let mut word = Vec::new();
        let mut escaped = false;
        loop {
            let c = self.at();
            let eof = self.eof();
            match st {
                St::WaitVal => {
                    if c == b'"' && !eof {
                        escaped = true;
                        st = St::InEscVal;
                    } else if eof {
                        return Ok(None);
                    } else if c == b'=' && !ignoreeq {
                        return Err(self.syntax());
                    } else if c == b'\\' {
                        st = St::WaitEscIn;
                    } else if !is_space(c) {
                        word.push(c);
                        st = St::InVal;
                    }
                }
                St::InVal => {
                    if c == b'\\' && !eof {
                        st = St::WaitEscIn;
                    } else if (c == b'=' && !ignoreeq && !eof) || (c == b',' && ignoreeq && !eof) {
                        self.ptr -= 1;
                        return Ok(Some((word, escaped)));
                    } else if is_space(c) && !eof {
                        return Ok(Some((word, escaped)));
                    } else if eof {
                        self.ptr -= 1;
                        return Ok(Some((word, escaped)));
                    } else {
                        word.push(c);
                    }
                }
                St::InEscVal => {
                    if c == b'\\' && !eof {
                        st = St::WaitEscEscIn;
                    } else if c == b'"' && !eof {
                        return Ok(Some((word, escaped)));
                    } else if eof {
                        return Err(Self::unexpected_eof());
                    } else {
                        word.push(c);
                    }
                }
                St::WaitEscIn => {
                    if eof {
                        return Err(Self::unexpected_eof());
                    }
                    word.push(c);
                    st = St::InVal;
                }
                St::WaitEscEscIn => {
                    if eof {
                        return Err(Self::unexpected_eof());
                    }
                    word.push(c);
                    st = St::InEscVal;
                }
            }
            self.ptr += 1;
        }
    }

    /// `parse_hstore`
    fn parse(&mut self) -> Result<Vec<Pair>> {
        #[derive(PartialEq)]
        enum St {
            Key,
            Eq,
            Gt,
            Val,
            Del,
        }
        let mut st = St::Key;
        let mut pairs: Vec<Pair> = Vec::new();
        let mut key = Vec::new();
        loop {
            let (c, eof) = (self.at(), self.eof());
            match st {
                St::Key => {
                    let Some((word, _)) = self.get_val(false)? else {
                        return Ok(pairs);
                    };
                    check_pair(&word, None)?;
                    key = word;
                    st = St::Eq;
                }
                St::Eq => {
                    if c == b'=' && !eof {
                        st = St::Gt;
                    } else if eof {
                        return Err(Self::unexpected_eof());
                    } else if !is_space(c) {
                        return Err(self.syntax());
                    }
                }
                St::Gt => {
                    if c == b'>' && !eof {
                        st = St::Val;
                    } else if eof {
                        return Err(Self::unexpected_eof());
                    } else {
                        return Err(self.syntax());
                    }
                }
                St::Val => {
                    let Some((word, escaped)) = self.get_val(true)? else {
                        return Err(Self::unexpected_eof());
                    };
                    check_pair(&key, Some(&word))?;
                    let null = word.len() == 4 && !escaped && word.eq_ignore_ascii_case(b"null");
                    pairs.push((std::mem::take(&mut key), (!null).then_some(word)));
                    st = St::Del;
                }
                St::Del => {
                    if c == b',' && !eof {
                        st = St::Key;
                    } else if eof {
                        return Ok(pairs);
                    } else if !is_space(c) {
                        return Err(self.syntax());
                    }
                }
            }
            self.ptr += 1;
        }
    }
}

/// `hstore_in`'s parse (the string is the C string: no embedded NULs).
pub fn parse(s: &[u8]) -> Result<Hs> {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    let mut p = Parser {
        s: &s[..end],
        ptr: 0,
    };
    Ok(Hs::from_pairs(p.parse()?))
}

fn cpw(out: &mut Vec<u8>, s: &[u8]) {
    for &c in s {
        if c == b'"' || c == b'\\' {
            out.push(b'\\');
        }
        out.push(c);
    }
}

/// `hstore_out`
pub fn out(d: &Datum) -> Vec<u8> {
    let mut o = Vec::new();
    for (i, (k, v)) in Hs::read(d).0.iter().enumerate() {
        if i > 0 {
            o.extend_from_slice(b", ");
        }
        o.push(b'"');
        cpw(&mut o, k);
        o.extend_from_slice(b"\"=>");
        match v {
            None => o.extend_from_slice(b"NULL"),
            Some(v) => {
                o.push(b'"');
                cpw(&mut o, v);
                o.push(b'"');
            }
        }
    }
    o
}

// --- arrays ---

fn text_array(items: Vec<Option<Vec<u8>>>, dims: Vec<i32>, lbounds: Vec<i32>) -> Datum {
    Array {
        elemtype: 25,
        dims,
        lbounds,
        items: items
            .into_iter()
            .map(|i| i.map(Datum::from_bytes))
            .collect(),
    }
    .encode(&TEXT)
}

fn one_dim(items: Vec<Option<Vec<u8>>>) -> Datum {
    if items.is_empty() {
        return Array::empty(25).encode(&TEXT);
    }
    let n = items.len() as i32;
    text_array(items, vec![n], vec![1])
}

fn decode_text(d: &Datum) -> Result<Array> {
    Array::decode(d.as_bytes(), &TEXT)
}

fn bytes_of(d: Option<Datum>) -> Option<Vec<u8>> {
    d.map(|d| d.as_bytes().to_vec())
}

/// `hstoreArrayToPairs`: the non-null keys, sorted and unique.
fn array_keys(d: &Datum) -> Result<Vec<Vec<u8>>> {
    let a = decode_text(d)?;
    let mut keys: Vec<Vec<u8>> = a
        .items
        .into_iter()
        .flatten()
        .map(|d| d.as_bytes().to_vec())
        .collect();
    keys.sort_by(|a, b| key_cmp(a, b));
    keys.dedup();
    Ok(keys)
}

fn bad_subscripts() -> PgError {
    error!(
        sqlstate::ARRAY_SUBSCRIPT_ERROR,
        "wrong number of array subscripts"
    )
}

/// `hstore_from_text` (the arguments may be NULL; a NULL key gives NULL).
pub fn from_text(a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(k) = &a[0] else { return Ok(None) };
    let v = a[1].as_ref().map(|v| v.as_bytes().to_vec());
    check_pair(k.as_bytes(), v.as_deref())?;
    Ok(Some(Hs(vec![(k.as_bytes().to_vec(), v)]).datum()))
}

fn null_key() -> PgError {
    error!(
        sqlstate::NULL_VALUE_NOT_ALLOWED,
        "null value not allowed for hstore key"
    )
}

fn build(pairs: Vec<Pair>) -> Result<Datum> {
    for (k, v) in &pairs {
        check_pair(k, v.as_deref())?;
    }
    Ok(Hs::from_pairs(pairs).datum())
}

/// `hstore_from_arrays` (the value array may be NULL)
pub fn from_arrays(a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(kd) = &a[0] else { return Ok(None) };
    let ka = decode_text(kd)?;
    if ka.ndim() > 1 {
        return Err(bad_subscripts());
    }
    let vals = match &a[1] {
        None => None,
        Some(vd) => {
            let va = decode_text(vd)?;
            if va.ndim() > 1 {
                return Err(bad_subscripts());
            }
            if (ka.ndim() > 0 || va.ndim() > 0)
                && (ka.ndim() != va.ndim()
                    || ka.dims[0] != va.dims[0]
                    || ka.lbounds[0] != va.lbounds[0])
            {
                return Err(error!(
                    sqlstate::ARRAY_SUBSCRIPT_ERROR,
                    "arrays must have same bounds"
                ));
            }
            Some(va.items)
        }
    };
    let mut pairs = Vec::new();
    for (i, k) in ka.items.into_iter().enumerate() {
        let k = bytes_of(k).ok_or_else(null_key)?;
        let v = vals.as_ref().and_then(|v| bytes_of(v[i].clone()));
        pairs.push((k, v));
    }
    build(pairs).map(Some)
}

/// `hstore_from_array`
fn from_array(a: &[Datum]) -> Result<Datum> {
    let arr = decode_text(&a[0])?;
    match arr.ndim() {
        0 => return Ok(Hs::default().datum()),
        1 if arr.dims[0] % 2 != 0 => {
            return Err(error!(
                sqlstate::ARRAY_SUBSCRIPT_ERROR,
                "array must have even number of elements"
            ));
        }
        1 => {}
        2 if arr.dims[1] != 2 => {
            return Err(error!(
                sqlstate::ARRAY_SUBSCRIPT_ERROR,
                "array must have two columns"
            ));
        }
        2 => {}
        _ => return Err(bad_subscripts()),
    }
    let mut pairs = Vec::new();
    for kv in arr.items.chunks(2) {
        let k = bytes_of(kv[0].clone()).ok_or_else(null_key)?;
        pairs.push((k, bytes_of(kv[1].clone())));
    }
    build(pairs).map(Some).map(Option::unwrap)
}

// --- operators ---

fn text_arg(d: &Datum) -> &[u8] {
    d.as_bytes()
}

/// `hstore_fetchval`: the value of key `key`, if any.
pub fn fetchval_opt(hs: &Datum, key: &[u8]) -> Option<Datum> {
    let h = Hs::read(hs);
    h.find(key)
        .and_then(|i| h.0[i].1.clone())
        .map(Datum::from_bytes)
}

fn exists_any(a: &[Datum]) -> Result<Datum> {
    let h = Hs::read(&a[0]);
    Ok(Datum::from_bool(
        array_keys(&a[1])?.iter().any(|k| h.find(k).is_some()),
    ))
}

fn exists_all(a: &[Datum]) -> Result<Datum> {
    let h = Hs::read(&a[0]);
    Ok(Datum::from_bool(
        array_keys(&a[1])?.iter().all(|k| h.find(k).is_some()),
    ))
}

fn delete(a: &[Datum]) -> Result<Datum> {
    let mut h = Hs::read(&a[0]);
    h.0.retain(|p| p.0 != text_arg(&a[1]));
    Ok(h.datum())
}

fn delete_array(a: &[Datum]) -> Result<Datum> {
    let mut h = Hs::read(&a[0]);
    let keys = array_keys(&a[1])?;
    h.0.retain(|p| !keys.contains(&p.0));
    Ok(h.datum())
}

fn delete_hstore(a: &[Datum]) -> Result<Datum> {
    let mut h = Hs::read(&a[0]);
    let h2 = Hs::read(&a[1]);
    // a pair goes only if the other has the key with an equal value
    h.0.retain(|p| h2.find(&p.0).is_none_or(|i| h2.0[i].1 != p.1));
    Ok(h.datum())
}

/// `hstore_concat` / the subscript assignment: `b`'s pairs win.
pub fn concat(a: &Hs, b: &Hs) -> Hs {
    let mut out = a.0.clone();
    for p in &b.0 {
        match out.binary_search_by(|q| key_cmp(&q.0, &p.0)) {
            Ok(i) => out[i] = p.clone(),
            Err(i) => out.insert(i, p.clone()),
        }
    }
    Hs(out)
}

fn slice_to_array(a: &[Datum]) -> Result<Datum> {
    let h = Hs::read(&a[0]);
    let keys = decode_text(&a[1])?;
    if keys.items.is_empty() {
        return Ok(Array::empty(25).encode(&TEXT));
    }
    let items = keys
        .items
        .iter()
        .map(|k| {
            k.as_ref()
                .and_then(|k| h.find(k.as_bytes()))
                .and_then(|i| h.0[i].1.clone())
        })
        .collect();
    Ok(text_array(items, keys.dims, keys.lbounds))
}

fn slice_to_hstore(a: &[Datum]) -> Result<Datum> {
    let h = Hs::read(&a[0]);
    let out = array_keys(&a[1])?
        .into_iter()
        .filter_map(|k| h.find(&k).map(|i| h.0[i].clone()))
        .collect();
    Ok(Hs(out).datum())
}

fn akeys(a: &[Datum]) -> Result<Datum> {
    Ok(one_dim(
        Hs::read(&a[0]).0.into_iter().map(|p| Some(p.0)).collect(),
    ))
}

fn avals(a: &[Datum]) -> Result<Datum> {
    Ok(one_dim(
        Hs::read(&a[0]).0.into_iter().map(|p| p.1).collect(),
    ))
}

fn to_array_internal(d: &Datum, ndims: i32) -> Datum {
    let h = Hs::read(d);
    if h.0.is_empty() {
        return Array::empty(25).encode(&TEXT);
    }
    let count = h.0.len() as i32;
    let items = h.0.into_iter().flat_map(|(k, v)| [Some(k), v]).collect();
    if ndims == 1 {
        text_array(items, vec![count * 2], vec![1])
    } else {
        text_array(items, vec![count, 2], vec![1, 1])
    }
}

/// `hstore_contains`
pub fn contains(val: &Hs, tmpl: &Hs) -> bool {
    tmpl.0.iter().all(|(k, v)| match val.find(k) {
        Some(i) => val.0[i].1 == *v,
        None => false,
    })
}

/// `hstore_cmp`: the string buffer first, then the entry offsets.
fn cmp(a: &Datum, b: &Datum) -> i32 {
    let (h1, h2) = (Hs::read(a), Hs::read(b));
    if h1.0.is_empty() || h2.0.is_empty() {
        return match (h1.0.is_empty(), h2.0.is_empty()) {
            (false, true) => 1,
            (true, false) => -1,
            _ => 0,
        };
    }
    let raw = |h: &Hs| {
        let mut buf = Vec::new();
        let mut ends = Vec::new();
        for (k, v) in &h.0 {
            buf.extend_from_slice(k);
            ends.push((buf.len(), false));
            buf.extend_from_slice(v.as_deref().unwrap_or(&[]));
            ends.push((buf.len(), v.is_none()));
        }
        (buf, ends)
    };
    let ((s1, e1), (s2, e2)) = (raw(&h1), raw(&h2));
    let n = s1.len().min(s2.len());
    match s1[..n].cmp(&s2[..n]) {
        Ordering::Less => return -1,
        Ordering::Greater => return 1,
        Ordering::Equal => {}
    }
    match (s1.len().cmp(&s2.len()), h1.0.len().cmp(&h2.0.len())) {
        (Ordering::Greater, _) => return 1,
        (Ordering::Less, _) => return -1,
        (_, Ordering::Greater) => return 1,
        (_, Ordering::Less) => return -1,
        _ => {}
    }
    for (x, y) in e1.iter().zip(&e2) {
        if x != y {
            // by end offset, then the null one is larger
            return if x.0 != y.0 {
                if x.0 < y.0 { -1 } else { 1 }
            } else if x.1 {
                1
            } else {
                -1
            };
        }
    }
    0
}

// --- json ---

fn is_valid_number(s: &[u8]) -> bool {
    std::str::from_utf8(s).is_ok_and(ext::old::json::is_valid_json_number)
}

/// The `loose` guess: 't'/'f' are booleans, numbers are numbers.
fn loose_kind(v: &[u8]) -> Option<bool> {
    match v {
        b"t" => Some(true),
        b"f" => Some(false),
        _ => None,
    }
}

fn to_json(a: &[Datum], loose: bool) -> Result<Datum> {
    let h = Hs::read(&a[0]);
    let mut s = String::from("{");
    let esc =
        |s: &mut String, b: &[u8]| ext::old::json::escape_json(s, &String::from_utf8_lossy(b));
    for (i, (k, v)) in h.0.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        esc(&mut s, k);
        s.push_str(": ");
        match v {
            None => s.push_str("null"),
            Some(v) if loose && loose_kind(v).is_some() => s.push_str(if loose_kind(v).unwrap() {
                "true"
            } else {
                "false"
            }),
            Some(v) if loose && is_valid_number(v) => s.push_str(&String::from_utf8_lossy(v)),
            Some(v) => esc(&mut s, v),
        }
    }
    s.push('}');
    Ok(Datum::from_bytes(s.into_bytes()))
}

fn to_jsonb(a: &[Datum], loose: bool) -> Result<Datum> {
    use ext::old::jsonb::{Jv, to_datum};
    let h = Hs::read(&a[0]);
    let mut obj = Vec::new();
    for (k, v) in &h.0 {
        let val = match v {
            None => Jv::Null,
            Some(v) if loose && loose_kind(v).is_some() => Jv::Bool(loose_kind(v).unwrap()),
            Some(v) if loose && is_valid_number(v) => {
                Jv::Numeric(ext::old::numeric_in(&String::from_utf8_lossy(v), -1)?)
            }
            Some(v) => Jv::String(String::from_utf8_lossy(v).into_owned()),
        };
        obj.push((String::from_utf8_lossy(k).into_owned(), val));
    }
    to_datum(&Jv::Object(obj))
}

// --- symbol tables ---

fn b(v: bool) -> Result<Datum> {
    Ok(Datum::from_bool(v))
}

/// The strict built-ins; `hstore_fetchval` and the set-returning /
/// non-strict functions are [`native`].
fn lookup(symbol: &str) -> Option<Builtin> {
    Some(match symbol {
        "hstore_in" => |a| Ok(parse(a[0].as_bytes())?.datum()),
        "hstore_out" => |a| Ok(Datum::from_bytes(out(&a[0]))),
        "hstore_version_diag" => |_| {
            // (the layout's version: 2 when HS_FLAG_NEWVERSION is set)
            Ok(Datum::from_i32(2))
        },
        "hstore_exists" => |a| b(Hs::read(&a[0]).find(a[1].as_bytes()).is_some()),
        "hstore_exists_any" => exists_any,
        "hstore_exists_all" => exists_all,
        "hstore_defined" => |a| {
            let h = Hs::read(&a[0]);
            b(h.find(a[1].as_bytes()).is_some_and(|i| h.0[i].1.is_some()))
        },
        "hstore_delete" => delete,
        "hstore_delete_array" => delete_array,
        "hstore_delete_hstore" => delete_hstore,
        "hstore_concat" => |a| Ok(concat(&Hs::read(&a[0]), &Hs::read(&a[1])).datum()),
        "hstore_contains" => |a| b(contains(&Hs::read(&a[0]), &Hs::read(&a[1]))),
        "hstore_contained" => |a| b(contains(&Hs::read(&a[1]), &Hs::read(&a[0]))),
        "hstore_from_array" => from_array,
        "hstore_to_json" => |a| to_json(a, false),
        "hstore_to_json_loose" => |a| to_json(a, true),
        "hstore_to_jsonb" => |a| to_jsonb(a, false),
        "hstore_to_jsonb_loose" => |a| to_jsonb(a, true),
        "hstore_to_array" => |a| Ok(to_array_internal(&a[0], 1)),
        "hstore_to_matrix" => |a| Ok(to_array_internal(&a[0], 2)),
        "hstore_slice_to_array" => slice_to_array,
        "hstore_slice_to_hstore" => slice_to_hstore,
        "hstore_akeys" => akeys,
        "hstore_avals" => avals,
        "hstore_eq" => |a| b(cmp(&a[0], &a[1]) == 0),
        "hstore_ne" => |a| b(cmp(&a[0], &a[1]) != 0),
        "hstore_gt" => |a| b(cmp(&a[0], &a[1]) > 0),
        "hstore_ge" => |a| b(cmp(&a[0], &a[1]) >= 0),
        "hstore_lt" => |a| b(cmp(&a[0], &a[1]) < 0),
        "hstore_le" => |a| b(cmp(&a[0], &a[1]) <= 0),
        "hstore_cmp" => |a| Ok(Datum::from_i32(cmp(&a[0], &a[1]))),
        "hstore_hash" => |a| Ok(Datum::from_i32(hash_bytes(a[0].as_bytes()) as i32)),
        "hstore_hash_extended" => |a| {
            let h = hash_bytes_extended(a[0].as_bytes(), a[1].as_i64() as u64);
            Ok(Datum::from_i64(h as i64))
        },
        // type ghstore: no input or output
        "ghstore_in" => |_| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot accept a value of type %s", "ghstore"
            ))
        },
        "ghstore_out" => |_| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot display a value of type %s", "ghstore"
            ))
        },
        // GiST/GIN support functions are the traits below; hstore_recv/send
        // have no binary-protocol caller yet
        "ghstore_compress"
        | "ghstore_decompress"
        | "ghstore_penalty"
        | "ghstore_picksplit"
        | "ghstore_union"
        | "ghstore_same"
        | "gin_extract_hstore_query"
        | "gin_consistent_hstore"
        | "hstore_recv"
        | "hstore_send" => unsupported,
        _ => return None,
    })
}

fn unsupported(_: &[Datum]) -> Result<Datum> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "hstore support function cannot be called directly"
    ))
}

// --- GiST (hstore_gist.c) ---

const SIGLEN_DEFAULT: usize = 16;
const ALLISTRUE: i32 = 0x04;

/// A `ghstore` key: the flag word and, unless ALLISTRUE, `siglen` bytes.
struct GKey {
    allistrue: bool,
    sign: Vec<u8>,
}

impl GKey {
    fn alloc(allistrue: bool, siglen: usize, sign: Option<&[u8]>) -> GKey {
        GKey {
            allistrue,
            sign: if allistrue {
                Vec::new()
            } else {
                sign.map_or_else(|| vec![0; siglen], <[u8]>::to_vec)
            },
        }
    }
    fn read(d: &Datum) -> GKey {
        let b = d.as_bytes();
        let flag = i32::from_le_bytes(b[..4].try_into().unwrap());
        GKey {
            allistrue: flag & ALLISTRUE != 0,
            sign: b[4..].to_vec(),
        }
    }
    fn datum(&self) -> Datum {
        let flag = if self.allistrue { ALLISTRUE } else { 0 };
        let mut v = flag.to_le_bytes().to_vec();
        v.extend_from_slice(&self.sign);
        Datum::from_bytes(v)
    }
}

/// `crc32_sz`: INIT/COMP/FIN_TRADITIONAL_CRC32 (the zlib CRC-32).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

pub struct HstoreGist {
    pub siglen: usize,
}

impl HstoreGist {
    fn bits(&self) -> u32 {
        (self.siglen * 8) as u32
    }
    fn hashval(&self, crc: u32) -> usize {
        (crc % self.bits()) as usize
    }
    fn set(&self, sign: &mut [u8], crc: u32) {
        let h = self.hashval(crc);
        sign[h / 8] |= 1 << (h % 8);
    }
    fn get(&self, sign: &[u8], crc: u32) -> bool {
        let h = self.hashval(crc);
        sign[h / 8] >> (h % 8) & 1 != 0
    }
    fn sizebitvec(sign: &[u8]) -> i32 {
        sign.iter().map(|b| b.count_ones() as i32).sum()
    }
    /// `hemdist`
    fn hemdist(&self, a: &GKey, b: &GKey) -> i32 {
        let total = self.bits() as i32;
        match (a.allistrue, b.allistrue) {
            (true, true) => 0,
            (true, false) => total - Self::sizebitvec(&b.sign),
            (false, true) => total - Self::sizebitvec(&a.sign),
            (false, false) => a
                .sign
                .iter()
                .zip(&b.sign)
                .map(|(x, y)| (x ^ y).count_ones() as i32)
                .sum(),
        }
    }
}

fn strategy_error(s: u16) -> PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "Unsupported strategy number: %d", s as i32
    )
}

impl GistOpclass for HstoreGist {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        if leaf {
            let mut res = GKey::alloc(false, self.siglen, None);
            for (k, val) in Hs::read(v).0 {
                self.set(&mut res.sign, crc32(&k));
                if let Some(val) = val {
                    self.set(&mut res.sign, crc32(&val));
                }
            }
            return Ok(res.datum());
        }
        let k = GKey::read(v);
        if !k.allistrue && k.sign.iter().all(|&b| b == 0xff) {
            return Ok(GKey::alloc(true, self.siglen, None).datum());
        }
        Ok(v.clone())
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let mut result = GKey::alloc(false, self.siglen, None);
        for k in keys {
            let add = GKey::read(k);
            if add.allistrue {
                return Ok(GKey::alloc(true, self.siglen, None).datum());
            }
            for (x, y) in result.sign.iter_mut().zip(&add.sign) {
                *x |= y;
            }
        }
        Ok(result.datum())
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        Ok(self.hemdist(&GKey::read(orig), &GKey::read(add)) as f32)
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let k: Vec<GKey> = keys.iter().map(GKey::read).collect();
        let mut maxoff = k.len() - 1;
        let (mut seed_1, mut seed_2) = (0usize, 0usize);
        let mut waste = -1;
        for i in 1..maxoff {
            for j in i + 1..=maxoff {
                let w = self.hemdist(&k[i - 1], &k[j - 1]);
                if w > waste {
                    waste = w;
                    seed_1 = i;
                    seed_2 = j;
                }
            }
        }
        if seed_1 == 0 || seed_2 == 0 {
            seed_1 = 1;
            seed_2 = 2;
        }
        let mut datum_l = GKey::alloc(
            k[seed_1 - 1].allistrue,
            self.siglen,
            Some(&k[seed_1 - 1].sign),
        );
        let mut datum_r = GKey::alloc(
            k[seed_2 - 1].allistrue,
            self.siglen,
            Some(&k[seed_2 - 1].sign),
        );
        maxoff += 1;
        let mut cost: Vec<(usize, i32)> = (1..=maxoff)
            .map(|j| {
                let a = self.hemdist(&datum_l, &k[j - 1]);
                let b = self.hemdist(&datum_r, &k[j - 1]);
                (j, (a - b).abs())
            })
            .collect();
        cost.sort_by_key(|c| c.1);
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for (j, _) in cost {
            if j == seed_1 {
                left.push(j as u16);
                continue;
            } else if j == seed_2 {
                right.push(j as u16);
                continue;
            }
            let kj = &k[j - 1];
            let size_alpha = self.hemdist(&datum_l, kj);
            let size_beta = self.hemdist(&datum_r, kj);
            let (a, b) = (left.len() as i32, right.len() as i32);
            let wish = -((a - b).wrapping_mul(a - b).wrapping_mul(a - b) as f64) * 0.0001;
            let (side, list, dst) = if (size_alpha as f64) < size_beta as f64 + wish {
                (&mut datum_l, &mut left, kj)
            } else {
                (&mut datum_r, &mut right, kj)
            };
            if side.allistrue || dst.allistrue {
                if !side.allistrue {
                    side.sign.fill(0xff);
                }
            } else {
                for (x, y) in side.sign.iter_mut().zip(&dst.sign) {
                    *x |= y;
                }
            }
            list.push(j as u16);
        }
        Ok(Split {
            left,
            right,
            ldatum: datum_l.datum(),
            rdatum: datum_r.datum(),
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        let (a, b) = (GKey::read(a), GKey::read(b));
        Ok(match (a.allistrue, b.allistrue) {
            (true, true) => true,
            (false, false) => a.sign == b.sign,
            _ => false,
        })
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        _leaf: bool,
    ) -> Result<(bool, bool)> {
        let entry = GKey::read(key);
        // all cases are inexact
        if entry.allistrue {
            return Ok((true, true));
        }
        let sign = &entry.sign;
        let res = match strategy {
            7 | 13 => Hs::read(query).0.iter().all(|(k, v)| {
                self.get(sign, crc32(k)) && v.as_ref().is_none_or(|v| self.get(sign, crc32(v)))
            }),
            9 => self.get(sign, crc32(query.as_bytes())),
            11 => decode_text(query)?
                .items
                .iter()
                .flatten()
                .all(|k| self.get(sign, crc32(k.as_bytes()))),
            10 => decode_text(query)?
                .items
                .iter()
                .flatten()
                .any(|k| self.get(sign, crc32(k.as_bytes()))),
            s => return Err(strategy_error(s)),
        };
        Ok((res, true))
    }
}

// --- GIN (hstore_gin.c) ---

pub struct HstoreGin;

fn makeitem(s: &[u8], flag: u8) -> Option<Datum> {
    let mut v = vec![flag];
    v.extend_from_slice(s);
    Some(Datum::from_bytes(v))
}

impl GinOpclass for HstoreGin {
    fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>> {
        let mut out = Vec::new();
        for (k, val) in Hs::read(v).0 {
            out.push(makeitem(&k, b'K'));
            out.push(match val {
                None => makeitem(b"", b'N'),
                Some(v) => makeitem(&v, b'V'),
            });
        }
        Ok(out)
    }
    fn extract_query(&self, q: &Datum, strategy: u16) -> Result<GinQuery> {
        let mut mode = SEARCH_MODE_DEFAULT;
        let entries = match strategy {
            7 => {
                let e = self.extract_value(q)?;
                if e.is_empty() {
                    mode = SEARCH_MODE_ALL;
                }
                e
            }
            9 => vec![makeitem(q.as_bytes(), b'K')],
            10 | 11 => {
                // nulls in the array are ignored
                let e: Vec<_> = decode_text(q)?
                    .items
                    .iter()
                    .flatten()
                    .map(|k| makeitem(k.as_bytes(), b'K'))
                    .collect();
                if e.is_empty() && strategy == 11 {
                    mode = SEARCH_MODE_ALL;
                }
                e
            }
            s => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized strategy number: %d", s as i32
                ));
            }
        };
        Ok(GinQuery {
            partial: vec![false; entries.len()],
            entries,
            search_mode: mode,
            extra: Box::new(()),
        })
    }
    fn consistent(&self, _q: &GinQuery, strategy: u16, check: &[bool]) -> Result<bool> {
        Ok(match strategy {
            // (recheck: the index doesn't pair keys with values)
            7 | 11 => check.iter().all(|&c| c),
            9 | 10 => true,
            s => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized strategy number: %d", s as i32
                ));
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(s: &str) -> String {
        let d = parse(s.as_bytes()).unwrap().datum();
        String::from_utf8(out(&d)).unwrap()
    }

    #[test]
    fn io() {
        assert_eq!(
            rt("a=>1, b=>NULL, \"c d\"=>\"x\\\"y\""),
            "\"a\"=>\"1\", \"b\"=>NULL, \"c d\"=>\"x\\\"y\""
        );
        assert_eq!(rt("bb=>1, a=>2, a=>3"), "\"a\"=>\"2\", \"bb\"=>\"1\"");
        assert!(parse(b"a=>").is_err());
        assert!(parse(b"a b").is_err());
    }

    #[test]
    fn ops() {
        let a = parse(b"a=>1, b=>2").unwrap().datum();
        let c = parse(b"a=>1").unwrap().datum();
        assert!(contains(&Hs::read(&a), &Hs::read(&c)));
        assert_eq!(cmp(&a, &a), 0);
        let cat = concat(&Hs::read(&a), &parse(b"b=>3").unwrap());
        assert_eq!(cat.0[1].1.as_deref(), Some(&b"3"[..]));
    }
}

// --- functions with NULL results, set-returning ones, records (hstore_io.c, hstore_op.c) ---

fn text(b: &[u8]) -> Datum {
    Datum::from_bytes(b.to_vec())
}

fn rows(v: Vec<Vec<Option<Datum>>>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

fn each(_: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let Some(d) = &a[0] else { return rows(vec![]) };
    rows(
        Hs::read(d)
            .0
            .into_iter()
            .map(|(k, v)| vec![Some(text(&k)), v.map(Datum::from_bytes)])
            .collect(),
    )
}

fn skeys(_: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    match &a[0] {
        Some(d) => rows(
            Hs::read(d)
                .0
                .into_iter()
                .map(|(k, _)| vec![Some(Datum::from_bytes(k))])
                .collect(),
        ),
        None => rows(vec![]),
    }
}

fn svals(_: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    match &a[0] {
        Some(d) => rows(
            Hs::read(d)
                .0
                .into_iter()
                .map(|(_, v)| vec![v.map(Datum::from_bytes)])
                .collect(),
        ),
        None => rows(vec![]),
    }
}

/// `hstore_from_record`
fn from_record(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let rec = match &a[0] {
        Some(d) => cx.deform(d)?,
        None => cx.null_record(cx.arg_type(0))?,
    };
    let mut pairs = Vec::new();
    for (col, v) in rec.columns.iter().zip(&rec.values) {
        // dropped columns have no type
        if col.typid == 0 {
            continue;
        }
        let key = col.name.as_bytes().to_vec();
        let val = match v {
            Some(d) => Some(cx.type_output(col.typid, d)?.into_bytes()),
            None => None,
        };
        check_pair(&key, val.as_deref())?;
        pairs.push((key, val));
    }
    Ok(Some(Hs::from_pairs(pairs).datum()))
}

/// `hstore_populate_record`
fn populate_record(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let argtype = cx.arg_type(0);
    if !cx.is_rowtype(argtype) {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "first argument must be a rowtype"
        ));
    }
    let rec = a[0].as_ref();
    let Some(hd) = &a[1] else {
        return Ok(rec.cloned());
    };
    let h = Hs::read(hd);
    if h.0.is_empty()
        && let Some(r) = rec
    {
        return Ok(Some(r.clone()));
    }
    let mut rec_in = match rec {
        Some(d) => cx.deform(d)?,
        None => cx.null_record(argtype)?,
    };
    for i in 0..rec_in.columns.len() {
        let col = rec_in.columns[i].clone();
        if col.typid == 0 {
            rec_in.values[i] = None;
            continue;
        }
        let idx = h.find(col.name.as_bytes());
        // a non-null record's other fields are assumed valid; a null one's
        // go through the input function in case of a domain
        if idx.is_none() && rec.is_some() {
            continue;
        }
        rec_in.values[i] = match idx.and_then(|i| h.0[i].1.as_ref()) {
            Some(v) => Some(cx.type_input(col.typid, &String::from_utf8_lossy(v), col.typmod)?),
            None => {
                cx.type_input_null(col.typid)?;
                None
            }
        };
    }
    let d = cx.form(&rec_in)?;
    if argtype != rec_in.typid {
        cx.check_domain(argtype, Some(d.clone()))?;
    }
    Ok(Some(d))
}

// --- subscripting (hstore_subs.c) ---

struct HstoreSubs;

impl Subscripting for HstoreSubs {
    // hstore_subscript_transform: one subscript, coerced to text; the result is text
    fn types(&self, subscripts: usize, slice: bool) -> Result<(Oid, Oid)> {
        if subscripts != 1 || slice {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "hstore allows only one subscript"
            ));
        }
        Ok((TEXT.typ, TEXT.typ))
    }

    fn bad_subscript_type(&self) -> PgError {
        error!(
            sqlstate::DATATYPE_MISMATCH,
            "hstore subscript must have type text"
        )
    }

    fn fetch(&self, container: Option<&Datum>, subs: &[Option<Datum>]) -> Result<Option<Datum>> {
        match (container, &subs[0]) {
            (Some(c), Some(k)) => Ok(fetchval_opt(c, k.as_bytes())),
            _ => Ok(None),
        }
    }

    fn assign(
        &self,
        container: Option<&Datum>,
        subs: &[Option<Datum>],
        new: Option<&Datum>,
    ) -> Result<Datum> {
        let Some(key) = &subs[0] else {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "hstore subscript in assignment must not be null"
            ));
        };
        let val = new.map(|d| d.as_bytes().to_vec());
        let key = key.as_bytes().to_vec();
        check_pair(&key, val.as_deref())?;
        let one = Hs(vec![(key, val)]);
        Ok(match container {
            None => one.datum(),
            Some(c) => concat(&Hs::read(c), &one).datum(),
        })
    }
}

// --- registration ---

pub const LIBRARY: Library = Library {
    name: "hstore",
    register,
};

/// The strict symbols of [`lookup`].
const STRICT: &[&str] = &[
    "hstore_in",
    "hstore_out",
    "hstore_version_diag",
    "hstore_exists",
    "hstore_exists_any",
    "hstore_exists_all",
    "hstore_defined",
    "hstore_delete",
    "hstore_delete_array",
    "hstore_delete_hstore",
    "hstore_concat",
    "hstore_contains",
    "hstore_contained",
    "hstore_from_array",
    "hstore_to_json",
    "hstore_to_json_loose",
    "hstore_to_jsonb",
    "hstore_to_jsonb_loose",
    "hstore_to_array",
    "hstore_to_matrix",
    "hstore_slice_to_array",
    "hstore_slice_to_hstore",
    "hstore_akeys",
    "hstore_avals",
    "hstore_eq",
    "hstore_ne",
    "hstore_gt",
    "hstore_ge",
    "hstore_lt",
    "hstore_le",
    "hstore_cmp",
    "hstore_hash",
    "hstore_hash_extended",
    "ghstore_in",
    "ghstore_out",
    "ghstore_compress",
    "ghstore_decompress",
    "ghstore_penalty",
    "ghstore_picksplit",
    "ghstore_union",
    "ghstore_same",
    "gin_extract_hstore_query",
    "gin_consistent_hstore",
    "hstore_recv",
    "hstore_send",
];

fn register(r: &mut Registry) {
    for s in STRICT {
        r.add(s, Function::Strict(lookup(s).expect("hstore symbol")));
    }
    r.old_with_cx(&[
        ("hstore_fetchval", |_, a| match (&a[0], &a[1]) {
            (Some(h), Some(k)) => Ok(fetchval_opt(h, k.as_bytes())),
            _ => Ok(None),
        }),
        ("hstore_from_text", |_, a| from_text(a)),
        ("hstore_from_arrays", |_, a| from_arrays(a)),
        ("hstore_from_record", from_record),
        ("hstore_populate_record", populate_record),
        ("ghstore_options", |_, _| Ok(None)),
    ]);
    r.add("hstore_each", Function::WithCxSet(each));
    r.add("hstore_skeys", Function::WithCxSet(skeys));
    r.add("hstore_svals", Function::WithCxSet(svals));
    r.add(
        "hstore_subscript_handler",
        Function::Subscript(|| Arc::new(HstoreSubs)),
    );
    // support 2 (extractValue) of the GIN opclass, support 1 (consistent) of the GiST one
    r.add(
        "gin_extract_hstore",
        Function::Gin(|_| Ok(Box::new(HstoreGin))),
    );
    r.add(
        "ghstore_consistent",
        Function::Gist(|_, o| {
            Ok(Arc::new(HstoreGist {
                siglen: int_option(o, "siglen").unwrap_or(SIGLEN_DEFAULT),
            }))
        }),
    );
}

#[cfg(test)]
mod register_tests {
    #[test]
    fn strict_symbols_resolve() {
        for s in super::STRICT {
            assert!(super::lookup(s).is_some(), "{s}");
        }
    }
}
