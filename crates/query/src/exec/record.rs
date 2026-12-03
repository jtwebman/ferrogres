//! Composite (row) values: src/backend/utils/adt/rowtypes.c (`record_in`,
//! `record_out`, `record_eq`, `record_cmp`) and the datum layout of
//! `HeapTupleHeaderGetDatum` / `heap_form_tuple` (htup_details.h).
//!
//! A composite `Datum` holds the bytes of a stock composite datum after
//! its 4-byte varlena header: `datum_typmod`, `datum_typeid`, the rest of
//! the tuple header, then the null bitmap and the column data (so offsets
//! are those of a heap tuple minus 4). Tuples are formed and deformed by
//! the storage crate's heap routines.
//!
//! Stock keeps the columns of an anonymous `record` in a backend-wide
//! typmod registry, and finds a composite type's columns in the catalog.
//! Sorting and comparison here have no catalog (a `types::Builtin` takes
//! only datums) and there is no global state, so every composite datum
//! carries its column type OIDs (one `u32` each, `COMPOSITE` set for
//! composite columns) after the column data; stock's readers ignore it.

use super::typeio::{self, IoCx};
use catalog::{CatalogSnapshot, pseudo::RECORD};
use errors::{PgError, Result, error, sqlstate};
use storage::Oid;
use storage::heap::{Attr, HEADER_LEN, HeapTuple, form_tuple};
use types::Datum;

/// Set in the trailer's column type for a composite (or `record`) column.
const COMPOSITE: u32 = 0x8000_0000;
/// Set in the first column's trailer entry of an anonymous `record` that
/// carries its column names (stock keeps them in the typmod registry):
/// `\0name1\0name2...` sits between the column data and the trailer.
const NAMES: u32 = 0x4000_0000;

/// A deformed composite datum.
pub struct Record {
    pub typid: Oid,
    /// One entry per column, dropped ones included (`typid` 0).
    pub desc: Vec<Attr>,
    pub comp: Vec<bool>,
    pub vals: Vec<Option<Datum>>,
}

fn is_composite(cat: &CatalogSnapshot, t: Oid) -> bool {
    t == RECORD || cat.typ(t).is_some_and(|t| t.typtype == b'c')
}

/// The trailer for columns `desc`.
pub fn trailer(cat: &CatalogSnapshot, desc: &[Attr]) -> Vec<u8> {
    let mut v = Vec::with_capacity(desc.len() * 4);
    for a in desc {
        let f = if is_composite(cat, a.typid) {
            COMPOSITE
        } else {
            0
        };
        v.extend_from_slice(&(a.typid | f).to_le_bytes());
    }
    v
}

/// [`trailer`] for an anonymous record whose columns are called `names`
/// (all of them empty: the plain trailer).
pub fn trailer_named(cat: &CatalogSnapshot, desc: &[Attr], names: &[String]) -> Vec<u8> {
    let mut t = trailer(cat, desc);
    if desc.is_empty() || names.len() != desc.len() || names.iter().all(String::is_empty) {
        return t;
    }
    let mut v = Vec::new();
    for n in names {
        v.push(0);
        v.extend_from_slice(n.as_bytes());
    }
    t[3] |= (NAMES >> 24) as u8;
    v.extend(t);
    v
}

/// The storage properties of a built-in column type (no catalog).
fn builtin_attr(typid: u32) -> Result<Attr> {
    let typid = typid & !NAMES;
    let mk = |len, byval, align| Attr {
        name: String::new(),
        typid: typid & !(COMPOSITE | NAMES),
        len,
        byval,
        align,
        storage: b'x',
    };
    if typid == 0 {
        // dropped: always NULL
        Ok(mk(-1, false, b'i'))
    } else if typid == 705 {
        Ok(mk(-2, false, b'c'))
    } else if typid & COMPOSITE != 0 {
        Ok(mk(-1, false, b'd'))
    } else if let Some(o) = types::array::elem_ops(typid) {
        Ok(mk(o.elem.len, o.elem.byval, o.elem.align))
    } else {
        Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "comparing record columns of type %u is not supported yet", typid
        ))
    }
}

/// The storage properties of a column of type `typid`.
pub fn attr_of_type(cat: &CatalogSnapshot, typid: Oid) -> Attr {
    match cat.typ(typid) {
        Some(t) => Attr {
            name: String::new(),
            typid,
            len: t.typlen,
            byval: t.typbyval,
            align: t.typalign,
            storage: t.typstorage,
        },
        None => Attr {
            name: String::new(),
            typid,
            len: -1,
            byval: false,
            align: b'i',
            storage: b'x',
        },
    }
}

/// The columns of composite type `typid`, dropped ones as `typid` 0.
pub fn named_desc(cat: &CatalogSnapshot, typid: Oid) -> Result<Vec<Attr>> {
    let relid = cat.typ(typid).map_or(0, |t| t.typrelid);
    if relid == 0 {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "type %s is not composite",
            cat.typ(typid).map_or("???", |t| t.typname.as_str())
        ));
    }
    Ok(cat
        .columns(relid)
        .iter()
        .map(|a| {
            let mut at = a.attr();
            if a.attisdropped {
                at.typid = 0;
            }
            at
        })
        .collect())
}

fn typmods(cat: &CatalogSnapshot, typid: Oid) -> Vec<i32> {
    let relid = cat.typ(typid).map_or(0, |t| t.typrelid);
    cat.columns(relid).iter().map(|a| a.atttypmod).collect()
}

/// `heap_form_tuple` + `HeapTupleHeaderSetTypeId` of `vals` as `typid`
/// (`record` or a composite type described by `desc`).
/// `trailer` is [`trailer`] of `desc`, kept by callers that form many rows.
pub fn form(typid: Oid, desc: &[Attr], trailer: &[u8], vals: &[Option<Datum>]) -> Result<Datum> {
    let mut t = form_tuple(desc, vals)?;
    t[4..8].copy_from_slice(&(-1i32).to_le_bytes());
    t[8..12].copy_from_slice(&typid.to_le_bytes());
    t.extend_from_slice(trailer);
    Ok(Datum::from_bytes(&t[4..]))
}

fn corrupt() -> PgError {
    error!(sqlstate::DATA_CORRUPTED, "invalid record value")
}

/// The type OID in a composite datum's header.
pub fn type_of(d: &Datum) -> Option<Oid> {
    let b = d.as_bytes();
    (b.len() >= HEADER_LEN - 4).then(|| u32::from_le_bytes([b[4], b[5], b[6], b[7]]))
}

/// `heap_deform_tuple` of a composite datum; `desc_of` makes the column
/// descriptors from the type and the trailer's column types.
type DescOf<'a> = &'a dyn Fn(Oid, &[u32]) -> Result<Vec<Attr>>;

fn deform_with(d: &Datum, desc_of: DescOf) -> Result<Record> {
    let b = d.as_bytes();
    let typid = type_of(d).ok_or_else(corrupt)?;
    let mut tup = vec![0u8; 4];
    tup.extend_from_slice(b);
    let natts = (u16::from_le_bytes([tup[18], tup[19]]) & storage::heap::HEAP_NATTS_MASK) as usize;
    let tail = b.len().checked_sub(natts * 4).ok_or_else(corrupt)?;
    let ids: Vec<u32> = b[tail..]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let mut desc = desc_of(typid, &ids)?;
    if typid == RECORD && ids.first().is_some_and(|i| i & NAMES != 0) {
        let (mut end, mut names) = (tail, Vec::new());
        for _ in 0..natts {
            let start = b[..end].iter().rposition(|&c| c == 0).ok_or_else(corrupt)?;
            names.push(String::from_utf8_lossy(&b[start + 1..end]).into_owned());
            end = start;
        }
        for (a, n) in desc.iter_mut().zip(names.into_iter().rev()) {
            a.name = n;
        }
    }
    let t = HeapTuple::parse(tup, (0, 0), 0)?;
    let vals = t.deform_with(&desc, &mut |_| {
        Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "out-of-line TOAST values are not supported here"
        ))
    })?;
    let comp = ids.iter().map(|i| i & COMPOSITE != 0).collect();
    Ok(Record {
        typid,
        desc,
        comp,
        vals,
    })
}

/// `lookup_rowtype_tupdesc` + `heap_deform_tuple`.
pub fn deform(cat: &CatalogSnapshot, d: &Datum) -> Result<Record> {
    deform_with(d, &|typid, ids| {
        if typid == RECORD {
            Ok(ids
                .iter()
                .map(|&t| attr_of_type(cat, t & !(COMPOSITE | NAMES)))
                .collect())
        } else {
            named_desc(cat, typid)
        }
    })
}

/// [`deform`] without a catalog, for built-in column types.
fn deform_builtin(d: &Datum) -> Result<Record> {
    deform_with(d, &|_, ids| ids.iter().map(|&t| builtin_attr(t)).collect())
}

/// execSRF.c `tupledesc_match`: the columns `got` of a row a FROM function
/// returned against the `expected` column types (0: dropped).
pub fn tupledesc_match(io: &IoCx, expected: &[Oid], got: &[Attr]) -> Result<()> {
    let mismatch = || {
        error!(
            sqlstate::DATATYPE_MISMATCH,
            "function return row and query-specified return row do not match"
        )
    };
    let (n, want) = (got.len() as i32, expected.len() as i32);
    if n != want {
        let id = if n == 1 {
            "Returned row contains %d attribute, but query expects %d."
        } else {
            "Returned row contains %d attributes, but query expects %d."
        };
        return Err(mismatch().detail(id, errors::args![n, want]));
    }
    for (i, (&d, s)) in expected.iter().zip(got).enumerate() {
        if d == 0 || io.cat.is_binary_coercible(s.typid, d) {
            continue;
        }
        let name = |t| crate::analyze::format_type_be(io.cat, io.sp, t);
        return Err(mismatch().detail(
            "Returned type %s at ordinal position %d, but query expects %s.",
            errors::args![name(s.typid), (i + 1) as i32, name(d)],
        ));
    }
    Ok(())
}

/// `ExecMakeTableFunctionResult` storing a composite result of a FROM
/// function: its columns (all NULL for a NULL result), checked against
/// `expected` when known.
pub fn split_result(
    io: &IoCx,
    v: Option<Datum>,
    expected: Option<&[Oid]>,
) -> Result<Vec<Option<Datum>>> {
    let Some(d) = v else {
        return Ok(vec![None; expected.map_or(0, <[Oid]>::len)]);
    };
    let r = deform(io.cat, &d)?;
    if let Some(e) = expected {
        tupledesc_match(io, e, &r.desc)?;
    }
    Ok(r.vals)
}

/// `record_out`.
pub fn record_out(io: &IoCx, d: &Datum) -> Result<String> {
    let r = deform(io.cat, d)?;
    let mut buf = String::from("(");
    let mut comma = false;
    for (a, v) in r.desc.iter().zip(&r.vals) {
        if a.typid == 0 {
            continue;
        }
        if comma {
            buf.push(',');
        }
        comma = true;
        let Some(v) = v else { continue };
        let s = typeio::output(io, a.typid, v)?;
        let quote = s.is_empty()
            || s.bytes().any(|c| {
                matches!(c, b'"' | b'\\' | b'(' | b')' | b',')
                    || matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
            });
        if quote {
            buf.push('"');
            for c in s.chars() {
                if c == '"' || c == '\\' {
                    buf.push(c);
                }
                buf.push(c);
            }
            buf.push('"');
        } else {
            buf.push_str(&s);
        }
    }
    buf.push(')');
    Ok(buf)
}

/// `record_in` for composite type `typid`.
pub fn record_in(io: &IoCx, typid: Oid, s: &str) -> Result<Datum> {
    if typid == RECORD {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "input of anonymous composite types is not implemented"
        ));
    }
    let desc = named_desc(io.cat, typid)?;
    let mods = typmods(io.cat, typid);
    let bad = |detail: &'static str| {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "malformed record literal: \"%s\"", s
        )
        .detail(detail, vec![])
    };
    let b = s.as_bytes();
    let is_space = |c: u8| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    let mut p = 0;
    while p < b.len() && is_space(b[p]) {
        p += 1;
    }
    if b.get(p) != Some(&b'(') {
        return Err(bad("Missing left parenthesis."));
    }
    p += 1;
    let mut vals = Vec::with_capacity(desc.len());
    let mut need_comma = false;
    for (i, a) in desc.iter().enumerate() {
        if a.typid == 0 {
            vals.push(None);
            continue;
        }
        if need_comma {
            if b.get(p) == Some(&b',') {
                p += 1;
            } else {
                return Err(bad("Too few columns."));
            }
        }
        if matches!(b.get(p), Some(b',' | b')')) {
            vals.push(None);
        } else {
            let mut col = Vec::new();
            let mut inquote = false;
            loop {
                let Some(&c) = b.get(p) else {
                    return Err(bad("Unexpected end of input."));
                };
                if !inquote && (c == b',' || c == b')') {
                    break;
                }
                p += 1;
                if c == b'\\' {
                    let Some(&n) = b.get(p) else {
                        return Err(bad("Unexpected end of input."));
                    };
                    col.push(n);
                    p += 1;
                } else if c == b'"' {
                    if !inquote {
                        inquote = true;
                    } else if b.get(p) == Some(&b'"') {
                        col.push(b'"');
                        p += 1;
                    } else {
                        inquote = false;
                    }
                } else {
                    col.push(c);
                }
            }
            let col = String::from_utf8_lossy(&col);
            vals.push(Some(typeio::input(io, a.typid, &col, mods[i])?));
        }
        need_comma = true;
    }
    if b.get(p) != Some(&b')') {
        return Err(bad("Too many columns."));
    }
    p += 1;
    while p < b.len() && is_space(b[p]) {
        p += 1;
    }
    if p < b.len() {
        return Err(bad("Junk after right parenthesis."));
    }
    form(typid, &desc, &trailer(io.cat, &desc), &vals)
}

/// A btree comparison of two values of a column of the trailer type `typ`.
fn cmp_datum(typ: u32, a: &Datum, b: &Datum) -> Result<i32> {
    if typ & COMPOSITE != 0 {
        return compare(a, b, false);
    }
    match types::array::elem_ops(typ) {
        Some(o) => Ok((o.cmp)(&[a.clone(), b.clone()])?.as_i32()),
        None => Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "could not identify a comparison function for type %u", typ
        )),
    }
}

/// `record_cmp` (`eq` false: 0, negative or positive; NULL sorts last) and
/// `record_eq` (`eq` true: 0 if equal, 1 if not, NULLs only equal to NULLs).
// ponytail: built-in column types only (types::array::elem_ops); user
// types need the catalog, which a `Builtin` doesn't have.
pub fn compare(a: &Datum, b: &Datum, eq: bool) -> Result<i32> {
    let (r1, r2) = (deform_builtin(a)?, deform_builtin(b)?);
    let (n1, n2) = (r1.desc.len(), r2.desc.len());
    let (mut i1, mut i2, mut j) = (0, 0, 0);
    let mut result = 0;
    while i1 < n1 || i2 < n2 {
        if i1 < n1 && r1.desc[i1].typid == 0 {
            i1 += 1;
            continue;
        }
        if i2 < n2 && r2.desc[i2].typid == 0 {
            i2 += 1;
            continue;
        }
        if i1 >= n1 || i2 >= n2 {
            break;
        }
        let (t1, t2) = (r1.desc[i1].typid, r2.desc[i2].typid);
        if t1 != t2 {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "cannot compare dissimilar column types %s and %s at record column %d",
                type_name(t1),
                type_name(t2),
                j + 1
            ));
        }
        match (&r1.vals[i1], &r2.vals[i2]) {
            (None, None) => {}
            (None, _) => {
                result = 1;
                break;
            }
            (_, None) => {
                result = if eq { 1 } else { -1 };
                break;
            }
            (Some(x), Some(y)) => {
                let c = cmp_datum(t1 | if r1.comp[i1] { COMPOSITE } else { 0 }, x, y)?;
                if c != 0 {
                    result = if eq { 1 } else { c.signum() };
                    break;
                }
            }
        }
        i1 += 1;
        i2 += 1;
        j += 1;
    }
    if result == 0 && (i1 != n1 || i2 != n2) {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "cannot compare record types with different numbers of columns"
        ));
    }
    Ok(result)
}

/// `format_type_be` for the built-in types the comparison errors name.
fn type_name(t: Oid) -> String {
    use types::typoid::*;
    match t {
        BOOL => "boolean",
        INT2 => "smallint",
        INT4 => "integer",
        INT8 => "bigint",
        TEXT => "text",
        FLOAT4 => "real",
        FLOAT8 => "double precision",
        705 => "unknown",
        _ => return t.to_string(),
    }
    .into()
}

/// `IS [NOT] NULL` on a composite (`ExecEvalRowNull`/`ExecEvalRowNotNull`):
/// every field NULL / every field not NULL.
pub fn all_fields(cat: &CatalogSnapshot, d: &Datum, null: bool) -> Result<bool> {
    let r = deform(cat, d)?;
    Ok(r.desc
        .iter()
        .zip(&r.vals)
        .filter(|(a, _)| a.typid != 0)
        .all(|(_, v)| v.is_none() == null))
}

// --- arrays of records (array_eq / array_cmp over record elements) ------

fn rec_elem() -> types::array::Elem {
    types::array::Elem {
        typ: catalog::pseudo::RECORD,
        len: -1,
        byval: false,
        align: b'd',
        delim: b',',
    }
}

fn is_record_array(d: &Datum) -> bool {
    types::array::elemtype(d.as_bytes()) == catalog::pseudo::RECORD
}

fn record_arrays(a: &Datum, b: &Datum) -> Result<(types::array::Array, types::array::Array)> {
    let e = rec_elem();
    Ok((
        types::array::Array::decode(a.as_bytes(), &e)?,
        types::array::Array::decode(b.as_bytes(), &e)?,
    ))
}

/// `array_eq` over records: same shape and pairwise `record_eq` (two NULLs
/// are equal).
fn record_array_eq(a: &Datum, b: &Datum) -> Result<bool> {
    let (x, y) = record_arrays(a, b)?;
    if x.dims != y.dims || x.lbounds != y.lbounds {
        return Ok(false);
    }
    for (p, q) in x.items.iter().zip(&y.items) {
        match (p, q) {
            (None, None) => {}
            (Some(p), Some(q)) if compare(p, q, true)? == 0 => {}
            _ => return Ok(false),
        }
    }
    Ok(true)
}

/// `array_cmp` over records (`btrecordcmp` per element, NULL last).
fn record_array_cmp(a: &Datum, b: &Datum) -> Result<std::cmp::Ordering> {
    use std::cmp::Ordering;
    let (x, y) = record_arrays(a, b)?;
    for (p, q) in x.items.iter().zip(&y.items) {
        let c = match (p, q) {
            (None, None) => Ordering::Equal,
            (None, _) => Ordering::Greater,
            (_, None) => Ordering::Less,
            (Some(p), Some(q)) => compare(p, q, false)?.cmp(&0),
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

/// The array comparison built-ins, taking arrays of records here and
/// everything else from the types crate (whose element table has built-in
/// scalar types only).
pub fn array_override(prosrc: &str) -> Option<types::Builtin> {
    macro_rules! ov {
        ($name:literal, |$a:ident| $rec:expr) => {
            Some(|$a: &[Datum]| {
                if is_record_array(&$a[0]) {
                    $rec
                } else {
                    types::builtin($name).expect("array builtin")($a)
                }
            })
        };
    }
    match prosrc {
        "array_eq" => ov!("array_eq", |a| Ok(Datum::from_bool(record_array_eq(
            &a[0], &a[1]
        )?))),
        "array_ne" => ov!("array_ne", |a| Ok(Datum::from_bool(!record_array_eq(
            &a[0], &a[1]
        )?))),
        "array_lt" => ov!("array_lt", |a| Ok(Datum::from_bool(
            record_array_cmp(&a[0], &a[1])?.is_lt()
        ))),
        "array_le" => ov!("array_le", |a| Ok(Datum::from_bool(
            record_array_cmp(&a[0], &a[1])?.is_le()
        ))),
        "array_gt" => ov!("array_gt", |a| Ok(Datum::from_bool(
            record_array_cmp(&a[0], &a[1])?.is_gt()
        ))),
        "array_ge" => ov!("array_ge", |a| Ok(Datum::from_bool(
            record_array_cmp(&a[0], &a[1])?.is_ge()
        ))),
        "hash_array" => ov!("hash_array", |a| Ok(Datum::from_i32(
            hash_record_array(&a[0])? as i32
        ))),
        "btarraycmp" => ov!("btarraycmp", |a| Ok(Datum::from_i32(
            record_array_cmp(&a[0], &a[1])? as i32
        ))),
        _ => None,
    }
}

/// `hash_record`: the fields' hashes combined like `hash_array`.
pub fn hash_record(d: &Datum) -> Result<u32> {
    let r = deform_builtin(d)?;
    let mut result: u32 = 1;
    for i in 0..r.desc.len() {
        let t = r.desc[i].typid;
        if t == 0 {
            continue;
        }
        let eh = match &r.vals[i] {
            None => 0,
            Some(v) if r.comp[i] => hash_record(v)?,
            Some(v) => match types::array::elem_ops(t).and_then(|o| o.hash) {
                Some(h) => h(std::slice::from_ref(v))?.as_i32() as u32,
                None => {
                    return Err(error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "could not identify a hash function for type %s",
                        type_name(t)
                    ));
                }
            },
        };
        result = (result << 5).wrapping_sub(result).wrapping_add(eh);
    }
    Ok(result)
}

/// `hash_array` over records.
fn hash_record_array(a: &Datum) -> Result<u32> {
    let x = types::array::Array::decode(a.as_bytes(), &rec_elem())?;
    let mut r: u32 = 1;
    for it in &x.items {
        let eh = match it {
            None => 0,
            Some(v) => hash_record(v)?,
        };
        r = (r << 5).wrapping_sub(r).wrapping_add(eh);
    }
    Ok(r)
}
