//! Foreign-data SQL functions of foreign/foreign.c: `pg_options_to_table`
//! (used by the information_schema views) and `postgresql_fdw_validator`.

use super::funcs::{FnCx, Native, Rows};
use errors::Result;
use types::Datum;

/// The `name=value` items of a `text[]` option array.
fn options(d: &Option<Datum>) -> Vec<String> {
    let Some(d) = d else { return Vec::new() };
    catalog::array_elems(d.as_bytes(), -1, b'i')
        .unwrap_or_default()
        .into_iter()
        .flatten()
        .map(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
        .collect()
}

fn options_to_table(_: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let rows: Vec<Vec<Option<Datum>>> = options(&a[0])
        .into_iter()
        .map(|s| match s.split_once('=') {
            Some((n, v)) => vec![
                Some(Datum::from_bytes(n.as_bytes())),
                Some(Datum::from_bytes(v.as_bytes())),
            ],
            None => vec![Some(Datum::from_bytes(s.as_bytes())), None],
        })
        .collect();
    Ok(Box::new(rows.into_iter().map(Ok)))
}

pub fn native(prosrc: &str) -> Option<Native> {
    match prosrc {
        "pg_options_to_table" => Some(Native::Set(options_to_table)),
        "postgresql_fdw_validator" => Some(Native::Scalar(|_, a| {
            let catalog = a[1].as_ref().map_or(0, |d| d.as_oid());
            crate::foreigncmds::postgresql_fdw_validator(&options(&a[0]), catalog)?;
            Ok(Some(Datum::from_bool(true)))
        })),
        _ => None,
    }
}
