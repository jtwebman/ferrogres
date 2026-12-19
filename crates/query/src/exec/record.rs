//! Composite (row) values: src/backend/utils/adt/rowtypes.c (`record_in`,
//! `record_out`, `record_eq`, `record_cmp`) and the datum layout of
//! `HeapTupleHeaderGetDatum` / `heap_form_tuple` (htup_details.h).
//!
//! The datum layout (stock's, header with type OID and typmod or
//! attribute version) is in `catalog::record`; an anonymous `record`'s
//! columns are in the cluster's registry of blessed row types.

use super::typeio::{self, IoCx};
pub use catalog::record::{
    Mismatch, Record, Stamp, attr_of_type, corrupt, deform, form, form_as, form_datum, named_desc,
    stamp, type_of,
};
use catalog::{CatalogSnapshot, pseudo::RECORD};
use errors::{Result, error, sqlstate};
use storage::Oid;
use storage::heap::Attr;
use types::Datum;

fn typmods(cat: &CatalogSnapshot, typid: Oid) -> Vec<i32> {
    let relid = cat.typ(typid).map_or(0, |t| t.typrelid);
    cat.columns(relid).iter().map(|a| a.atttypmod).collect()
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

/// `ExecEvalConvertRowtype` with `convert_tuples_by_name`
/// (src/backend/access/common/attmap.c build_attrmap_by_name): row `d`
/// as composite type `to` (columns `desc`, dropped ones typid 0), each
/// column taken from the input column of the same name.
pub fn convert_by_name(io: &IoCx, d: &Datum, to: Oid, desc: &[Attr], st: &Stamp) -> Result<Datum> {
    let mut r = deform_io(io, d)?;
    let name = |t| crate::analyze::format_type_be(io.cat, io.sp, t);
    let mut vals = Vec::with_capacity(desc.len());
    for out in desc {
        if out.typid == 0 {
            vals.push(None);
            continue;
        }
        let Some(i) = r
            .desc
            .iter()
            .position(|a| a.typid != 0 && a.name == out.name)
        else {
            return Err(
                error!(sqlstate::DATATYPE_MISMATCH, "could not convert row type").detail(
                    "Attribute \"%s\" of type %s does not exist in type %s.",
                    errors::args![out.name.clone(), name(to), name(r.typid)],
                ),
            );
        };
        if r.desc[i].typid != out.typid {
            return Err(
                error!(sqlstate::DATATYPE_MISMATCH, "could not convert row type").detail(
                    "Attribute \"%s\" of type %s does not match corresponding attribute of type %s.",
                    errors::args![out.name.clone(), name(to), name(r.typid)],
                ),
            );
        }
        vals.push(r.vals[i].take());
    }
    form(st, desc, &vals)
}

/// `heap_deform_tuple` of a composite datum as stock's typcache sees it:
/// with the session's newest catalogs (DDL run by a function since the
/// statement began counts, like an invalidated typcache entry) and under
/// its `composite_type_mismatch` (a `warn` mismatch becomes a notice).
pub fn deform_io(io: &IoCx, d: &Datum) -> Result<Record> {
    let Some(env) = &io.env else {
        return deform(io.cat, d);
    };
    let now = env.session.catalog.borrow().clone();
    let cat = now.as_deref().unwrap_or(io.cat);
    let mode = Mismatch::from_guc(env.guc.guc().get("composite_type_mismatch").as_deref());
    let desc_of = |t, m| catalog::record::lookup_rowtype(cat, t, m);
    let (r, warning) = catalog::record::deform_mode(d, &desc_of, mode)?;
    if let Some(w) = warning {
        env.session.notices.borrow_mut().push(w);
    }
    Ok(r)
}

/// `ExecEvalFieldSelect`'s check of field `n` of composite `d` against
/// the type the query expects, with the row type as it is now (a cached
/// plan can outlive an ALTER of it).
// matches src/backend/executor/execExprInterp.c ExecEvalFieldSelect
pub fn check_field_type(io: &IoCx, d: &Datum, n: usize, want: Oid) -> Result<()> {
    let now = io
        .env
        .as_ref()
        .and_then(|e| e.session.catalog.borrow().clone());
    let cat = now.as_deref().unwrap_or(io.cat);
    let Some((t, m)) = catalog::record::type_and_typmod(d) else {
        return Ok(());
    };
    let rd = catalog::record::lookup_rowtype(cat, t, m)?;
    match rd.attrs.get(n.wrapping_sub(1)) {
        Some(a) if a.typid != 0 && a.typid != want => {
            let name = |t| crate::analyze::format_type_be(cat, io.sp, t);
            Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "attribute %d has wrong type", n as i32
            )
            .detail(
                "Table has type %s, but query expects %s.",
                errors::args![name(a.typid), name(want)],
            ))
        }
        _ => Ok(()),
    }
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
    let r = deform_io(io, &d)?;
    if let Some(e) = expected {
        tupledesc_match(io, e, &r.desc)?;
    }
    Ok(r.vals)
}

/// `record_out`.
pub fn record_out(io: &IoCx, d: &Datum) -> Result<String> {
    let r = deform_io(io, d)?;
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
    form_as(io.cat, typid, &desc, &vals)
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
    compare_records(cat, &deform(cat, a)?, &deform(cat, b)?, mode)
}

/// [`compare_cat`] of two deformed records.
fn compare_records(
    cat: &CatalogSnapshot,
    r1: &Record,
    r2: &Record,
    mode: catalog::typecmp::RecordMode,
) -> Result<i32> {
    // record_eq looks up the columns' equality operators, record_cmp their
    // comparison functions.
    // ponytail: equality still compares with the btree comparison, so a
    // column type with only a hash opclass is refused.
    catalog::typecmp::record_compare(r1, r2, mode, &|t| {
        cat.type_cmp(t).map_err(|e| {
            if mode != catalog::typecmp::RecordMode::Eq || e.code != sqlstate::UNDEFINED_FUNCTION {
                return e;
            }
            error!(
                sqlstate::UNDEFINED_FUNCTION,
                "could not identify an equality operator for type %s",
                cat.typ(t).map_or(String::new(), |t| t.typname.clone())
            )
        })
    })
}

/// `record_eq`, `record_lt`, `btrecordcmp`, `record_image_*` and the like,
/// comparing columns of any type; `None` for other functions.
pub fn cmp_native(prosrc: &str) -> Option<super::funcs::Native> {
    use super::funcs::Native::Scalar;
    use catalog::typecmp::RecordMode::{Cmp, Eq, Image};
    macro_rules! op {
        ($mode:expr, |$c:ident| $e:expr) => {
            Scalar(|cx, a| {
                let (x, y) = (a[0].as_ref().unwrap(), a[1].as_ref().unwrap());
                let (x, y) = (deform_io(cx.io, x)?, deform_io(cx.io, y)?);
                let $c = compare_records(cx.io.cat, &x, &y, $mode)?;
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
        // rowtypes.c record_larger / record_smaller
        "record_larger" => Scalar(|cx, a| {
            let (x, y) = (a[0].as_ref().unwrap(), a[1].as_ref().unwrap());
            let c = compare_cat(cx.io.cat, x, y, Cmp)?;
            Ok(Some(if c > 0 { x.clone() } else { y.clone() }))
        }),
        "record_smaller" => Scalar(|cx, a| {
            let (x, y) = (a[0].as_ref().unwrap(), a[1].as_ref().unwrap());
            let c = compare_cat(cx.io.cat, x, y, Cmp)?;
            Ok(Some(if c < 0 { x.clone() } else { y.clone() }))
        }),
        // matches src/backend/utils/adt/rowtypes.c hash_record
        "hash_record" => Scalar(|cx, a| {
            let cat = cx.io.cat;
            let r = deform(cat, a[0].as_ref().unwrap())?;
            let mut result: u32 = 0;
            for (at, v) in r.desc.iter().zip(&r.vals).filter(|(at, _)| at.typid != 0) {
                let eh = match v {
                    None => 0,
                    // a row (or array of rows) column
                    Some(v) if cat.record_dir().is_row(at.typid) => {
                        cat.record_dir().hash_record(v)?
                    }
                    Some(v) if cat.record_dir().is_row_array(at.typid) => {
                        cat.record_dir().hash_row_array(v)?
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
                let h = cat.type_hash_extended(at.typid).map_err(|_| {
                    error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "could not identify an extended hash function for type %s",
                        crate::analyze::format_type_be(cat, cx.io.sp, at.typid)
                    )
                })?;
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

/// The comparison and hash functions over records (and arrays of them)
/// for callers without the catalog at hand (hash keys, sort and merge
/// support, `IS DISTINCT FROM`, `= ANY`), against `cat`'s record directory;
/// `None` for other functions.
pub fn record_support(cat: &CatalogSnapshot, prosrc: &str) -> Option<types::Support> {
    use catalog::typecmp::RecordMode::{self, Cmp, Eq, Image};
    use types::Support;
    let (mode, test): (RecordMode, fn(i32) -> Datum) = match prosrc {
        "record_eq" => (Eq, |c| Datum::from_bool(c == 0)),
        "record_ne" => (Eq, |c| Datum::from_bool(c != 0)),
        "record_lt" => (Cmp, |c| Datum::from_bool(c < 0)),
        "record_le" => (Cmp, |c| Datum::from_bool(c <= 0)),
        "record_gt" => (Cmp, |c| Datum::from_bool(c > 0)),
        "record_ge" => (Cmp, |c| Datum::from_bool(c >= 0)),
        "btrecordcmp" => (Cmp, Datum::from_i32),
        "record_image_eq" => (Image, |c| Datum::from_bool(c == 0)),
        "record_image_ne" => (Image, |c| Datum::from_bool(c != 0)),
        "record_image_lt" => (Image, |c| Datum::from_bool(c < 0)),
        "record_image_le" => (Image, |c| Datum::from_bool(c <= 0)),
        "record_image_gt" => (Image, |c| Datum::from_bool(c > 0)),
        "record_image_ge" => (Image, |c| Datum::from_bool(c >= 0)),
        "btrecordimagecmp" => (Image, Datum::from_i32),
        "hash_record" => {
            let dir = cat.record_dir();
            return Some(Support::new(move |a| {
                Ok(Datum::from_i32(dir.hash_record(&a[0])? as i32))
            }));
        }
        // arrays: of rows by the directory, else the built-in
        "array_eq" | "array_ne" | "array_lt" | "array_le" | "array_gt" | "array_ge"
        | "btarraycmp" | "hash_array" => {
            let dir = cat.record_dir();
            // strings and jsonb order by their stored bytes (P1-350b)
            let builtin = Some(cat.encoding())
                .filter(|e| types::mb::stored_differently(e))
                .and_then(|e| types::encoded_array(prosrc, e))
                .unwrap_or(Support::from(types::builtin(prosrc)?));
            let name = prosrc.to_string();
            return Some(Support::new(move |a| {
                if dir.row_elem(&a[0]).is_none() {
                    return builtin.call(a);
                }
                if name == "hash_array" {
                    return Ok(Datum::from_i32(dir.hash_row_array(&a[0])? as i32));
                }
                let mode = if matches!(name.as_str(), "array_eq" | "array_ne") {
                    Eq
                } else {
                    Cmp
                };
                let o = dir.compare_row_arrays(&a[0], &a[1], mode)?;
                Ok(match name.as_str() {
                    "array_eq" => Datum::from_bool(o.is_eq()),
                    "array_ne" => Datum::from_bool(o.is_ne()),
                    "array_lt" => Datum::from_bool(o.is_lt()),
                    "array_le" => Datum::from_bool(o.is_le()),
                    "array_gt" => Datum::from_bool(o.is_gt()),
                    "array_ge" => Datum::from_bool(o.is_ge()),
                    _ => Datum::from_i32(o as i32),
                })
            }));
        }
        _ => return None,
    };
    let dir = cat.record_dir();
    Some(Support::new(move |a| {
        Ok(test(dir.compare(&a[0], &a[1], mode)?))
    }))
}

/// `CheckVarSlotCompatibility` for the Vars over FROM functions that return
/// a named composite type: the column types the query was parsed with
/// against the type's columns now (ALTER TABLE since may have changed
/// them). Stock checks as a row's Var is first evaluated, on the scan's
/// slot (whose type is `record`); this checks at executor start, for
/// the Vars the query references (so also for an empty result).
// ponytail: Vars inside sublinks are not checked.
pub fn check_function_vars(io: &IoCx, q: &crate::nodes::Query) -> Result<()> {
    use crate::nodes::RteKind;
    // (no function in this level's FROM: no walk of its Vars per statement;
    // subqueries (expanded views) and CTEs below are still checked)
    let funcs = (q.rtable.iter()).any(|r| matches!(r.kind, RteKind::Function { .. }));
    let name = |t| crate::analyze::format_type_be(io.cat, io.sp, t);
    for e in q.exprs().into_iter().filter(|_| funcs) {
        for v in e.vars() {
            if v.varlevelsup != 0 || v.varattno <= 0 {
                continue;
            }
            let RteKind::Function { functions, .. } = &q.rte(v.varno).kind else {
                continue;
            };
            let (mut first, attno) = (0usize, v.varattno as usize);
            for f in functions {
                if attno > first + f.colcount {
                    first += f.colcount;
                    continue;
                }
                let t = io.cat.base_type(f.funcexpr.typ());
                if f.coldefs.is_empty() && io.cat.typ(t).is_some_and(|t| t.typrelid != 0) {
                    let a = named_desc(io.cat, t)?
                        .get(attno - first - 1)
                        .map(|a| a.typid);
                    if a == Some(0) {
                        return Err(error!(
                            sqlstate::UNDEFINED_COLUMN,
                            "attribute %d of type %s has been dropped",
                            attno as i32,
                            name(RECORD)
                        ));
                    }
                    if let Some(a) = a.filter(|&a| a != v.vartype) {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "attribute %d of type %s has wrong type",
                            attno as i32,
                            name(RECORD)
                        )
                        .detail(
                            "Table has type %s, but query expects %s.",
                            errors::args![name(a), name(v.vartype)],
                        ));
                    }
                }
                break;
            }
        }
    }
    for rte in &q.rtable {
        if let RteKind::Subquery(sq) = &rte.kind {
            check_function_vars(io, sq)?;
        }
    }
    for c in &q.cte_list {
        check_function_vars(io, &c.query)?;
    }
    Ok(())
}
