//! contrib/pg_freespacemap (pg_freespacemap.c).

use crate::inspect::{open, relkind_detail};
use ext::{Cx, Datum, Function, Library, Registry, Result, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "pg_freespacemap",
    register: |r: &mut Registry| r.add("pg_freespace", Function::WithCx(pg_freespace)),
};

// matches contrib/pg_freespacemap/pg_freespacemap.c pg_freespace
fn pg_freespace(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (i, r) = open(cx, a[0].as_ref().unwrap().as_oid())?;
    // RELKIND_HAS_STORAGE
    if !matches!(r.relkind, b'r' | b'i' | b'S' | b't' | b'm') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" does not have storage",
            r.name.as_str()
        )
        .detail(relkind_detail(r.relkind), vec![]));
    }
    let blk = a[1].as_ref().unwrap().as_i64();
    if !(0..=0xFFFF_FFFE).contains(&blk) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid block number"
        ));
    }
    Ok(Some(Datum::from_i16(
        i.recorded_free_space(&r, blk as u32)? as i16,
    )))
}
