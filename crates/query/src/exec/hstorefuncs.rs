//! contrib/hstore functions that need the session's catalog (records) or
//! are set-returning or non-strict: hstore_io.c `hstore_from_record` and
//! `hstore_populate_record`, hstore_op.c `hstore_each` / `skeys` / `svals`,
//! `hstore_from_text`, `hstore_from_arrays` and `hstore_fetchval` (NULL
//! results). The rest are in `contrib::hstore`.

use super::funcs::{FnCx, Native, Rows};
use super::typeio;
use catalog::record;
use contrib::hstore::{self as hs, Hs};
use errors::{Result, error, sqlstate};
use types::Datum;

fn text(b: &[u8]) -> Datum {
    Datum::from_bytes(b.to_vec())
}

fn rows(v: Vec<Vec<Option<Datum>>>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

/// `type_is_rowtype`
fn is_rowtype(cx: &FnCx, t: storage::Oid) -> bool {
    let base = cx.io.cat.base_type(t);
    base == catalog::pseudo::RECORD || cx.io.cat.typ(base).is_some_and(|t| t.typtype == b'c')
}

/// The columns' typmods of composite `typ` (`record`: none).
fn typmods(cx: &FnCx, typ: storage::Oid, n: usize) -> Vec<i32> {
    match cx.io.cat.typ(typ) {
        Some(t) if t.typrelid != 0 => cx
            .io
            .cat
            .columns(t.typrelid)
            .iter()
            .map(|a| a.atttypmod)
            .collect(),
        _ => vec![-1; n],
    }
}

fn from_record(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let io = cx.io;
    let (desc, vals) = match &a[0] {
        Some(d) => {
            let r = record::deform(io.cat, d)?;
            (r.desc, r.vals)
        }
        None => {
            let t = io.cat.base_type(cx.argtypes[0]);
            let desc = record::named_desc(io.cat, t)?;
            let n = desc.len();
            (desc, vec![None; n])
        }
    };
    let mut pairs = Vec::new();
    for (at, v) in desc.iter().zip(vals) {
        // dropped columns have no type
        if at.typid == 0 {
            continue;
        }
        let key = at.name.as_bytes().to_vec();
        let val = match v {
            Some(d) => Some(typeio::output(io, at.typid, &d)?.into_bytes()),
            None => None,
        };
        hs::check_pair(&key, val.as_deref())?;
        pairs.push((key, val));
    }
    Ok(Some(Hs::from_pairs(pairs).datum()))
}

fn populate_record(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let io = cx.io;
    let argtype = cx.argtypes[0];
    if !is_rowtype(cx, argtype) {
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
    let (tup_type, desc, mut vals) = match rec {
        Some(d) => {
            let r = record::deform(io.cat, d)?;
            (r.typid, r.desc, r.vals)
        }
        None => {
            let t = io.cat.base_type(argtype);
            let desc = record::named_desc(io.cat, t)?;
            let n = desc.len();
            (t, desc, vec![None; n])
        }
    };
    let mods = typmods(cx, tup_type, desc.len());
    for (i, at) in desc.iter().enumerate() {
        if at.typid == 0 {
            vals[i] = None;
            continue;
        }
        let idx = h.find(at.name.as_bytes());
        // a non-null record's other fields are assumed valid; a null one's
        // go through the input function in case of a domain
        if idx.is_none() && rec.is_some() {
            continue;
        }
        let typmod = mods.get(i).copied().unwrap_or(-1);
        vals[i] = match idx.and_then(|i| h.0[i].1.as_ref()) {
            Some(v) => Some(typeio::input(
                io,
                at.typid,
                &String::from_utf8_lossy(v),
                typmod,
            )?),
            None => {
                typeio::input_null(io, at.typid)?;
                None
            }
        };
    }
    let d = record::form_as(io.cat, tup_type, &desc, &vals)?;
    if argtype != tup_type {
        super::expr::domain_check(io, argtype, Some(d.clone()))?;
    }
    Ok(Some(d))
}

fn each(_: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let Some(d) = &a[0] else { return rows(vec![]) };
    rows(
        Hs::read(d)
            .0
            .into_iter()
            .map(|(k, v)| vec![Some(text(&k)), v.map(Datum::from_bytes)])
            .collect(),
    )
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "hstore_fetchval" => Native::Scalar(|_, a| match (&a[0], &a[1]) {
            (Some(h), Some(k)) => Ok(hs::fetchval_opt(h, k.as_bytes())),
            _ => Ok(None),
        }),
        "hstore_from_text" => Native::Scalar(|_, a| hs::from_text(a)),
        "hstore_from_arrays" => Native::Scalar(|_, a| hs::from_arrays(a)),
        "hstore_from_record" => Native::Scalar(from_record),
        "hstore_populate_record" => Native::Scalar(populate_record),
        "hstore_each" => Native::Set(each),
        "hstore_skeys" => Native::Set(|_, a| match &a[0] {
            Some(d) => rows(
                Hs::read(d)
                    .0
                    .into_iter()
                    .map(|(k, _)| vec![Some(Datum::from_bytes(k))])
                    .collect(),
            ),
            None => rows(vec![]),
        }),
        "hstore_svals" => Native::Set(|_, a| match &a[0] {
            Some(d) => rows(
                Hs::read(d)
                    .0
                    .into_iter()
                    .map(|(_, v)| vec![v.map(Datum::from_bytes)])
                    .collect(),
            ),
            None => rows(vec![]),
        }),
        "ghstore_options" => Native::Scalar(|_, _| Ok(None)),
        _ => return None,
    })
}
