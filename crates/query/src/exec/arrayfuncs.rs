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
        "array_positions" => Scalar(|cx, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            let (x, _) = decode(cx, d)?;
            let p = arr::array_positions(&x, &a[1])?;
            let items = p.into_iter().map(|p| Some(Datum::from_i32(p))).collect();
            out(Array::from_items(INT4, items), &elem_info(cx.io.cat, INT4)?)
        }),
        "array_remove" => Scalar(|cx, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            let (x, e) = decode(cx, d)?;
            out(arr::array_replace(x, &a[1], None)?, &e)
        }),
        "array_replace" => Scalar(|cx, a| {
            let Some(d) = &a[0] else { return Ok(None) };
            let (x, e) = decode(cx, d)?;
            out(arr::array_replace(x, &a[1], Some(&a[2]))?, &e)
        }),
        "array_to_text" | "array_to_text_null" => Scalar(array_to_text),
        "text_to_array" | "text_to_array_null" => Scalar(|cx, a| {
            let Some(s) = &a[0] else { return Ok(None) };
            let sep = a[1].as_ref().map(Datum::as_bytes);
            let null = a.get(2).and_then(|n| n.as_ref()).map(Datum::as_bytes);
            let r = arr::string_to_array(s.as_bytes(), sep, null);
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

/// `array_position(a, v [, start])`.
fn array_position(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let Some(d) = &a[0] else { return Ok(None) };
    let (x, _) = decode(cx, d)?;
    if x.ndim() > 1 {
        // array_position_common checks this first.
        arr::array_position(&x, &a[1], None)?;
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
    check_eq(cx, x.elemtype)?;
    Ok(arr::array_position(&x, &a[1], start)?.map(Datum::from_i32))
}

/// The error stock raises for an element type without a btree opclass;
/// `types::array` covers the built-in ones that have one.
fn check_eq(cx: &FnCx, t: Oid) -> Result<()> {
    if arr::elem_ops(t).is_some() {
        return Ok(());
    }
    let has = cx
        .io
        .cat
        .default_opclass(t, crate::analyze::BTREE_AM_OID)?
        .is_some();
    let name = crate::analyze::format_type_be(cx.io.cat, cx.io.sp, t);
    if has {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "comparison of arrays of type %s is not supported yet", name
        ));
    }
    Err(error!(
        sqlstate::UNDEFINED_FUNCTION,
        "could not identify an equality operator for type %s", name
    ))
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
    if x.items.len() > 1 {
        let t = x.elemtype;
        if arr::elem_ops(t).is_none() {
            let name = crate::analyze::format_type_be(cx.io.cat, cx.io.sp, t);
            let has = cx
                .io
                .cat
                .default_opclass(t, crate::analyze::BTREE_AM_OID)?
                .is_some();
            return Err(if has {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "sorting arrays of type %s is not supported yet", name
                )
            } else {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "could not identify a comparison function for type %s", name
                )
            });
        }
    }
    out(arr::array_sort(&x, desc, nulls_first, &e)?, &e)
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
