//! Replication origin SQL functions (replication/logical/origin.c
//! `pg_replication_origin_*`, `pg_show_replication_origin_status`): names
//! in the `pg_replication_origin` catalog, progress in storage's
//! [`storage::origin::Origins`]. EXECUTE is revoked from PUBLIC, as stock's
//! system_functions.sql does.

use super::funcs::{FnCx, Native, Rows};
use super::typeio::Env;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use storage::Transaction;
use types::Datum;

/// `InvalidRepOriginId`-free range of `RepOriginId`.
const MAX_ORIGIN: u32 = u16::MAX as u32;
/// `MAX_RONAME_LEN`.
const MAX_RONAME_LEN: usize = 512;

fn text_arg(a: &Option<Datum>) -> String {
    a.as_ref().map_or(String::new(), |d| {
        String::from_utf8_lossy(d.as_bytes()).into_owned()
    })
}

fn lsn(l: u64) -> Option<Datum> {
    (l != 0).then(|| Datum::from_i64(l as i64))
}

/// `replorigin_check_prerequisites`.
fn check(env: &Env, check_origins: bool) -> Result<()> {
    if check_origins && env.guc.guc().int("max_active_replication_origins") == 0 {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot query or manipulate replication origin when \"max_active_replication_origins\" is 0"
        ));
    }
    if env.xact.cluster().in_recovery() {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot manipulate replication origins during recovery"
        ));
    }
    Ok(())
}

/// `replorigin_by_name`: the origin's id (`None` if missing and `missing_ok`).
pub fn by_name(cx: &FnCx, name: &str, missing_ok: bool) -> Result<Option<u16>> {
    origin_by_name(cx.io.cat, cx.env()?.xact, name, missing_ok)
}

pub fn origin_by_name(
    cat: &CatalogSnapshot,
    x: &Transaction,
    name: &str,
    missing_ok: bool,
) -> Result<Option<u16>> {
    let found = (cat.replication_origins(x)?.into_iter())
        .find(|(_, n)| n == name)
        .map(|(id, _)| id as u16);
    if found.is_none() && !missing_ok {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "replication origin \"%s\" does not exist", name
        ));
    }
    Ok(found)
}

/// `replorigin_create`.
pub fn create(cat: &CatalogSnapshot, x: &Transaction, name: &str) -> Result<u16> {
    // ExclusiveLock on pg_replication_origin: one creator at a time
    x.lock_relation(0, catalog::PG_REPLICATION_ORIGIN, storage::lmgr::EXCLUSIVE)?;
    let used: Vec<u32> = (cat.replication_origins(x)?.iter()).map(|o| o.0).collect();
    let Some(id) = (1..=MAX_ORIGIN).find(|i| !used.contains(i)) else {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "could not find free replication origin ID"
        ));
    };
    cat.replication_origin_insert(x, id, name)?;
    Ok(id as u16)
}

/// `replorigin_drop_by_name`: with `nowait` off, waits for a session
/// that has the origin set up to let go of it.
pub fn drop_by_name(
    cat: &CatalogSnapshot,
    x: &Transaction,
    name: &str,
    missing_ok: bool,
    nowait: bool,
) -> Result<()> {
    x.lock_relation(
        0,
        catalog::PG_REPLICATION_ORIGIN,
        storage::lmgr::ROW_EXCLUSIVE,
    )?;
    let Some(id) = origin_by_name(cat, x, name, missing_ok)? else {
        return Ok(());
    };
    // Lock the origin to prevent concurrent drops; it may be gone then
    let lock = storage::lmgr::ACCESS_EXCLUSIVE;
    x.lock_object(0, catalog::PG_REPLICATION_ORIGIN, id as u32, lock, false)?;
    if origin_by_name(cat, x, name, missing_ok)?.is_none() {
        return Ok(());
    }
    // replorigin_state_clear
    // ponytail: polls; stock sleeps on the origin's condition variable
    loop {
        match x.cluster().origin_drop_logged(id) {
            Err(e) if !nowait && e.code == sqlstate::OBJECT_IN_USE => {
                x.check_cancel()?;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            r => break r?,
        }
    }
    cat.replication_origin_delete(x, id as u32)
}

fn no_origin() -> errors::PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "no replication origin is configured"
    )
}

/// `replorigin_session_setup` for this backend (`acquired_by`: a backend
/// that set it up already, to share it).
pub fn session_setup(env: &Env, id: u16, acquired_by: i32) -> Result<()> {
    if env.xact.origin().0 != 0 {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot setup replication origin when one is already setup"
        ));
    }
    let pid = env.session.backend_pid;
    env.xact.cluster().origins.acquire(id, pid, acquired_by)?;
    env.xact.set_origin((id, 0, 0));
    Ok(())
}

/// `replorigin_session_reset`.
pub fn session_reset(env: &Env) -> Result<()> {
    let id = env.xact.origin().0;
    if id == 0 {
        return Err(no_origin());
    }
    (env.xact.cluster().origins).release(id, env.session.backend_pid);
    env.xact.set_origin((0, 0, 0));
    Ok(())
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_replication_origin_create" => Native::Scalar(|cx, a| {
            let env = cx.env()?;
            check(&env, false)?;
            let name = text_arg(&a[0]);
            if name.len() > MAX_RONAME_LEN {
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "replication origin name is too long"
                )
                .detail(
                    "Replication origin names must be no longer than %d bytes.",
                    vec![(MAX_RONAME_LEN as i32).into()],
                ));
            }
            if name == "any" || name == "none" || name.starts_with("pg_") {
                return Err(error!(
                    sqlstate::RESERVED_NAME,
                    "replication origin name \"%s\" is reserved",
                    name.as_str()
                )
                .detail(
                    "Origin names \"%s\", \"%s\", and names starting with \"pg_\" are reserved.",
                    errors::args!["any", "none"],
                ));
            }
            Ok(Some(Datum::from_oid(
                create(cx.io.cat, cx.env()?.xact, &name)? as u32,
            )))
        }),
        "pg_replication_origin_drop" => Native::Scalar(|cx, a| {
            check(&cx.env()?, false)?;
            drop_by_name(cx.io.cat, cx.env()?.xact, &text_arg(&a[0]), false, true)?;
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_replication_origin_oid" => Native::Scalar(|cx, a| {
            check(&cx.env()?, false)?;
            Ok(by_name(cx, &text_arg(&a[0]), true)?.map(|id| Datum::from_oid(id as u32)))
        }),
        "pg_replication_origin_session_setup" => Native::Scalar(|cx, a| {
            let env = cx.env()?;
            check(&env, true)?;
            let id = by_name(cx, &text_arg(&a[0]), false)?.unwrap_or(0);
            let pid = a.get(1).and_then(|d| d.as_ref()).map_or(0, |d| d.as_i32());
            session_setup(&env, id, pid)?;
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_replication_origin_session_reset" => Native::Scalar(|cx, _| {
            let env = cx.env()?;
            check(&env, true)?;
            session_reset(&env)?;
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_replication_origin_session_is_setup" => Native::Scalar(|cx, _| {
            let env = cx.env()?;
            check(&env, true)?;
            Ok(Some(Datum::from_bool(env.xact.origin().0 != 0)))
        }),
        "pg_replication_origin_session_progress" => Native::Scalar(|cx, a| {
            let env = cx.env()?;
            check(&env, true)?;
            let id = env.xact.origin().0;
            if id == 0 {
                return Err(no_origin());
            }
            let c = env.xact.cluster();
            let s = c.origins.get(id).unwrap_or_default();
            if a[0].as_ref().is_some_and(|d| d.as_bool()) && s.local_lsn != 0 {
                c.flush_wal(s.local_lsn)?;
            }
            Ok(lsn(s.remote_lsn))
        }),
        "pg_replication_origin_xact_setup" => Native::Scalar(|cx, a| {
            let env = cx.env()?;
            check(&env, true)?;
            let id = env.xact.origin().0;
            if id == 0 {
                return Err(no_origin());
            }
            let l = a[0].as_ref().map_or(0, |d| d.as_i64() as u64);
            let ts = a[1].as_ref().map_or(0, |d| d.as_i64());
            env.xact.set_origin((id, l, ts));
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_replication_origin_xact_reset" => Native::Scalar(|cx, _| {
            let env = cx.env()?;
            check(&env, true)?;
            let id = env.xact.origin().0;
            env.xact.set_origin((id, 0, 0));
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_replication_origin_advance" => Native::Scalar(|cx, a| {
            let env = cx.env()?;
            check(&env, true)?;
            let id = by_name(cx, &text_arg(&a[0]), false)?.unwrap_or(0);
            let l = a[1].as_ref().map_or(0, |d| d.as_i64() as u64);
            env.xact.cluster().origin_advance_logged(id, l, true)?;
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_replication_origin_progress" => Native::Scalar(|cx, a| {
            let env = cx.env()?;
            check(&env, true)?;
            let id = by_name(cx, &text_arg(&a[0]), false)?.unwrap_or(0);
            let c = env.xact.cluster();
            let s = c.origins.get(id).unwrap_or_default();
            if a[1].as_ref().is_some_and(|d| d.as_bool()) && s.local_lsn != 0 {
                c.flush_wal(s.local_lsn)?;
            }
            Ok(lsn(s.remote_lsn))
        }),
        "pg_show_replication_origin_status" => Native::Set(|cx, _| {
            let env = cx.env()?;
            check(&env, true)?;
            let names = cx.io.cat.replication_origins(env.xact)?;
            let rows: Vec<_> = (env.xact.cluster().origins.list().into_iter())
                .map(|s| {
                    let name = (names.iter())
                        .find(|n| n.0 == s.id as u32)
                        .map(|n| Datum::from_bytes(n.1.as_bytes()));
                    Ok(vec![
                        Some(Datum::from_oid(s.id as u32)),
                        name,
                        Some(Datum::from_i64(s.remote_lsn as i64)),
                        Some(Datum::from_i64(s.local_lsn as i64)),
                    ])
                })
                .collect();
            Ok(Box::new(rows.into_iter()) as Rows)
        }),
        _ => return None,
    })
}
