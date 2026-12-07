//! contrib/pg_surgery (heap_surgery.c).

use super::funcs::{FnCx, Native};
use super::pageinspect::{Rel, open};
use errors::{Result, error, sqlstate};
use types::Datum;
use types::array::Array;

const TID: u32 = 27;
const HEAP_TABLE_AM_OID: u32 = 2;

// matches contrib/pg_surgery/heap_surgery.c heap_force_common
fn force(cx: &FnCx, a: &[Option<Datum>], kill: bool) -> Result<Option<Datum>> {
    let e = cx.io.cat.elem_of(TID)?;
    let arr = Array::decode(a[1].as_ref().unwrap().as_bytes(), &e)?;
    if arr.items.iter().any(|i| i.is_none()) {
        return Err(error!(
            sqlstate::NULL_VALUE_NOT_ALLOWED,
            "array must not contain nulls"
        ));
    }
    if arr.ndim() > 1 {
        return Err(error!(
            sqlstate::DATA_EXCEPTION,
            "argument must be empty or one-dimensional array"
        ));
    }
    let r: Rel = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'r' | b'm' | b't') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot operate on relation \"%s\"",
            r.name.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    }
    if r.relam != HEAP_TABLE_AM_OID {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    // ponytail: no RecoveryInProgress check nor object_ownercheck; the
    // functions are revoked from PUBLIC.
    let tids = arr
        .items
        .iter()
        .map(|d| {
            let b = d.as_ref().unwrap().as_bytes();
            let u = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
            (((u(0) as u32) << 16) | u(2) as u32, u(4))
        })
        .collect();
    storage::heapam::force_surgery(cx.env()?.xact, r.loc.unwrap(), &r.name, kill, tids)?;
    Ok(Some(Datum::ByVal(0)))
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "heap_force_kill" => Native::Scalar(|cx, a| force(cx, a, true)),
        "heap_force_freeze" => Native::Scalar(|cx, a| force(cx, a, false)),
        _ => return None,
    })
}
