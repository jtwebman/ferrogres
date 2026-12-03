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
pub use catalog::record::{
    COMPOSITE, NAMES, Record, attr_of_type, builtin_attr, corrupt, deform, deform_builtin,
    deform_with, named_desc, type_of,
};
use catalog::{CatalogSnapshot, pseudo::RECORD};
use errors::{Result, error, sqlstate};
use storage::Oid;
use storage::heap::{Attr, form_tuple};
use types::Datum;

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

/// `record_cmp` and friends over the catalog: each column compared with its
/// type's btree comparison (any type with a btree opclass), the shared path
/// of `CatalogSnapshot::type_cmp`.
pub fn compare_cat(
    cat: &CatalogSnapshot,
    a: &Datum,
    b: &Datum,
    mode: catalog::typecmp::RecordMode,
) -> Result<i32> {
    let (r1, r2) = (deform(cat, a)?, deform(cat, b)?);
    catalog::typecmp::record_compare(&r1, &r2, mode, &|t| cat.type_cmp(t))
}

/// `record_eq`, `record_lt`, `btrecordcmp`, `record_image_*` and the like,
/// comparing columns of any type; `None` for other functions.
pub fn cmp_native(prosrc: &str) -> Option<super::funcs::Native> {
    use super::funcs::Native::Scalar;
    use catalog::typecmp::RecordMode::{Cmp, Eq, Image};
    macro_rules! op {
        ($mode:expr, |$c:ident| $e:expr) => {
            Scalar(|cx, a| {
                let $c = compare_cat(
                    cx.io.cat,
                    a[0].as_ref().unwrap(),
                    a[1].as_ref().unwrap(),
                    $mode,
                )?;
                Ok(Some($e))
            })
        };
    }
    Some(match prosrc {
        "record_eq" => op!(Eq, |c| Datum::from_bool(c == 0)),
        "record_ne" => op!(Eq, |c| Datum::from_bool(c != 0)),
        "record_lt" => op!(Cmp, |c| Datum::from_bool(c < 0)),
        "record_le" => op!(Cmp, |c| Datum::from_bool(c <= 0)),
        "record_gt" => op!(Cmp, |c| Datum::from_bool(c > 0)),
        "record_ge" => op!(Cmp, |c| Datum::from_bool(c >= 0)),
        "btrecordcmp" => op!(Cmp, |c| Datum::from_i32(c)),
        // image comparison has no separate equality: by-value words/bytes
        "record_image_eq" => op!(Image, |c| Datum::from_bool(c == 0)),
        "record_image_ne" => op!(Image, |c| Datum::from_bool(c != 0)),
        "record_image_lt" => op!(Image, |c| Datum::from_bool(c < 0)),
        "record_image_le" => op!(Image, |c| Datum::from_bool(c <= 0)),
        "record_image_gt" => op!(Image, |c| Datum::from_bool(c > 0)),
        "record_image_ge" => op!(Image, |c| Datum::from_bool(c >= 0)),
        "btrecordimagecmp" => op!(Image, |c| Datum::from_i32(c)),
        // matches src/backend/utils/adt/rowtypes.c hash_record
        "hash_record" => Scalar(|cx, a| {
            let cat = cx.io.cat;
            let r = deform(cat, a[0].as_ref().unwrap())?;
            let mut result: u32 = 1;
            for (at, v) in r.desc.iter().zip(&r.vals).filter(|(at, _)| at.typid != 0) {
                let eh = match v {
                    None => 0,
                    // a composite column hashes like a record
                    Some(v)
                        if cat.typ(at.typid).is_some_and(|t| t.typtype == b'c')
                            || at.typid == RECORD =>
                    {
                        hash_record(v)?
                    }
                    Some(v) => match cat.type_hash(at.typid) {
                        Some(h) => h.call(std::slice::from_ref(v))?.as_i32() as u32,
                        None => {
                            return Err(error!(
                                sqlstate::UNDEFINED_FUNCTION,
                                "could not identify a hash function for type %s",
                                crate::analyze::format_type_be(cat, cx.io.sp, at.typid)
                            ));
                        }
                    },
                };
                result = (result << 5).wrapping_sub(result).wrapping_add(eh);
            }
            Ok(Some(Datum::from_i32(result as i32)))
        }),
        // matches src/backend/utils/adt/rowtypes.c hash_record_extended
        "hash_record_extended" => Scalar(|cx, a| {
            let cat = cx.io.cat;
            let (r, seed) = (deform(cat, a[0].as_ref().unwrap())?, a[1].as_ref().unwrap());
            let mut result: u64 = 0;
            for (at, v) in r.desc.iter().zip(&r.vals).filter(|(at, _)| at.typid != 0) {
                let h = cat.type_hash_extended(at.typid)?;
                let eh = match v {
                    None => 0,
                    Some(v) => h.call(&[v.clone(), seed.clone()])?.as_i64() as u64,
                };
                result = (result << 5).wrapping_sub(result).wrapping_add(eh);
            }
            Ok(Some(Datum::from_i64(result as i64)))
        }),
        _ => return None,
    })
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
