//! The array functions of arrayfuncs.c and array_userfuncs.c that take
//! NULLs, return NULL, need an element type's catalog row (storage, I/O)
//! or return sets: thin wrappers over `types::array`. The comparison
//! operators (`array_eq`, `btarraycmp`, `@>`, ...) are plain built-ins in
//! `types`.

use super::funcs::{FnCx, Native, Rows};
use super::record;
use super::typeio::{self, elem_info};
use errors::{Result, error, sqlstate};
use storage::Oid;
use types::Datum;
use types::array::{self as arr, Array, Bound, Elem};
use types::typoid::{INT4, TEXT};

/// `array_eq`, `array_cmp` and their operators for element types the
/// `types` crate doesn't know (any type with a btree opclass: records,
/// enums, ranges, ...); `None` for other functions. Built-in element types
/// keep `types::array`'s comparison.
pub fn cmp_native(prosrc: &str) -> Option<Native> {
    use std::cmp::Ordering;
    // Which comparison: `Some(all)` is array_contain_compare.
    fn run(
        cx: &FnCx,
        a: &[Option<Datum>],
        eq: bool,
        f: fn(Ordering) -> Datum,
        contain: Option<(bool, bool)>,
    ) -> Result<Option<Datum>> {
        let (x, y) = (a[0].as_ref().unwrap(), a[1].as_ref().unwrap());
        if eq
            && contain.is_none()
            && let Some(r) = arr::aclitem_array_eq(x, y)
        {
            return Ok(Some(Datum::from_bool(r?)));
        }
        let t = arr::elemtype(x.as_bytes());
        // elements of a collatable type compare under the call's ICU or libc strcoll
        // collation (array_eq / array_cmp pass it to the element functions)
        let icu = (cx.io.cat.icu_locale(cx.collation).is_some()
            || cx.io.cat.libc_collate(cx.collation).is_some())
            && cx.io.cat.typ(t).is_some_and(|ty| ty.typcollation != 0)
            && t == arr::elemtype(y.as_bytes());
        if icu && contain.is_none() {
            let s = super::expr::type_cmp(cx.io.cat, t, cx.collation)?;
            let e = cx.io.cat.elem_of(t)?;
            let (p, q) = (
                Array::decode(x.as_bytes(), &e)?,
                Array::decode(y.as_bytes(), &e)?,
            );
            let cmp = |u: &Datum, v: &Datum| s.compare(u, v);
            return Ok(Some(if eq {
                Datum::from_bool(arr::eq_items(&p, &q, &cmp)?)
            } else {
                f(arr::cmp_items(&p, &q, &cmp)?)
            }));
        }
        // orderings of strings and jsonb in a database storing another
        // encoding: by the stored bytes (type_cmp, P1-350b)
        let bytes_order =
            !eq && contain.is_none() && types::mb::stored_differently(cx.io.cat.encoding());
        if arr::elem_ops(t).is_some() && !bytes_order {
            if let Some((swap, all)) = contain {
                let (p, q) = if swap { (y, x) } else { (x, y) };
                return Ok(Some(Datum::from_bool(arr::array_contain_compare(
                    p, q, all,
                )?)));
            }
            return Ok(Some(if eq {
                Datum::from_bool(arr::array_eq(x, y)?)
            } else {
                f(arr::array_cmp(x, y)?)
            }));
        }
        if t != arr::elemtype(y.as_bytes()) {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "cannot compare arrays of different element types"
            ));
        }
        let cat = cx.io.cat;
        let s = cat.type_cmp(t).map_err(|_| {
            let name = crate::analyze::format_type_be(cat, cx.io.sp, t);
            if eq {
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not identify an equality operator for type %s", name
                )
            } else {
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not identify an ordering operator for type %s", name
                )
            }
        })?;
        let e = cat.elem_of(t)?;
        let (p, q) = (
            Array::decode(x.as_bytes(), &e)?,
            Array::decode(y.as_bytes(), &e)?,
        );
        let cmp = |u: &Datum, v: &Datum| s.compare(u, v);
        if let Some((swap, all)) = contain {
            let (p, q) = if swap { (&q, &p) } else { (&p, &q) };
            return Ok(Some(Datum::from_bool(arr::contain_items(p, q, all, &cmp)?)));
        }
        Ok(Some(if eq {
            Datum::from_bool(arr::eq_items(&p, &q, &cmp)?)
        } else {
            f(arr::cmp_items(&p, &q, &cmp)?)
        }))
    }
    use Native::*;
    Some(match prosrc {
        // matches src/backend/utils/adt/arrayfuncs.c hash_array, over any element type
        // with a built-in hash function
        "hash_array" => Scalar(|cx, a| {
            let x = a[0].as_ref().unwrap();
            let t = arr::elemtype(x.as_bytes());
            // strings under a nondeterministic collation hash by sort key
            let cat = cx.io.cat;
            let hash_proc = |name| cat.procs_named(name).next().map(|p| p.oid);
            let nondet = cat.icu_locale(cx.collation).is_some_and(|l| !l.2);
            let elem_hash = match t {
                types::typoid::TEXT | types::typoid::VARCHAR if nondet => hash_proc("hashtext"),
                types::typoid::BPCHAR if nondet => hash_proc("hashbpchar"),
                _ => None,
            }
            .and_then(|p| cat.collated_builtin(p, cx.collation));
            if let Some(s) = elem_hash {
                let e = cat.elem_of(t)?;
                let mut r: u32 = 1;
                for it in Array::decode(x.as_bytes(), &e)?.items {
                    let eh = match it {
                        None => 0,
                        Some(v) => s.call(&[v])?.as_i32() as u32,
                    };
                    r = (r << 5).wrapping_sub(r).wrapping_add(eh);
                }
                return Ok(Some(Datum::from_i32(r as i32)));
            }
            if arr::elem_ops(t).is_some_and(|o| o.hash.is_some()) {
                return Ok(Some(Datum::from_i32(arr::hash_array(x)? as i32)));
            }
            let cat = cx.io.cat;
            // arrays of rows: hash_record per element
            let dir = cat.record_dir();
            if dir.row_elem(x).is_some() {
                return Ok(Some(Datum::from_i32(dir.hash_row_array(x)? as i32)));
            }
            let Some(s) = cat.type_hash(t) else {
                return Err(error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not identify a hash function for type %s",
                    crate::analyze::format_type_be(cat, cx.io.sp, t)
                ));
            };
            let e = cat.elem_of(t)?;
            let mut r: u32 = 1;
            for it in Array::decode(x.as_bytes(), &e)?.items {
                let eh = match it {
                    None => 0,
                    Some(v) => s.call(&[v])?.as_i32() as u32,
                };
                r = (r << 5).wrapping_sub(r).wrapping_add(eh);
            }
            Ok(Some(Datum::from_i32(r as i32)))
        }),
        "array_eq" => Scalar(|cx, a| run(cx, a, true, |_| unreachable!(), None)),
        "arrayoverlap" => {
            Scalar(|cx, a| run(cx, a, true, |_| unreachable!(), Some((false, false))))
        }
        "arraycontains" => Scalar(|cx, a| run(cx, a, true, |_| unreachable!(), Some((true, true)))),
        "arraycontained" => {
            Scalar(|cx, a| run(cx, a, true, |_| unreachable!(), Some((false, true))))
        }
        "array_ne" => Scalar(|cx, a| {
            Ok(run(cx, a, true, |_| unreachable!(), None)?.map(|d| Datum::from_bool(!d.as_bool())))
        }),
        "array_lt" => Scalar(|cx, a| run(cx, a, false, |o| Datum::from_bool(o.is_lt()), None)),
        "array_le" => Scalar(|cx, a| run(cx, a, false, |o| Datum::from_bool(o.is_le()), None)),
        "array_gt" => Scalar(|cx, a| run(cx, a, false, |o| Datum::from_bool(o.is_gt()), None)),
        "array_ge" => Scalar(|cx, a| run(cx, a, false, |o| Datum::from_bool(o.is_ge()), None)),
        // array_larger/array_smaller: the greater/lesser of the two by array_cmp
        "array_larger" => Scalar(|cx, a| {
            let gt = run(cx, a, false, |o| Datum::from_bool(o.is_gt()), None)?;
            Ok(Some(
                a[if gt.is_some_and(|d| d.as_bool()) {
                    0
                } else {
                    1
                }]
                .clone()
                .unwrap(),
            ))
        }),
        "array_smaller" => Scalar(|cx, a| {
            let lt = run(cx, a, false, |o| Datum::from_bool(o.is_lt()), None)?;
            Ok(Some(
                a[if lt.is_some_and(|d| d.as_bool()) {
                    0
                } else {
                    1
                }]
                .clone()
                .unwrap(),
            ))
        }),
        "btarraycmp" => Scalar(|cx, a| run(cx, a, false, |o| Datum::from_i32(o as i32), None)),
        // extended hashing of any element type with a hash opclass
        "hash_array_extended" | "hashenumextended" => Scalar(|cx, a| {
            let t = cx.argtypes[0];
            // strings under a nondeterministic collation (hash_array_extended)
            let cat = cx.io.cat;
            let et = cat.element_type(cat.base_type(t));
            let nondet = cat.icu_locale(cx.collation).is_some_and(|l| !l.2);
            let name = match et {
                types::typoid::TEXT | types::typoid::VARCHAR => "hashtextextended",
                _ => "hashbpcharextended",
            };
            let elem_hash = (nondet
                && matches!(
                    et,
                    types::typoid::TEXT | types::typoid::VARCHAR | types::typoid::BPCHAR
                ))
            .then(|| cat.procs_named(name).next().map(|p| p.oid))
            .flatten()
            .and_then(|p| cat.collated_builtin(p, cx.collation));
            if let (Some(s), Some(x)) = (elem_hash, &a[0]) {
                let seed = a[1].clone().unwrap();
                let mut r: u64 = 1;
                for it in Array::decode(x.as_bytes(), &cat.elem_of(et)?)?.items {
                    let eh = match it {
                        None => 0,
                        Some(v) => s.call(&[v, seed.clone()])?.as_i64() as u64,
                    };
                    r = (r << 5).wrapping_sub(r).wrapping_add(eh);
                }
                return Ok(Some(Datum::from_i64(r as i64)));
            }
            let h = cx.io.cat.type_hash_extended(t).map_err(|_| {
                let et = match cx.io.cat.element_type(t) {
                    0 => t,
                    e => e,
                };
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not identify an extended hash function for type %s",
                    crate::analyze::format_type_be(cx.io.cat, cx.io.sp, et)
                )
            })?;
            Ok(Some(
                h.call(&[a[0].clone().unwrap(), a[1].clone().unwrap()])?,
            ))
        }),
        _ => return None,
    })
}

/// The implementation of `prosrc`, if it's an array function here.
pub fn native(prosrc: &str) -> Option<Native> {
    use Native::*;
    Some(match prosrc {
        "array_append" => Scalar(|cx, a| {
            let (x, e) = arg_or_empty(cx, a, 0)?;
            out(arr::array_append(x, a[1].clone())?, &e)
        }),
        "array_prepend" => Scalar(|cx, a| {
            let (x, e) = arg_or_empty(cx, a, 1)?;
            out(arr::array_prepend(a[0].clone(), x)?, &e)
        }),
        "array_cat" => Scalar(array_cat),
        "array_ndims" => Scalar(|_, a| Ok(arr::array_ndims(bytes(&a[0])).map(Datum::from_i32))),
        "array_dims" => Scalar(|_, a| {
            Ok(arr::array_dims(bytes(&a[0])).map(|s| Datum::from_bytes(s.into_bytes())))
        }),
        "array_lower" => Scalar(|_, a| bound(a, Bound::Lower)),
        "array_upper" => Scalar(|_, a| bound(a, Bound::Upper)),
        "array_length" => Scalar(|_, a| bound(a, Bound::Length)),
        "array_cardinality" => {
            Scalar(|_, a| Ok(Some(Datum::from_i32(arr::cardinality(bytes(&a[0]))?))))
        }
        "array_position" | "array_position_start" => Scalar(array_position),
        "width_bucket_array" => Scalar(width_bucket_array),
        "array_positions" => Scalar(|cx, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            let (x, _) = decode(cx, d)?;
            let p = arr::array_positions(&x, &a[1], &lazy_cmp(cx, x.elemtype))?;
            let items = p.into_iter().map(|p| Some(Datum::from_i32(p))).collect();
            out(Array::from_items(INT4, items), &elem_info(cx.io.cat, INT4)?)
        }),
        "array_remove" => Scalar(|cx, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            let (x, e) = decode(cx, d)?;
            out(
                arr::array_replace(x.clone(), &a[1], None, &lazy_cmp(cx, x.elemtype))?,
                &e,
            )
        }),
        "array_replace" => Scalar(|cx, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            let (x, e) = decode(cx, d)?;
            out(
                arr::array_replace(x.clone(), &a[1], Some(&a[2]), &lazy_cmp(cx, x.elemtype))?,
                &e,
            )
        }),
        "array_to_text" | "array_to_text_null" => Scalar(array_to_text),
        "text_to_array" | "text_to_array_null" => Scalar(|cx, a| {
            let Some(s) = &a[0] else { return Ok(None) };
            let sep = a[1].as_ref().map(Datum::as_bytes);
            let null = a.get(2).and_then(|n| n.as_ref()).map(Datum::as_bytes);
            let coll = cx.io.cat.icu_collator(cx.collation).filter(|c| !c.1);
            let eq = |a: &[u8], b: &[u8]| {
                coll.as_ref()
                    .unwrap()
                    .0
                    .compare(&String::from_utf8_lossy(a), &String::from_utf8_lossy(b))
                    == std::cmp::Ordering::Equal
            };
            let eq: Option<types::CollEq> = coll.is_some().then_some(&eq);
            let r = arr::string_to_array_cancel(
                s.as_bytes(),
                sep,
                null,
                eq,
                &super::funcs::canceled(cx),
            )?;
            out(r, &elem_info(cx.io.cat, TEXT)?)
        }),
        "array_fill" | "array_fill_with_lower_bounds" => Scalar(array_fill),
        "trim_array" => Scalar(|cx, a| {
            let (x, e) = decode(cx, a[0].as_ref().unwrap())?;
            out(arr::trim_array(&x, a[1].as_ref().unwrap().as_i32())?, &e)
        }),
        "array_reverse" => Scalar(|cx, a| {
            let (x, e) = decode(cx, a[0].as_ref().unwrap())?;
            out(arr::array_reverse(&x), &e)
        }),
        "array_sort" | "array_sort_order" | "array_sort_order_nulls_first" => Scalar(array_sort),
        "array_shuffle" => Scalar(|cx, a| {
            let (x, e) = decode(cx, a[0].as_ref().unwrap())?;
            let n = x.dims.first().copied().unwrap_or(0);
            out(shuffle(cx, x, n, true)?, &e)
        }),
        "array_sample" => Scalar(|cx, a| {
            let (x, e) = decode(cx, a[0].as_ref().unwrap())?;
            let n = a[1].as_ref().unwrap().as_i32();
            let d0 = x.dims.first().copied().unwrap_or(0);
            if n < 0 || n > d0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "sample size must be between 0 and %d", d0
                ));
            }
            out(shuffle(cx, x, n, false)?, &e)
        }),
        "array_unnest" => Set(|cx, a| {
            let (x, e) = decode(cx, a[0].as_ref().unwrap())?;
            // In FROM a composite element is expanded into its columns.
            let cat = cx.io.cat;
            let split = !cx.scalar
                && (e.typ == catalog::pseudo::RECORD
                    || cat.typ(e.typ).is_some_and(|t| t.typtype == b'c'));
            // execSRF.c checks each row against the column definition list
            let expected: Option<Vec<Oid>> = if !cx.coldefs.is_empty() {
                Some(cx.coldefs.iter().map(|c| c.1).collect())
            } else if e.typ == catalog::pseudo::RECORD {
                None
            } else {
                let relid = cat.typ(e.typ).map_or(0, |t| t.typrelid);
                Some(cat.columns(relid).iter().map(|a| a.atttypid).collect())
            };
            let rows = x
                .items
                .into_iter()
                .map(|v| match split {
                    true => record::split_result(cx.io, v, expected.as_deref()),
                    false => Ok(vec![v]),
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(Box::new(rows.into_iter().map(Ok)))
        }),
        "generate_subscripts" | "generate_subscripts_nodir" => Set(generate_subscripts),
        _ => return None,
    })
}

fn bytes(d: &Option<Datum>) -> &[u8] {
    d.as_ref().unwrap().as_bytes()
}

fn out(a: Array, e: &Elem) -> Result<Option<Datum>> {
    Ok(Some(a.build(e)?))
}

/// An array argument and its element's storage.
fn decode(cx: &FnCx, d: &Datum) -> Result<(Array, Elem)> {
    let e = elem_info(cx.io.cat, arr::elemtype(d.as_bytes()))?;
    Ok((Array::decode(d.as_bytes(), &e)?, e))
}

/// The element type of argument `i`'s array type
/// (`fetch_array_arg_replace_nulls`).
fn arg_elemtype(cx: &FnCx, i: usize) -> Result<Oid> {
    let t = cx.argtypes.get(i).copied().unwrap_or(0);
    if t == 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "could not determine input data type"
        ));
    }
    let e = cx.io.cat.element_type(cx.io.cat.base_type(t));
    if e == 0 {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "input data type is not an array"
        ));
    }
    Ok(e)
}

/// Argument `i` as an array, an empty one if it's NULL.
fn arg_or_empty(cx: &FnCx, a: &[Option<Datum>], i: usize) -> Result<(Array, Elem)> {
    match &a[i] {
        Some(d) => decode(cx, d),
        None => {
            let t = arg_elemtype(cx, i)?;
            Ok((Array::empty(t), elem_info(cx.io.cat, t)?))
        }
    }
}

fn bound(a: &[Option<Datum>], which: Bound) -> Result<Option<Datum>> {
    let dim = a[1].as_ref().unwrap().as_i32();
    Ok(arr::array_bound(bytes(&a[0]), dim, which).map(Datum::from_i32))
}

/// `array_cat`: a NULL side gives the other one.
fn array_cat(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (x, y) = match (&a[0], &a[1]) {
        (None, y) => return Ok(y.clone()),
        (x, None) => return Ok(x.clone()),
        (Some(x), Some(y)) => (x, y),
    };
    let (t1, t2) = (arr::elemtype(x.as_bytes()), arr::elemtype(y.as_bytes()));
    if t1 != t2 {
        let f = |t| crate::analyze::format_type_be(cx.io.cat, cx.io.sp, t);
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "cannot concatenate incompatible arrays"
        )
        .detail(
            "Arrays with element types %s and %s are not compatible for concatenation.",
            errors::args![f(t1), f(t2)],
        ));
    }
    let (x, e) = decode(cx, x)?;
    if x.ndim() == 0 {
        return Ok(a[1].clone());
    }
    let (y, _) = decode(cx, y)?;
    if y.ndim() == 0 {
        return Ok(a[0].clone());
    }
    out(arr::array_cat(x, y)?, &e)
}

/// `width_bucket(operand, thresholds)` (arrayfuncs.c `width_bucket_array`):
/// the number of thresholds that are <= the operand.
fn width_bucket_array(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (Some(op), Some(d)) = (&a[0], &a[1]) else {
        return Ok(None);
    };
    let (t, _) = decode(cx, d)?;
    if t.ndim() > 1 {
        return Err(error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "thresholds must be one-dimensional array"
        ));
    }
    if t.items.iter().any(Option::is_none) {
        return Err(error!(
            sqlstate::NULL_VALUE_NOT_ALLOWED,
            "thresholds array must not contain NULLs"
        ));
    }
    let cmp = lazy_cmp(cx, t.elemtype);
    let (mut left, mut right) = (0, t.items.len());
    while left < right {
        let mid = (left + right) / 2;
        if cmp(t.items[mid].as_ref().unwrap(), op)? <= 0 {
            left = mid + 1;
        } else {
            right = mid;
        }
    }
    Ok(Some(Datum::from_i32(left as i32)))
}

/// `array_position(a, v [, start])`.
fn array_position(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(d) = &a[0] else { return Ok(None) };
    let (x, _) = decode(cx, d)?;
    if x.ndim() > 1 {
        // array_position_common checks this first.
        arr::array_position(&x, &a[1], None, &lazy_cmp(cx, x.elemtype))?;
    }
    if x.ndim() == 0 || (a[1].is_none() && !x.items.iter().any(Option::is_none)) {
        return Ok(None);
    }
    let start = match a.get(2) {
        None => None,
        Some(None) => {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "initial position must not be null"
            ));
        }
        Some(Some(s)) => Some(s.as_i32()),
    };
    let cmp = lazy_cmp(cx, x.elemtype);
    Ok(arr::array_position(&x, &a[1], start, &cmp)?.map(Datum::from_i32))
}

/// The comparison of array elements of type `t`: its btree opclass's
/// (`TYPECACHE_CMP_PROC`); using it fails like a failed typcache lookup when
/// the type has none.
fn lazy_cmp<'a>(cx: &'a FnCx, t: Oid) -> impl Fn(&Datum, &Datum) -> Result<i32> + 'a {
    let found = cx.io.cat.type_cmp(t);
    move |x, y| match &found {
        Ok(s) => s.compare(x, y),
        Err(_) => Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "could not identify an equality operator for type %s",
            crate::analyze::format_type_be(cx.io.cat, cx.io.sp, t)
        )),
    }
}

/// `array_to_string(a, sep [, null_str])`: NULL if `a` or `sep` is.
fn array_to_text(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (Some(d), Some(sep)) = (&a[0], &a[1]) else {
        return Ok(None);
    };
    let (x, e) = decode(cx, d)?;
    let null = a.get(2).and_then(|n| n.as_ref()).map(Datum::as_bytes);
    let s = arr::array_to_string(&x, sep.as_bytes(), null, &mut |v| {
        typeio::output(cx.io, e.typ, v)
    })?;
    Ok(Some(Datum::from_bytes(s)))
}

/// `array_fill(value, dims [, lbs])`.
fn array_fill(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    if a[1].is_none() || a.get(2).is_some_and(Option::is_none) {
        return Err(error!(
            sqlstate::NULL_VALUE_NOT_ALLOWED,
            "dimension array or low bound array cannot be null"
        ));
    }
    let t = cx.argtypes[0];
    let ie = elem_info(cx.io.cat, INT4)?;
    let dims = Array::decode(bytes(&a[1]), &ie)?;
    let lbs = a.get(2).map(|l| Array::decode(bytes(l), &ie)).transpose()?;
    let e = elem_info(cx.io.cat, t)?;
    out(arr::array_fill(t, a[0].clone(), &dims, lbs.as_ref())?, &e)
}

/// `array_sort(a [, descending [, nulls_first]])`.
fn array_sort(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (x, e) = decode(cx, a[0].as_ref().unwrap())?;
    let desc = a.get(1).is_some_and(|d| d.as_ref().unwrap().as_bool());
    let nulls_first = a.get(2).map_or(desc, |d| d.as_ref().unwrap().as_bool());
    let t = x.elemtype;
    // strings sort under the call's ICU collation
    let found = match cx.io.cat.icu_locale(cx.collation) {
        Some(_) => super::expr::type_cmp(cx.io.cat, t, cx.collation),
        None => cx.io.cat.type_cmp(t),
    };
    let cmp = |a: &Datum, b: &Datum| match &found {
        Ok(s) => s.compare(a, b),
        Err(_) => Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "could not identify a comparison function for type %s",
            crate::analyze::format_type_be(cx.io.cat, cx.io.sp, t)
        )),
    };
    out(arr::array_sort(&x, desc, nulls_first, &e, &cmp)?, &e)
}

/// `array_shuffle_n`: `n` random sub-arrays of the first dimension (all
/// of them, shuffled, for `array_shuffle`); `keep_lb` keeps the lower
/// bounds.
fn shuffle(cx: &FnCx, mut x: Array, n: i32, keep_lb: bool) -> Result<Array> {
    if x.ndim() == 0 || n == 0 {
        return Ok(Array::empty(x.elemtype));
    }
    let d0 = x.dims[0] as usize;
    let per = x.items.len() / d0;
    let mut chunks: Vec<Vec<Option<Datum>>> = x.items.chunks(per).map(<[_]>::to_vec).collect();
    // A partial Fisher-Yates shuffle, like stock's (on the session PRNG).
    let n = n as usize;
    super::funcs::prng(cx, |p| {
        for i in 0..n {
            let j = p.uint64_range(i as u64, d0 as u64 - 1) as usize;
            chunks.swap(i, j);
        }
    })?;
    chunks.truncate(n);
    x.items = chunks.into_iter().flatten().collect();
    x.dims[0] = n as i32;
    if !keep_lb {
        x.lbounds[0] = 1;
    }
    Ok(x)
}

/// `generate_subscripts(a, dim [, reverse])`.
fn generate_subscripts(_: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let dim = a[1].as_ref().unwrap().as_i32();
    let rev = a.get(2).is_some_and(|r| r.as_ref().unwrap().as_bool());
    let b = bytes(&a[0]);
    let (Some(lo), Some(hi)) = (
        arr::array_bound(b, dim, Bound::Lower),
        arr::array_bound(b, dim, Bound::Upper),
    ) else {
        return Ok(Box::new(std::iter::empty()));
    };
    let v: Vec<i32> = if rev {
        (lo..=hi).rev().collect()
    } else {
        (lo..=hi).collect()
    };
    Ok(Box::new(
        v.into_iter().map(|i| Ok(vec![Some(Datum::from_i32(i))])),
    ))
}
