//! jsonpath built-ins for the registries (`jsonb_path_*`, `@?`, `@@`).
//! `jsonb_path_query[_tz]` is set-returning: the executor calls
//! [`super::exec::path_query`].

use std::collections::HashMap;

use super::exec;
use crate::{BuiltinCx, BuiltinFull, DateTimeConfig, Datum, Result};

type Full = fn(&[Option<Datum>], &DateTimeConfig) -> Result<Option<Datum>>;

fn jsonb(v: crate::jsonb::Jv) -> Result<Option<Datum>> {
    crate::jsonb::to_datum(&v).map(Some)
}

macro_rules! four {
    ($f:path, $tz:expr, $wrap:expr) => {
        (|a: &[Option<Datum>], c: &DateTimeConfig| -> Result<Option<Datum>> {
            let (Some(j), Some(p), Some(v), Some(s)) = (&a[0], &a[1], &a[2], &a[3]) else {
                return Ok(None);
            };
            ($wrap)($f(j, p, v, s.as_bool(), $tz, c)?)
        }) as Full
    };
}

fn b(v: Option<bool>) -> Result<Option<Datum>> {
    Ok(v.map(Datum::from_bool))
}

fn exists(
    j: &Datum,
    p: &Datum,
    v: &Datum,
    s: bool,
    tz: bool,
    c: &DateTimeConfig,
) -> Result<Option<bool>> {
    exec::path_exists(j, p, Some(v), s, tz, c)
}
fn matches(
    j: &Datum,
    p: &Datum,
    v: &Datum,
    s: bool,
    tz: bool,
    c: &DateTimeConfig,
) -> Result<Option<bool>> {
    exec::path_match(j, p, Some(v), s, tz, c)
}

const FULL: &[(&str, Full)] = &[
    ("jsonb_path_exists", four!(exists, false, b)),
    ("jsonb_path_exists_tz", four!(exists, true, b)),
    ("jsonb_path_match", four!(matches, false, b)),
    ("jsonb_path_match_tz", four!(matches, true, b)),
    (
        "jsonb_path_query_array",
        four!(exec::path_query_array, false, jsonb),
    ),
    (
        "jsonb_path_query_array_tz",
        four!(exec::path_query_array, true, jsonb),
    ),
    (
        "jsonb_path_query_first",
        four!(exec::path_query_first, false, |v: Option<
            crate::jsonb::Jv,
        >| {
            v.map(|v| crate::jsonb::to_datum(&v)).transpose()
        }),
    ),
    (
        "jsonb_path_query_first_tz",
        four!(exec::path_query_first, true, |v: Option<
            crate::jsonb::Jv,
        >| {
            v.map(|v| crate::jsonb::to_datum(&v)).transpose()
        }),
    ),
    ("jsonb_path_exists_opr", |a, c| {
        let (Some(j), Some(p)) = (&a[0], &a[1]) else {
            return Ok(None);
        };
        b(exec::path_exists(j, p, None, true, false, c)?)
    }),
    ("jsonb_path_match_opr", |a, c| {
        let (Some(j), Some(p)) = (&a[0], &a[1]) else {
            return Ok(None);
        };
        b(exec::path_match(j, p, None, true, false, c)?)
    }),
];

pub(crate) fn full(m: &mut HashMap<&'static str, BuiltinFull>) {
    for (n, f) in FULL {
        m.insert(n, *f);
    }
}

/// The strict forms (a NULL result is an error there).
pub(crate) fn cx(m: &mut HashMap<&'static str, BuiltinCx>) {
    macro_rules! wrap {
        ($($i:literal),*) => {$(
            m.insert(FULL[$i].0, (|a: &[Datum], c: &DateTimeConfig| {
                let v: Vec<Option<Datum>> = a.iter().cloned().map(Some).collect();
                (FULL[$i].1)(&v, c)?.ok_or_else(|| errors::error!(
                    errors::sqlstate::FEATURE_NOT_SUPPORTED,
                    "NULL results from built-in functions are not supported yet"
                ))
            }) as BuiltinCx);
        )*};
    }
    wrap!(0, 1, 2, 3, 4, 5, 6, 7, 8, 9);
}
