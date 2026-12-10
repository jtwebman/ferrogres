//! contrib/pg_surgery (heap_surgery.c).

use crate::inspect::{open, relkind_detail};
use ext::array::{Array, Elem};
use ext::{Cx, Datum, Function, Library, Registry, Result, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "pg_surgery",
    register: |r: &mut Registry| {
        r.add(
            "heap_force_kill",
            Function::WithCx(|cx, a| force(cx, a, true)),
        );
        r.add(
            "heap_force_freeze",
            Function::WithCx(|cx, a| force(cx, a, false)),
        );
    },
};

const TID: Elem = Elem {
    typ: 27,
    len: 6,
    byval: false,
    align: b's',
    delim: b',',
};
const HEAP_TABLE_AM_OID: ext::Oid = 2;

// matches contrib/pg_surgery/heap_surgery.c heap_force_common
fn force(cx: &dyn Cx, a: &[Option<Datum>], kill: bool) -> Result<Option<Datum>> {
    let arr = Array::decode(a[1].as_ref().unwrap().as_bytes(), &TID)?;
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
    let (i, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'r' | b'm' | b't') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot operate on relation \"%s\"",
            r.name.as_str()
        )
        .detail(relkind_detail(r.relkind), vec![]));
    }
    if r.relam != HEAP_TABLE_AM_OID {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    // ponytail: no RecoveryInProgress check nor object_ownercheck; the
    // functions are revoked from PUBLIC.
    let tids = (arr.items.iter())
        .map(|d| {
            let b = d.as_ref().unwrap().as_bytes();
            let u = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
            (((u(0) as u32) << 16) | u(2) as u32, u(4))
        })
        .collect();
    i.heap_force(&r, kill, tids)?;
    Ok(Some(Datum::from_word(0)))
}
