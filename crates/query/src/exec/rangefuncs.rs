//! Range, multirange and enum support for the executor: the catalog side
//! (upstream's typcache `TYPECACHE_RANGE_INFO`, `TYPECACHE_MULTIRANGE_INFO`)
//! over `types::range` and `types::multirange`, text I/O, and the
//! functions of rangetypes.c, multirangetypes.c and enum.c that need a
//! type's catalog row.

use super::funcs::{FnCx, Native, Rows};
use super::typeio::{self, IoCx};
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use std::cmp::Ordering;
use storage::Oid;
use types::Datum;
use types::array::{Array, Elem};
use types::multirange as mr;
use types::range::{self as rg, Canonical, Range, RangeInfo};

type Cmp<'a> = Box<dyn Fn(&Datum, &Datum) -> Result<i32> + 'a>;
type Hash<'a> = Box<dyn Fn(&Datum) -> Result<u32> + 'a>;

/// A range type's catalog-derived [`RangeInfo`].
pub struct RangeCx<'a> {
    pub typid: Oid,
    pub multi: Oid,
    elem: Elem,
    storage: u8,
    canonical: Canonical,
    cmp: Cmp<'a>,
    hash: Option<Hash<'a>>,
}

impl RangeCx<'_> {
    pub fn info(&self) -> RangeInfo<'_> {
        RangeInfo {
            typid: self.typid,
            elem: self.elem,
            storage: self.storage,
            cmp: &*self.cmp,
            canonical: self.canonical,
            hash: self.hash.as_deref(),
        }
    }
}

/// `enum_cmp`: by `enumsortorder`.
pub fn enum_cmp(cat: &CatalogSnapshot, a: Oid, b: Oid) -> Result<i32> {
    if a == b {
        return Ok(0);
    }
    let key = |o: Oid| {
        cat.enum_by_oid(o).map(|e| e.enumsortorder).ok_or_else(|| {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid internal value for enum: %u", o
            )
        })
    };
    Ok(match key(a)?.total_cmp(&key(b)?) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    })
}

/// The comparison function of `subtype` (`TYPECACHE_CMP_PROC`, preferring
/// the range's own operator class).
fn subtype_cmp<'a>(
    cat: &'a CatalogSnapshot,
    subtype: Oid,
    subopc: Oid,
    coll: Oid,
) -> Result<Cmp<'a>> {
    let t = cat.base_type(subtype);
    if cat.typ(t).is_some_and(|t| t.typtype == b'e') {
        return Ok(Box::new(move |a, b| enum_cmp(cat, a.as_oid(), b.as_oid())));
    }
    let opc = if subopc != 0 {
        cat.opclass(subopc)
    } else {
        cat.default_opclass(t, crate::analyze::BTREE_AM_OID)?
            .and_then(|o| cat.opclass(o))
    };
    let proc = opc.and_then(|o| cat.amproc(o.opcfamily, o.opcintype, o.opcintype, 1));
    if let Some(f) = proc.and_then(|p| {
        cat.collated_builtin(p.amproc, coll)
            .or_else(|| cat.cmp_support(p.amproc, subtype).ok().flatten())
    }) {
        return Ok(Box::new(move |a, b| f.compare(a, b)));
    }
    // composite, array-of-composite and other types with no direct
    // support function: the catalog's record/array comparison
    if let Ok(s) = cat.type_cmp(subtype) {
        return Ok(Box::new(move |a, b| s.compare(a, b)));
    }
    Err(error!(
        sqlstate::UNDEFINED_FUNCTION,
        "could not identify a comparison function for type %s",
        cat.typ(subtype)
            .map_or(String::new(), |t| t.typname.clone())
    ))
}

/// `lookup_type_cache(rngtypid, TYPECACHE_RANGE_INFO)`.
pub fn range_cx(cat: &CatalogSnapshot, rngtypid: Oid) -> Result<RangeCx<'_>> {
    let r = cat.range(rngtypid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "type %u is not a range type", rngtypid
        )
    })?;
    let st = cat.typ(r.rngsubtype).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for type %u", r.rngsubtype
        )
    })?;
    let canonical = cat
        .proc(r.rngcanonical)
        .and_then(|p| Canonical::from_prosrc(&p.prosrc))
        .unwrap_or(Canonical::None);
    let hash = types::array::elem_ops(r.rngsubtype)
        .and_then(|o| o.hash)
        .map(|h| -> Hash<'_> {
            Box::new(move |d| h(std::slice::from_ref(d)).map(|d| d.as_i32() as u32))
        });
    Ok(RangeCx {
        typid: rngtypid,
        multi: r.rngmultitypid,
        elem: Elem {
            typ: r.rngsubtype,
            len: st.typlen,
            byval: st.typbyval,
            align: st.typalign,
            delim: st.typdelim,
        },
        storage: st.typstorage,
        canonical,
        cmp: subtype_cmp(cat, r.rngsubtype, r.rngsubopc, r.rngcollation)?,
        hash,
    })
}

// --- text I/O ----------------------------------------------------------------

/// `range_in`.
pub fn range_input(cx: &IoCx, rngtypid: Oid, s: &str) -> Result<Datum> {
    let rc = range_cx(cx.cat, rngtypid)?;
    let st = rc.elem.typ;
    rg::range_in(s, &rc.info(), &mut |t| typeio::input(cx, st, t, -1))
}

/// `range_out`.
pub fn range_output(cx: &IoCx, rngtypid: Oid, d: &Datum) -> Result<String> {
    let rc = range_cx(cx.cat, rngtypid)?;
    let st = rc.elem.typ;
    rg::range_out(d.as_bytes(), &rc.info(), &mut |v| typeio::output(cx, st, v))
}

/// `multirange_in`.
pub fn multirange_input(cx: &IoCx, mrtypid: Oid, s: &str) -> Result<Datum> {
    let rngtyp = cx.cat.get_multirange_range(mrtypid);
    let rc = range_cx(cx.cat, rngtyp)?;
    mr::multirange_in(s, mrtypid, &rc.info(), &mut |t| range_input(cx, rngtyp, t))
}

/// `multirange_out`.
pub fn multirange_output(cx: &IoCx, mrtypid: Oid, d: &Datum) -> Result<String> {
    let rngtyp = cx.cat.get_multirange_range(mrtypid);
    let rc = range_cx(cx.cat, rngtyp)?;
    mr::multirange_out(d.as_bytes(), &rc.info(), &mut |v| {
        range_output(cx, rngtyp, v)
    })
}

/// `enum_in`.
pub fn enum_input(cx: &IoCx, enumtyp: Oid, s: &str) -> Result<Datum> {
    match cx.cat.enums_of(enumtyp).find(|e| e.enumlabel == s) {
        Some(e) => {
            safe(cx, e.oid)?;
            Ok(Datum::from_oid(e.oid))
        }
        None => Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input value for enum %s: \"%s\"",
            crate::analyze::format_type_be(cx.cat, cx.sp, enumtyp),
            s
        )),
    }
}

/// `check_safe_enum_use`.
fn safe(cx: &IoCx, value: Oid) -> Result<()> {
    match cx.env {
        Some(env) => env.session.check_safe_enum_use(cx.cat, cx.sp, value),
        None => Ok(()),
    }
}

/// `enum_out`.
pub fn enum_output(cx: &IoCx, d: &Datum) -> Result<String> {
    match cx.cat.enum_by_oid(d.as_oid()) {
        Some(e) => {
            safe(cx, e.oid)?;
            Ok(e.enumlabel.clone())
        }
        None => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid internal value for enum: %u",
            d.as_oid()
        )),
    }
}

// --- functions ---------------------------------------------------------------

/// The range type a call works on: from the first range or multirange
/// argument's type, else from the result type (`get_fn_expr_rettype`).
fn call_range_type(cx: &FnCx) -> Result<Oid> {
    let cat = cx.io.cat;
    let of = |t: Oid| -> Oid {
        let t = cat.base_type(t);
        match cat.typ(t).map(|t| t.typtype) {
            Some(b'r') => t,
            Some(b'm') => cat.get_multirange_range(t),
            _ => 0,
        }
    };
    cx.argtypes
        .iter()
        .copied()
        .chain([cx.rettype])
        .map(of)
        .find(|&t| t != 0)
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "could not determine range type of call"
            )
        })
}

macro_rules! ops {
    ($prosrc:expr; $($n:literal),* $(,)?) => {
        match $prosrc {
            $($n => Some(Native::Scalar(|cx, a| call(cx, a, $n))),)*
            _ => None,
        }
    };
}

/// The implementation of `prosrc`, if it's a range, multirange or enum
/// function here.
pub fn native(prosrc: &str) -> Option<Native> {
    let scalar = ops!(prosrc;
        "range_lower", "range_upper", "range_empty", "range_lower_inc", "range_upper_inc",
        "range_lower_inf", "range_upper_inf", "range_contains_elem", "elem_contained_by_range",
        "range_eq", "range_ne", "range_contains", "range_contained_by", "range_before",
        "range_after", "range_adjacent", "range_overlaps", "range_overleft", "range_overright",
        "range_minus", "range_union", "range_merge", "range_intersect",
        "range_intersect_agg_transfn", "range_cmp", "range_lt", "range_le", "range_ge",
        "range_gt", "hash_range", "hash_range_extended", "hash_multirange_extended",
        "range_constructor2", "range_constructor3",
        "range_merge_from_multirange", "int4range_canonical", "int8range_canonical",
        "daterange_canonical",
        "multirange_lower", "multirange_upper", "multirange_empty", "multirange_lower_inc",
        "multirange_upper_inc", "multirange_lower_inf", "multirange_upper_inf",
        "multirange_eq", "multirange_ne",
        "range_overlaps_multirange", "multirange_overlaps_range",
        "multirange_overlaps_multirange", "multirange_contains_elem",
        "multirange_contains_range", "multirange_contains_multirange",
        "elem_contained_by_multirange", "range_contained_by_multirange",
        "range_contains_multirange", "multirange_contained_by_range",
        "multirange_contained_by_multirange", "range_adjacent_multirange",
        "multirange_adjacent_multirange", "multirange_adjacent_range",
        "range_before_multirange", "multirange_before_range", "multirange_before_multirange",
        "range_after_multirange", "multirange_after_range", "multirange_after_multirange",
        "range_overleft_multirange", "multirange_overleft_range",
        "multirange_overleft_multirange", "range_overright_multirange",
        "multirange_overright_range", "multirange_overright_multirange",
        "multirange_union", "multirange_minus", "multirange_intersect",
        "multirange_cmp", "multirange_lt", "multirange_le", "multirange_ge", "multirange_gt",
        "hash_multirange", "multirange_intersect_agg_transfn",
        "enum_eq", "enum_ne", "enum_lt", "enum_le", "enum_ge", "enum_gt", "enum_cmp",
        "enum_smaller", "enum_larger", "hashenum", "enum_first", "enum_last",
        "enum_range_bounds", "enum_range_all",
    );
    if let Some(n) = scalar {
        return Some(n);
    }
    Some(match prosrc {
        "range_minus_multi" => Native::Set(|cx, a| {
            let rc = range_cx(cx.io.cat, call_range_type(cx)?)?;
            let i = rc.info();
            let out = rg::range_minus_multi(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?;
            let v: Vec<_> = out.iter().map(|x| Ok(vec![Some(x.encode(&i))])).collect();
            Ok(Box::new(v.into_iter()) as Rows)
        }),
        "multirange_minus_multi" => Native::Set(|cx, a| {
            let rc = range_cx(cx.io.cat, call_range_type(cx)?)?;
            let i = rc.info();
            let (m1, m2) = (m(&a[0], &i)?, m(&a[1], &i)?);
            let res = if m1.is_empty() || m2.is_empty() {
                m1
            } else {
                mr::mr_minus(&i, &m1, &m2)?
            };
            let res = mr::canonicalize(&i, res)?;
            let v: Vec<_> = if res.is_empty() {
                vec![]
            } else {
                vec![Ok(vec![Some(mr::make_multirange(rc.multi, &i, res)?)])]
            };
            Ok(Box::new(v.into_iter()) as Rows)
        }),
        "multirange_unnest" => Native::Set(|cx, a| {
            let rc = range_cx(cx.io.cat, call_range_type(cx)?)?;
            let i = rc.info();
            let v: Vec<_> = m(&a[0], &i)?
                .iter()
                .map(|x| Ok(vec![Some(x.encode(&i))]))
                .collect();
            Ok(Box::new(v.into_iter()) as Rows)
        }),
        "multirange_constructor0" | "multirange_constructor1" | "multirange_constructor2" => {
            Native::Scalar(multirange_constructor)
        }
        _ => return None,
    })
}

/// `range_agg_finalfn` / `multirange_agg`'s result over any range type:
/// the multirange of `inputs` (an empty multirange counts as one empty
/// range), `None` if there are none.
// matches src/backend/utils/adt/multirangetypes.c range_agg_transfn/finalfn
pub fn range_agg(
    cat: &CatalogSnapshot,
    typ: Oid,
    from_multi: bool,
    inputs: &[Datum],
) -> Result<Option<Datum>> {
    if inputs.is_empty() {
        return Ok(None);
    }
    let rc = range_cx(
        cat,
        if from_multi {
            cat.get_multirange_range(typ)
        } else {
            typ
        },
    )?;
    let i = rc.info();
    let mut all = Vec::new();
    for d in inputs {
        if from_multi {
            let v = mr::decode(d.as_bytes(), &i)?;
            if v.is_empty() {
                all.push(Range::empty());
            }
            all.extend(v);
        } else {
            all.push(Range::decode(d.as_bytes(), &i)?);
        }
    }
    mr::make_multirange(rc.multi, &i, all).map(Some)
}

fn r(d: &Option<Datum>, info: &RangeInfo) -> Result<Range> {
    Range::decode(d.as_ref().unwrap().as_bytes(), info)
}

fn m(d: &Option<Datum>, info: &RangeInfo) -> Result<Vec<Range>> {
    mr::decode(d.as_ref().unwrap().as_bytes(), info)
}

/// Argument `i` as a list of member ranges: a multirange's, or a range
/// as a one-member (or, if empty, no-member) list.
fn members(cx: &FnCx, a: &[Option<Datum>], i: usize, info: &RangeInfo) -> Result<Vec<Range>> {
    let t = cx.io.cat.base_type(cx.argtypes[i]);
    if cx.io.cat.typ(t).is_some_and(|t| t.typtype == b'm') {
        m(&a[i], info)
    } else {
        let x = r(&a[i], info)?;
        Ok(if x.empty { vec![] } else { vec![x] })
    }
}

fn boolean(v: bool) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_bool(v)))
}

fn int(v: i32) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_i32(v)))
}

/// The range and multirange functions, by `prosrc`.
fn call(cx: &FnCx, a: &[Option<Datum>], name: &str) -> Result<Option<Datum>> {
    if name.starts_with("enum_") || name == "hashenum" {
        return enum_call(cx, a, name);
    }
    let rc = range_cx(cx.io.cat, call_range_type(cx)?)?;
    let i = rc.info();
    let renc = |x: &Range| Ok(Some(x.encode(&i)));
    let mrenc = |v: Vec<Range>| Ok(Some(mr::make_multirange(rc.multi, &i, v)?));
    let elem = |k: usize| a[k].as_ref().unwrap();
    match name {
        "range_constructor2" | "range_constructor3" => {
            let flags = if name == "range_constructor3" {
                match &a[2] {
                    None => {
                        return Err(error!(
                            sqlstate::DATA_EXCEPTION,
                            "range constructor flags argument must not be null"
                        ));
                    }
                    Some(f) => String::from_utf8_lossy(f.as_bytes()).into_owned(),
                }
            } else {
                "[)".to_string()
            };
            renc(&rg::range_constructor(
                &i,
                a[0].clone(),
                a[1].clone(),
                &flags,
            )?)
        }
        "range_lower" | "range_upper" => {
            let x = r(&a[0], &i)?;
            let b = if name == "range_lower" {
                &x.lower
            } else {
                &x.upper
            };
            Ok((!(x.empty || b.infinite)).then(|| b.val.clone()))
        }
        "range_empty" => boolean(r(&a[0], &i)?.empty),
        "range_lower_inc" => boolean(rg::range_flags(elem(0).as_bytes()) & rg::RANGE_LB_INC != 0),
        "range_upper_inc" => boolean(rg::range_flags(elem(0).as_bytes()) & rg::RANGE_UB_INC != 0),
        "range_lower_inf" => boolean(rg::range_flags(elem(0).as_bytes()) & rg::RANGE_LB_INF != 0),
        "range_upper_inf" => boolean(rg::range_flags(elem(0).as_bytes()) & rg::RANGE_UB_INF != 0),
        "range_contains_elem" => boolean(rg::range_contains_elem(&i, &r(&a[0], &i)?, elem(1))?),
        "elem_contained_by_range" => boolean(rg::range_contains_elem(&i, &r(&a[1], &i)?, elem(0))?),
        "range_eq" => boolean(rg::range_eq(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?),
        "range_ne" => boolean(!rg::range_eq(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?),
        "range_contains" => boolean(rg::range_contains(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?),
        "range_contained_by" => boolean(rg::range_contains(&i, &r(&a[1], &i)?, &r(&a[0], &i)?)?),
        "range_before" => boolean(rg::range_before(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?),
        "range_after" => boolean(rg::range_after(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?),
        "range_adjacent" => boolean(rg::range_adjacent(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?),
        "range_overlaps" => boolean(rg::range_overlaps(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?),
        "range_overleft" => boolean(rg::range_overleft(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?),
        "range_overright" => boolean(rg::range_overright(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?),
        "range_minus" => renc(&rg::range_minus(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?),
        "range_union" => renc(&rg::range_union(&i, &r(&a[0], &i)?, &r(&a[1], &i)?, true)?),
        // matches rangetypes.c int4range_canonical & co: the type's canonical form
        "int4range_canonical" | "int8range_canonical" | "daterange_canonical" => {
            let x = r(&a[0], &i)?;
            if x.empty {
                renc(&x)
            } else {
                renc(&rg::make_range(
                    &i,
                    x.lower.clone(),
                    x.upper.clone(),
                    false,
                )?)
            }
        }
        "range_merge" => renc(&rg::range_union(&i, &r(&a[0], &i)?, &r(&a[1], &i)?, false)?),
        "range_intersect" | "range_intersect_agg_transfn" => {
            renc(&rg::range_intersect(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?)
        }
        "range_cmp" | "range_lt" | "range_le" | "range_ge" | "range_gt" => {
            let c = rg::range_cmp(&i, &r(&a[0], &i)?, &r(&a[1], &i)?)?;
            match name {
                "range_cmp" => int(c),
                "range_lt" => boolean(c < 0),
                "range_le" => boolean(c <= 0),
                "range_ge" => boolean(c >= 0),
                _ => boolean(c > 0),
            }
        }
        "hash_range" => {
            hash_check(cx, &rc)?;
            int(rg::hash_range(&i, &r(&a[0], &i)?)? as i32)
        }
        "hash_range_extended" | "hash_multirange_extended" => {
            let seed = a[1].as_ref().unwrap().as_i64();
            let sub = cx.io.cat.type_hash_extended(rc.elem.typ).map_err(|_| {
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not identify a hash function for type %s",
                    crate::analyze::format_type_be(cx.io.cat, cx.io.sp, rc.elem.typ)
                )
            })?;
            let h = |v: &Datum| -> Result<u64> {
                Ok(sub.call(&[v.clone(), Datum::from_i64(seed)])?.as_i64() as u64)
            };
            let x = if name == "hash_range_extended" {
                rg::hash_range_extended(&r(&a[0], &i)?, seed, &h)?
            } else {
                mr::hash_multirange_extended(&m(&a[0], &i)?, seed, &h)?
            };
            Ok(Some(Datum::from_i64(x as i64)))
        }
        "hash_multirange" => {
            hash_check(cx, &rc)?;
            int(mr::hash_multirange(&i, &m(&a[0], &i)?)? as i32)
        }
        "range_merge_from_multirange" => renc(&mr::union_range(&i, &m(&a[0], &i)?)?),
        "multirange_lower" | "multirange_upper" => {
            let x = m(&a[0], &i)?;
            let b = if name == "multirange_lower" {
                x.first().map(|r| &r.lower)
            } else {
                x.last().map(|r| &r.upper)
            };
            Ok(b.filter(|b| !b.infinite).map(|b| b.val.clone()))
        }
        "multirange_empty" => boolean(mr::range_count(elem(0).as_bytes()) == 0),
        "multirange_lower_inc" | "multirange_lower_inf" => {
            let x = m(&a[0], &i)?;
            boolean(x.first().is_some_and(|r| {
                if name == "multirange_lower_inc" {
                    r.lower.inclusive
                } else {
                    r.lower.infinite
                }
            }))
        }
        "multirange_upper_inc" | "multirange_upper_inf" => {
            let x = m(&a[0], &i)?;
            boolean(x.last().is_some_and(|r| {
                if name == "multirange_upper_inc" {
                    r.upper.inclusive
                } else {
                    r.upper.infinite
                }
            }))
        }
        "multirange_eq" => boolean(mr::multirange_eq(&i, &m(&a[0], &i)?, &m(&a[1], &i)?)?),
        "multirange_ne" => boolean(!mr::multirange_eq(&i, &m(&a[0], &i)?, &m(&a[1], &i)?)?),
        "multirange_cmp" | "multirange_lt" | "multirange_le" | "multirange_ge"
        | "multirange_gt" => {
            let c = mr::multirange_cmp(&i, &m(&a[0], &i)?, &m(&a[1], &i)?)?;
            match name {
                "multirange_cmp" => int(c),
                "multirange_lt" => boolean(c < 0),
                "multirange_le" => boolean(c <= 0),
                "multirange_ge" => boolean(c >= 0),
                _ => boolean(c > 0),
            }
        }
        "multirange_contains_elem" => boolean(mr::contains_elem(&i, &m(&a[0], &i)?, elem(1))?),
        "elem_contained_by_multirange" => boolean(mr::contains_elem(&i, &m(&a[1], &i)?, elem(0))?),
        "multirange_union" => {
            let (x, y) = (m(&a[0], &i)?, m(&a[1], &i)?);
            if x.is_empty() {
                return Ok(a[1].clone());
            }
            if y.is_empty() {
                return Ok(a[0].clone());
            }
            mrenc([x, y].concat())
        }
        "multirange_minus" => {
            let (x, y) = (m(&a[0], &i)?, m(&a[1], &i)?);
            if x.is_empty() || y.is_empty() {
                return Ok(a[0].clone());
            }
            mrenc(mr::mr_minus(&i, &x, &y)?)
        }
        "multirange_intersect" | "multirange_intersect_agg_transfn" => {
            mrenc(mr::mr_intersect(&i, &m(&a[0], &i)?, &m(&a[1], &i)?)?)
        }
        // range/multirange operands in any mix
        _ => {
            let x = members(cx, a, 0, &i)?;
            let y = members(cx, a, 1, &i)?;
            match name {
                "range_overlaps_multirange"
                | "multirange_overlaps_range"
                | "multirange_overlaps_multirange" => boolean(mr::overlaps_mr(&i, &x, &y)?),
                "multirange_contains_range"
                | "multirange_contains_multirange"
                | "range_contains_multirange" => boolean(mr::contains_mr(&i, &x, &y)?),
                "range_contained_by_multirange"
                | "multirange_contained_by_range"
                | "multirange_contained_by_multirange" => boolean(mr::contains_mr(&i, &y, &x)?),
                "range_adjacent_multirange"
                | "multirange_adjacent_range"
                | "multirange_adjacent_multirange" => boolean(mr::mr_adjacent(&i, &x, &y)?),
                "range_before_multirange"
                | "multirange_before_range"
                | "multirange_before_multirange" => boolean(mr::mr_before(&i, &x, &y)?),
                "range_after_multirange"
                | "multirange_after_range"
                | "multirange_after_multirange" => boolean(mr::mr_after(&i, &x, &y)?),
                "range_overleft_multirange"
                | "multirange_overleft_range"
                | "multirange_overleft_multirange" => boolean(mr::mr_overleft(&i, &x, &y)?),
                "range_overright_multirange"
                | "multirange_overright_range"
                | "multirange_overright_multirange" => boolean(mr::mr_overright(&i, &x, &y)?),
                _ => Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unexpected range function %s", name
                )),
            }
        }
    }
}

/// The error of `hash_range` for a subtype with no hash function.
fn hash_check(cx: &FnCx, rc: &RangeCx) -> Result<()> {
    if rc.hash.is_none() {
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "could not identify a hash function for type %s",
            crate::analyze::format_type_be(cx.io.cat, cx.io.sp, rc.elem.typ)
        ));
    }
    Ok(())
}

/// `multirange_constructor0`, `1` and `2`.
fn multirange_constructor(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let rc = range_cx(cx.io.cat, call_range_type(cx)?)?;
    let i = rc.info();
    let null = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "multirange values cannot contain null members"
        )
    };
    let ranges = match a.len() {
        0 => vec![],
        _ => {
            let t = cx.io.cat.base_type(cx.argtypes[0]);
            let d = a[0].as_ref().ok_or_else(null)?;
            if cx.io.cat.typ(t).is_some_and(|t| t.typtype == b'r') {
                vec![Range::decode(d.as_bytes(), &i)?]
            } else {
                // the variadic form: an array of ranges
                let e = typeio::elem_info(cx.io.cat, rc.typid)?;
                let arr = Array::decode(d.as_bytes(), &e)?;
                if arr.ndim() > 1 {
                    return Err(error!(
                        sqlstate::CARDINALITY_VIOLATION,
                        "multiranges cannot be constructed from multidimensional arrays"
                    ));
                }
                let mut v = Vec::new();
                for it in &arr.items {
                    let it = it.as_ref().ok_or_else(|| {
                        error!(
                            sqlstate::NULL_VALUE_NOT_ALLOWED,
                            "multirange values cannot contain null members"
                        )
                    })?;
                    v.push(Range::decode(it.as_bytes(), &i)?);
                }
                v
            }
        }
    };
    Ok(Some(mr::make_multirange(rc.multi, &i, ranges)?))
}

// --- enums (enum.c) -----------------------------------------------------------

fn enum_call(cx: &FnCx, a: &[Option<Datum>], name: &str) -> Result<Option<Datum>> {
    let cat = cx.io.cat;
    let o = |k: usize| a[k].as_ref().unwrap().as_oid();
    let b = |v: bool| Ok(Some(Datum::from_bool(v)));
    let enumtyp = || -> Result<Oid> {
        match cx.argtypes.first().copied().map(|t| cat.base_type(t)) {
            Some(t) if t != 0 => Ok(t),
            _ => Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "could not determine actual enum type"
            )),
        }
    };
    let endpoint = |t: Oid, last: bool| -> Result<Datum> {
        let e = if last {
            cat.enums_of(t).last()
        } else {
            cat.enums_of(t).next()
        };
        if let Some(e) = e {
            safe(cx.io, e.oid)?;
        }
        e.map(|e| Datum::from_oid(e.oid)).ok_or_else(|| {
            error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "enum %s contains no values",
                crate::analyze::format_type_be(cat, cx.io.sp, t)
            )
        })
    };
    match name {
        "enum_eq" => b(o(0) == o(1)),
        "enum_ne" => b(o(0) != o(1)),
        "enum_lt" | "enum_le" | "enum_ge" | "enum_gt" | "enum_cmp" | "enum_smaller"
        | "enum_larger" => {
            let c = enum_cmp(cat, o(0), o(1))?;
            match name {
                "enum_lt" => b(c < 0),
                "enum_le" => b(c <= 0),
                "enum_ge" => b(c >= 0),
                "enum_gt" => b(c > 0),
                "enum_cmp" => Ok(Some(Datum::from_i32(c))),
                "enum_smaller" => Ok(a[if c < 0 { 0 } else { 1 }].clone()),
                _ => Ok(a[if c > 0 { 0 } else { 1 }].clone()),
            }
        }
        "hashenum" => {
            let h = types::hashfn::hash_bytes(&o(0).to_le_bytes());
            Ok(Some(Datum::from_i32(h as i32)))
        }
        "enum_first" => endpoint(enumtyp()?, false).map(Some),
        "enum_last" => endpoint(enumtyp()?, true).map(Some),
        "enum_range_bounds" | "enum_range_all" => {
            let t = enumtyp()?;
            let (lower, upper) = if name == "enum_range_all" {
                (0, 0)
            } else {
                (
                    a[0].as_ref().map_or(0, Datum::as_oid),
                    a[1].as_ref().map_or(0, Datum::as_oid),
                )
            };
            let mut items = Vec::new();
            let mut left_found = lower == 0;
            for e in cat.enums_of(t) {
                if !left_found && lower == e.oid {
                    left_found = true;
                }
                if left_found {
                    safe(cx.io, e.oid)?;
                    items.push(Some(Datum::from_oid(e.oid)));
                }
                if upper != 0 && upper == e.oid {
                    break;
                }
            }
            let e = typeio::elem_info(cat, t)?;
            Ok(Some(Array::from_items(t, items).build(&e)?))
        }
        _ => Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unexpected enum function %s", name
        )),
    }
}
