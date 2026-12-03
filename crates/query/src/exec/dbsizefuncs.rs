//! `pg_relation_size`, `pg_table_size`, `pg_indexes_size`,
//! `pg_total_relation_size`, `pg_relation_filenode`, `pg_relation_filepath`
//! and `pg_filenode_relation` (src/backend/utils/adt/dbsize.c). File sizes
//! come from the storage crate's smgr, in blocks (every fork is a whole
//! number of them).

use super::funcs::{FnCx, Native};
use super::typeio::IoCx;
use errors::{Result, error, sqlstate};
use storage::{BLCKSZ, Fork, Oid};
use types::Datum;

const DEFAULT_TABLESPACE: Oid = 1663;

/// `RELKIND_HAS_STORAGE`.
fn has_storage(relkind: u8) -> bool {
    matches!(relkind, b'r' | b'i' | b'S' | b't' | b'm')
}

/// `calculate_relation_size` of every fork (`all`) or one.
fn rel_size(io: &IoCx, relid: Oid, forks: &[Fork]) -> Result<i64> {
    let cat = io.cat;
    let Some(r) = cat.rel(relid).filter(|r| has_storage(r.relkind)) else {
        return Ok(0);
    };
    let c = io
        .env
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        })?
        .xact
        .cluster();
    let loc = cat.locator(c, r.oid)?;
    let mut total = 0i64;
    for &f in forks {
        let blocks = match f {
            Fork::Main => c.nblocks(loc)?,
            _ if c.smgr.exists(&loc, f) => c.smgr.nblocks(&loc, f)?,
            _ => 0,
        };
        total += blocks as i64 * BLCKSZ as i64;
    }
    Ok(total)
}

const ALL_FORKS: [Fork; 4] = [Fork::Main, Fork::Fsm, Fork::Vm, Fork::Init];

fn indexes_of(io: &IoCx, relid: Oid) -> Vec<Oid> {
    (io.cat.rows.index.iter())
        .filter(|i| i.indrelid == relid)
        .map(|i| i.indexrelid)
        .collect()
}

/// `calculate_table_size`.
fn table_size(io: &IoCx, relid: Oid, toast: Oid) -> Result<i64> {
    let mut size = rel_size(io, relid, &ALL_FORKS)?;
    if toast != 0 {
        // calculate_toast_table_size
        size += rel_size(io, toast, &ALL_FORKS)?;
        for i in indexes_of(io, toast) {
            size += rel_size(io, i, &ALL_FORKS)?;
        }
    }
    Ok(size)
}

/// `calculate_indexes_size`.
fn indexes_size(io: &IoCx, relid: Oid) -> Result<i64> {
    let mut size = 0;
    for i in indexes_of(io, relid) {
        size += rel_size(io, i, &ALL_FORKS)?;
    }
    Ok(size)
}

fn relid(a: &[Option<Datum>]) -> Oid {
    a[0].as_ref().unwrap().as_oid()
}

fn size_fn(
    cx: &FnCx,
    a: &[Option<Datum>],
    f: impl Fn(&IoCx, Oid, Oid) -> Result<i64>,
) -> Result<Option<Datum>> {
    // try_relation_open: a dropped relation gives NULL
    let Some(r) = cx.io.cat.rel(relid(a)) else {
        return Ok(None);
    };
    Ok(Some(Datum::from_i64(f(cx.io, r.oid, r.reltoastrelid)?)))
}

/// `forkname_to_number`.
fn fork_of(name: &str) -> Result<Fork> {
    Ok(match name {
        "main" => Fork::Main,
        "fsm" => Fork::Fsm,
        "vm" => Fork::Vm,
        "init" => Fork::Init,
        _ => {
            return Err(
                error!(sqlstate::INVALID_PARAMETER_VALUE, "invalid fork name").hint(
                    "Valid fork names are \"main\", \"fsm\", \"vm\", and \"init\".",
                    vec![],
                ),
            );
        }
    })
}

/// The relfilenode of a `pg_class` row, through the map for mapped ones.
fn filenode(io: &IoCx, relid: Oid) -> Result<Option<Oid>> {
    let Some(r) = io.cat.rel(relid).filter(|r| has_storage(r.relkind)) else {
        return Ok(None);
    };
    if r.relfilenode != 0 {
        return Ok(Some(r.relfilenode));
    }
    let c = io
        .env
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        })?
        .xact
        .cluster();
    Ok(Some(io.cat.locator(c, relid)?.rel).filter(|&n| n != 0))
}

/// matches src/backend/utils/adt/tid.c currtid_internal.
// ponytail: the tid is returned as is once it's in range; update chains
// (`table_tuple_get_latest_tid`) aren't followed.
fn currtid_internal(io: &IoCx, relid: Oid, tid: &[u8]) -> Result<Vec<u8>> {
    let cat = io.cat;
    let r = cat.rel(relid).unwrap();
    let role = io.env.map_or(10, |e| e.role);
    if !io.env.is_some_and(|e| e.superuser)
        && cat.pg_class_aclmask(relid, role, catalog::ACL_SELECT, catalog::MaskHow::Any) == 0
    {
        return Err(crate::aclchk::aclcheck_error(
            parser::ast::ObjectType::Table,
            &r.relname,
        ));
    }
    if r.relkind == b'v' {
        let ctid = cat
            .columns(relid)
            .iter()
            .position(|a| a.attname == "ctid")
            .ok_or_else(|| {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "currtid cannot handle views with no CTID"
                )
            })?;
        if cat.columns(relid)[ctid].atttypid != types::typoid::TID {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "ctid isn't of type TID"
            ));
        }
        let q = crate::rewrite::view_query(cat, io.sp, relid)?;
        if let Some(crate::nodes::Expr::Var(v)) = q.target_list.get(ctid).map(|t| &t.expr)
            && v.varattno == -1
            && let Some(crate::nodes::RteKind::Relation { relid: base, .. }) =
                q.rtable.get(v.varno - 1).map(|e| &e.kind)
        {
            return currtid_internal(io, *base, tid);
        }
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "currtid cannot handle this view"
        ));
    }
    if !has_storage(r.relkind) || r.relkind == b'i' {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot look at latest visible tid for relation \"%s.%s\"",
            cat.namespace(r.relnamespace).map_or("", |n| &n.nspname),
            &r.relname
        ));
    }
    let c = io
        .env
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        })?
        .xact
        .cluster();
    let blk = (u16::from_le_bytes([tid[0], tid[1]]) as u32) << 16
        | u16::from_le_bytes([tid[2], tid[3]]) as u32;
    let off = u16::from_le_bytes([tid[4], tid[5]]);
    if blk >= c.nblocks(cat.locator(c, relid)?)? {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "tid (%u, %u) is not valid for relation \"%s\"", blk, off as u32, &r.relname
        ));
    }
    Ok(tid.to_vec())
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::Scalar;
    Some(match prosrc {
        // matches src/backend/utils/adt/tid.c currtid_byrelname
        "currtid_byrelname" => Scalar(|cx, a| {
            let name = String::from_utf8_lossy(a[0].as_ref().unwrap().as_bytes()).into_owned();
            let relid = super::regproc::input(cx.io, 2205, &name)?;
            let r = cx.io.cat.rel(relid).unwrap();
            if r.relkind == b'i' || r.relkind == b'I' {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot open relation \"%s\"", &r.relname
                )
                .detail(
                    "This operation is not supported for indexes.",
                    errors::args![],
                ));
            }
            let tid = currtid_internal(cx.io, relid, a[1].as_ref().unwrap().as_bytes())?;
            Ok(Some(Datum::from_bytes(tid)))
        }),
        "pg_relation_size" => Scalar(|cx, a| {
            let fork = fork_of(&String::from_utf8_lossy(a[1].as_ref().unwrap().as_bytes()))?;
            size_fn(cx, a, |io, id, _| rel_size(io, id, &[fork]))
        }),
        "pg_table_size" => Scalar(|cx, a| size_fn(cx, a, table_size)),
        "pg_indexes_size" => Scalar(|cx, a| size_fn(cx, a, |io, id, _| indexes_size(io, id))),
        "pg_total_relation_size" => Scalar(|cx, a| {
            size_fn(cx, a, |io, id, toast| {
                Ok(table_size(io, id, toast)? + indexes_size(io, id)?)
            })
        }),
        "pg_relation_filenode" => {
            Scalar(|cx, a| Ok(filenode(cx.io, relid(a))?.map(Datum::from_oid)))
        }
        "pg_relation_filepath" => Scalar(|cx, a| {
            let Some(n) = filenode(cx.io, relid(a))? else {
                return Ok(None);
            };
            let r = cx.io.cat.rel(relid(a)).unwrap();
            let c = cx
                .io
                .env
                .ok_or_else(|| {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "function needs a session but has none"
                    )
                })?
                .xact
                .cluster();
            let mut loc = cx.io.cat.locator(c, r.oid)?;
            loc.rel = n;
            Ok(Some(Datum::from_bytes(loc.path(Fork::Main).as_bytes())))
        }),
        // RelidByRelfilenumber
        "pg_filenode_relation" => Scalar(|cx, a| {
            let spc = a[0].as_ref().unwrap().as_oid();
            let node = a[1].as_ref().unwrap().as_oid();
            if node == 0 {
                return Ok(None);
            }
            let spc = if spc == DEFAULT_TABLESPACE { 0 } else { spc };
            let found = cx.io.cat.rows.class.iter().find(|r| {
                has_storage(r.relkind)
                    && r.relpersistence != b't'
                    && r.reltablespace == spc
                    && filenode(cx.io, r.oid).ok().flatten() == Some(node)
            });
            Ok(found.map(|r| Datum::from_oid(r.oid)))
        }),
        _ => return None,
    })
}
