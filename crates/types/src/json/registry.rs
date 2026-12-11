//! The json/jsonb/jsonpath built-ins for the three registries
//! ([`crate::builtin`], [`crate::builtin_cx`], [`crate::builtin_full`]).
//! Functions that may return NULL are written once in full form; the
//! strict registries get a wrapper (a NULL result is an error there).
//!
//! Not here (they need argument types, aggregate state or SRF support,
//! so the executor calls the Rust functions directly): `to_json[b]`,
//! `json[b]_build_*` with arguments, `array_to_json`, `row_to_json`,
//! the `json[b]_agg*` / `json[b]_object_agg*` aggregates, the
//! `*_each*`, `*_array_elements*`, `*_object_keys`, `jsonb_path_query`
//! set-returning functions, and `json[b]_populate_record*` /
//! `json[b]_to_record*`.

use std::collections::HashMap;

use crate::array::{Array, Elem};
use crate::jsonb::{self, Jv, funcs as jf};
use crate::{Builtin, BuiltinCx, BuiltinFull, DateTimeConfig, Datum, Result, typoid};

use super::funcs as tf;

pub(crate) const TEXT_ELEM: Elem = Elem {
    typ: typoid::TEXT,
    len: -1,
    byval: false,
    align: b'i',
    delim: b',',
};

fn jv(d: &Datum) -> Result<Jv> {
    jsonb::from_datum(d)
}
fn out(v: &Jv) -> Result<Datum> {
    jsonb::to_datum(v)
}
fn txt(d: &Datum) -> &str {
    std::str::from_utf8(d.as_bytes()).unwrap_or("")
}
fn text(s: impl Into<String>) -> Datum {
    Datum::from_bytes(s.into().into_bytes())
}
fn text_array(d: &Datum) -> Result<Array> {
    Array::decode(d.as_bytes(), &TEXT_ELEM)
}
/// A text[] argument: its elements and number of dimensions.
fn strings(d: &Datum) -> Result<(Vec<Option<String>>, usize)> {
    let a = text_array(d)?;
    let n = a.dims.len();
    Ok((
        a.items
            .iter()
            .map(|x| x.as_ref().map(|x| txt(x).to_string()))
            .collect(),
        n,
    ))
}
/// A path without NULLs, or None (the function returns NULL).
fn path(d: &Datum) -> Result<Option<Vec<String>>> {
    Ok(strings(d)?.0.into_iter().collect())
}

/// Arguments big enough to nest deeper than the caller's stack allows.
fn big<'a>(a: impl Iterator<Item = &'a Datum>) -> bool {
    a.filter_map(|d| d.as_arc().map(|b| b.len()))
        .any(jsonb::deep_bytes)
}

// ---- strict functions with non-NULL results --------------------------------

macro_rules! strict_fns {
    ($($name:literal => $f:expr),* $(,)?) => {
        /// Strict json built-ins for [`crate::builtin`].
        pub(crate) fn strict(m: &mut HashMap<&'static str, Builtin>) {
            $( m.insert($name, (|a: &[Datum]| {
                crate::json::lex::maybe_deep(big(a.iter()), || ($f as Builtin)(a))
            }) as Builtin); )*
        }
        /// The same, NULL-in-NULL-out, for [`crate::builtin_full`].
        pub(crate) fn strict_as_full(m: &mut HashMap<&'static str, BuiltinFull>) {
            $( m.insert($name, (|a: &[Option<Datum>], _: &DateTimeConfig| {
                let Some(v) = a.iter().cloned().collect::<Option<Vec<Datum>>>() else {
                    return Ok(None);
                };
                crate::json::lex::maybe_deep(big(v.iter()), || ($f as Builtin)(&v).map(Some))
            }) as BuiltinFull); )*
        }
    };
}

fn cmp(a: &[Datum]) -> Result<std::cmp::Ordering> {
    Ok(jsonb::compare(&jv(&a[0])?, &jv(&a[1])?))
}

strict_fns! {
    "jsonb_eq" => |a: &[Datum]| Ok(Datum::from_bool(cmp(a)?.is_eq())),
    "jsonb_ne" => |a: &[Datum]| Ok(Datum::from_bool(cmp(a)?.is_ne())),
    "jsonb_lt" => |a: &[Datum]| Ok(Datum::from_bool(cmp(a)?.is_lt())),
    "jsonb_le" => |a: &[Datum]| Ok(Datum::from_bool(cmp(a)?.is_le())),
    "jsonb_gt" => |a: &[Datum]| Ok(Datum::from_bool(cmp(a)?.is_gt())),
    "jsonb_ge" => |a: &[Datum]| Ok(Datum::from_bool(cmp(a)?.is_ge())),
    "jsonb_cmp" => |a: &[Datum]| Ok(Datum::from_i32(jsonb::compare_int(&jv(&a[0])?, &jv(&a[1])?))),
    "jsonb_hash" => |a: &[Datum]| Ok(Datum::from_i32(jsonb::jsonb_hash(&jv(&a[0])?))),
    "jsonb_hash_extended" => |a: &[Datum]| {
        Ok(Datum::from_i64(jsonb::jsonb_hash_extended(&jv(&a[0])?, a[1].as_i64())))
    },
    "jsonb_contains" => |a: &[Datum]| Ok(Datum::from_bool(jsonb::contains(&jv(&a[0])?, &jv(&a[1])?))),
    "jsonb_contained" => |a: &[Datum]| Ok(Datum::from_bool(jsonb::contains(&jv(&a[1])?, &jv(&a[0])?))),
    "jsonb_exists" => |a: &[Datum]| Ok(Datum::from_bool(jsonb::exists(&jv(&a[0])?, txt(&a[1])))),
    "jsonb_exists_any" => |a: &[Datum]| {
        Ok(Datum::from_bool(jf::exists_any(&jv(&a[0])?, &strings(&a[1])?.0)))
    },
    "jsonb_exists_all" => |a: &[Datum]| {
        Ok(Datum::from_bool(jf::exists_all(&jv(&a[0])?, &strings(&a[1])?.0)))
    },
    "jsonb_delete" => |a: &[Datum]| out(&jf::delete_key(&jv(&a[0])?, txt(&a[1]))?),
    "jsonb_delete_idx" => |a: &[Datum]| out(&jf::delete_idx(&jv(&a[0])?, a[1].as_i32())?),
    "jsonb_delete_array" => |a: &[Datum]| {
        let v = jv(&a[0])?;
        let (keys, nd) = strings(&a[1])?;
        jf::check_path_dims(nd)?;
        if v.is_scalar() {
            return Err(errors::error!(errors::sqlstate::INVALID_PARAMETER_VALUE, "cannot delete from scalar"));
        }
        out(&jf::delete_keys(&v, &keys)?)
    },
    "jsonb_strip_nulls" => |a: &[Datum]| {
        out(&jf::strip_nulls(&jv(&a[0])?, a.get(1).is_some_and(|b| b.as_bool())))
    },
    "json_strip_nulls" => |a: &[Datum]| {
        Ok(text(tf::strip_nulls(txt(&a[0]), a.get(1).is_some_and(|b| b.as_bool()))?))
    },
    "jsonb_pretty" => |a: &[Datum]| Ok(text(jsonb::to_string_indent(&jv(&a[0])?))),
    "jsonb_typeof" => |a: &[Datum]| Ok(text(jsonb::jsonb_typeof(&jv(&a[0])?))),
    "json_typeof" => |a: &[Datum]| Ok(text(super::json_typeof(txt(&a[0]))?)),
    "jsonb_array_length" => |a: &[Datum]| Ok(Datum::from_i32(jf::array_length(&jv(&a[0])?)?)),
    "json_array_length" => |a: &[Datum]| Ok(Datum::from_i32(tf::array_length(txt(&a[0]))?)),
    "json_object" => |a: &[Datum]| {
        Ok(text(super::json_object_text(&super::object_pairs_one(&text_array(&a[0])?)?)))
    },
    "json_object_two_arg" => |a: &[Datum]| {
        let p = super::object_pairs_two(&text_array(&a[0])?, &text_array(&a[1])?)?;
        Ok(text(super::json_object_text(&p)))
    },
    "json_build_array_noargs" => |_: &[Datum]| Ok(text("[]")),
    "json_build_object_noargs" => |_: &[Datum]| Ok(text("{}")),
    "jsonb_build_array_noargs" => |_: &[Datum]| out(&Jv::Array(vec![])),
    "jsonb_build_object_noargs" => |_: &[Datum]| out(&Jv::Object(vec![])),
}

// ---- strict functions ordering object keys in the database encoding -------

macro_rules! cx_fns {
    ($($name:literal => $f:expr),* $(,)?) => {
        /// Strict json built-ins that build objects, whose key order depends
        /// on the database encoding (P1-350e), for [`crate::builtin_cx`].
        fn cx_strict(m: &mut HashMap<&'static str, BuiltinCx>) {
            $( m.insert($name, (|a: &[Datum], c: &DateTimeConfig| {
                crate::json::lex::maybe_deep(big(a.iter()), || ($f as BuiltinCx)(a, c))
            }) as BuiltinCx); )*
        }
        /// The same, NULL-in-NULL-out, for [`crate::builtin_full`].
        fn cx_as_full(m: &mut HashMap<&'static str, BuiltinFull>) {
            $( m.insert($name, (|a: &[Option<Datum>], c: &DateTimeConfig| {
                let Some(v) = a.iter().cloned().collect::<Option<Vec<Datum>>>() else {
                    return Ok(None);
                };
                crate::json::lex::maybe_deep(big(v.iter()), || ($f as BuiltinCx)(&v, c).map(Some))
            }) as BuiltinFull); )*
        }
    };
}

cx_fns! {
    "jsonb_concat" => |a: &[Datum], c: &DateTimeConfig| {
        out(&jf::concat(&jv(&a[0])?, &jv(&a[1])?, c.encoding)?)
    },
    "jsonb_delete_path" => |a: &[Datum], c: &DateTimeConfig| {
        let (p, nd) = strings(&a[1])?;
        out(&jf::delete_path(&jv(&a[0])?, &p, nd, c.encoding)?)
    },
    "jsonb_set" => |a: &[Datum], c: &DateTimeConfig| {
        let (p, nd) = strings(&a[1])?;
        out(&jf::set(&jv(&a[0])?, &p, nd, &jv(&a[2])?, a[3].as_bool(), c.encoding)?)
    },
    "jsonb_insert" => |a: &[Datum], c: &DateTimeConfig| {
        let (p, nd) = strings(&a[1])?;
        out(&jf::insert(&jv(&a[0])?, &p, nd, &jv(&a[2])?, a[3].as_bool(), c.encoding)?)
    },
    "jsonb_object" => |a: &[Datum], c: &DateTimeConfig| {
        let p = super::object_pairs_one(&text_array(&a[0])?)?;
        out(&super::jsonb_object_from(p, c.encoding)?)
    },
    "jsonb_object_two_arg" => |a: &[Datum], c: &DateTimeConfig| {
        let p = super::object_pairs_two(&text_array(&a[0])?, &text_array(&a[1])?)?;
        out(&super::jsonb_object_from(p, c.encoding)?)
    },
}

// ---- functions that may return NULL ---------------------------------------

type Full = fn(&[Option<Datum>], &DateTimeConfig) -> Result<Option<Datum>>;

macro_rules! s1 {
    (|$a:ident| $body:expr) => {
        (|v: &[Option<Datum>], _: &DateTimeConfig| -> Result<Option<Datum>> {
            let Some($a) = &v[0] else { return Ok(None) };
            $body
        }) as Full
    };
}
macro_rules! s2 {
    (|$a:ident, $b:ident| $body:expr) => {
        (|v: &[Option<Datum>], _: &DateTimeConfig| -> Result<Option<Datum>> {
            let (Some($a), Some($b)) = (&v[0], &v[1]) else {
                return Ok(None);
            };
            $body
        }) as Full
    };
}

fn opt_jv(v: Option<&Jv>) -> Result<Option<Datum>> {
    v.map(out).transpose()
}
fn opt_text(v: Option<String>) -> Result<Option<Datum>> {
    Ok(v.map(text))
}
fn num_cast(d: &Datum, sqltype: &str, f: impl Fn(&[u8]) -> Result<Datum>) -> Result<Option<Datum>> {
    let v = jv(d)?;
    match jsonb::jsonb_num(&v, sqltype)? {
        None => Ok(None),
        Some(n) => Ok(Some(f(n)?)),
    }
}

/// A NULL result through a strict registry.
fn null_result(r: Option<Datum>) -> Result<Datum> {
    r.ok_or_else(|| {
        errors::error!(
            errors::sqlstate::FEATURE_NOT_SUPPORTED,
            "NULL results from built-in functions are not supported yet"
        )
    })
}

const FULL: &[(&str, Full)] = &[
    (
        "jsonb_object_field",
        s2!(|a, b| opt_jv(jf::object_field(&jv(a)?, txt(b)))),
    ),
    (
        "jsonb_object_field_text",
        s2!(|a, b| opt_text(jf::object_field_text(&jv(a)?, txt(b)))),
    ),
    (
        "jsonb_array_element",
        s2!(|a, b| opt_jv(jf::array_element(&jv(a)?, b.as_i32()))),
    ),
    (
        "jsonb_array_element_text",
        s2!(|a, b| opt_text(jf::array_element_text(&jv(a)?, b.as_i32()))),
    ),
    (
        "jsonb_extract_path",
        s2!(|a, b| match path(b)? {
            None => Ok(None),
            Some(p) => opt_jv(jf::get_path(&jv(a)?, &p).as_ref()),
        }),
    ),
    (
        "jsonb_extract_path_text",
        s2!(|a, b| match path(b)? {
            None => Ok(None),
            Some(p) => opt_text(jf::get_path_text(&jv(a)?, &p)),
        }),
    ),
    (
        "json_object_field",
        s2!(|a, b| opt_text(tf::object_field(txt(a), txt(b), false)?)),
    ),
    (
        "json_object_field_text",
        s2!(|a, b| opt_text(tf::object_field(txt(a), txt(b), true)?)),
    ),
    (
        "json_array_element",
        s2!(|a, b| opt_text(tf::array_element(txt(a), b.as_i32(), false)?)),
    ),
    (
        "json_array_element_text",
        s2!(|a, b| opt_text(tf::array_element(txt(a), b.as_i32(), true)?)),
    ),
    (
        "json_extract_path",
        s2!(|a, b| match path(b)? {
            None => Ok(None),
            Some(p) => opt_text(tf::extract_path(txt(a), &p, false)?),
        }),
    ),
    (
        "json_extract_path_text",
        s2!(|a, b| match path(b)? {
            None => Ok(None),
            Some(p) => opt_text(tf::extract_path(txt(a), &p, true)?),
        }),
    ),
    (
        "jsonb_bool",
        s1!(|a| Ok(jsonb::jsonb_bool(&jv(a)?)?.map(Datum::from_bool))),
    ),
    (
        "jsonb_numeric",
        s1!(|a| num_cast(a, "numeric", |n| Ok(Datum::from_bytes(n.to_vec())))),
    ),
    (
        "jsonb_int2",
        s1!(|a| num_cast(a, "smallint", |n| crate::numeric_int2(n)
            .map(Datum::from_i16))),
    ),
    (
        "jsonb_int4",
        s1!(|a| num_cast(a, "integer", |n| crate::numeric_int4(n)
            .map(Datum::from_i32))),
    ),
    (
        "jsonb_int8",
        s1!(|a| num_cast(a, "bigint", |n| crate::numeric_int8(n).map(Datum::from_i64))),
    ),
    (
        "jsonb_float4",
        s1!(|a| num_cast(a, "real", |n| crate::numeric_float4(n).map(Datum::from_f32))),
    ),
    (
        "jsonb_float8",
        s1!(
            |a| num_cast(a, "double precision", |n| crate::numeric_float8(n)
                .map(Datum::from_f64))
        ),
    ),
    (
        "jsonb_set_lax",
        |v: &[Option<Datum>], cfg: &DateTimeConfig| {
            let (Some(a), Some(b), Some(c)) = (&v[0], &v[1], &v[3]) else {
                return Ok(None);
            };
            let (p, nd) = strings(b)?;
            let t = v[4].as_ref().map(txt);
            if t.is_none() {
                jf::set_lax_null(&jv(a)?, &p, nd, c.as_bool(), None, cfg.encoding)?;
            }
            match &v[2] {
                Some(n) => out(&jf::set(
                    &jv(a)?,
                    &p,
                    nd,
                    &jv(n)?,
                    c.as_bool(),
                    cfg.encoding,
                )?)
                .map(Some),
                None => {
                    let r = jf::set_lax_null(&jv(a)?, &p, nd, c.as_bool(), t, cfg.encoding)?;
                    out(&r).map(Some)
                }
            }
        },
    ),
];

/// json built-ins for [`crate::builtin_full`].
pub(crate) fn full(m: &mut HashMap<&'static str, BuiltinFull>) {
    strict_as_full(m);
    cx_as_full(m);
    for (n, f) in FULL {
        m.insert(n, *f);
    }
    // the FULL functions on a big stack for big arguments
    macro_rules! deep_full {
        ($($i:literal),*) => {$(
            m.insert(FULL[$i].0, (|a: &[Option<Datum>], c: &DateTimeConfig| {
                crate::json::lex::maybe_deep(big(a.iter().flatten()), || (FULL[$i].1)(a, c))
            }) as BuiltinFull);
        )*};
    }
    deep_full!(
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19
    );
    crate::jsonpath::registry::full(m);
}

/// The strict forms of [`FULL`] for [`crate::builtin`] (a NULL result is
/// an error there).
pub(crate) fn strict_of_full(m: &mut HashMap<&'static str, Builtin>) {
    macro_rules! wrap {
        ($($i:literal),*) => {$(
            m.insert(FULL[$i].0, (|a: &[Datum]| {
                let v: Vec<Option<Datum>> = a.iter().cloned().map(Some).collect();
                null_result((FULL[$i].1)(&v, &DateTimeConfig::default())?)
            }) as Builtin);
        )*};
    }
    wrap!(
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18
    );
    let _ = FULL[19]; // jsonb_set_lax is not strict: builtin_full only
}

/// jsonpath's session-aware built-ins for [`crate::builtin_cx`].
pub(crate) fn cx(m: &mut HashMap<&'static str, BuiltinCx>) {
    cx_strict(m);
    crate::jsonpath::registry::cx(m);
}
