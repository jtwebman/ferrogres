//! contrib/pg_prewarm (pg_prewarm.c). The autoprewarm worker is not here.

use crate::inspect::{no_storage, open, s};
use ext::storage::Fork;
use ext::{Cx, Datum, Function, Library, Registry, Result, args, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "pg_prewarm",
    register,
};

fn register(r: &mut Registry) {
    r.add("pg_prewarm", Function::WithCx(prewarm));
    // ponytail: no autoprewarm worker (it needs a bgworker thread and
    // the autoprewarm.blocks dump); the test suite doesn't use them.
    for s in ["autoprewarm_start_worker", "autoprewarm_dump_now"] {
        r.add(
            s,
            Function::WithCx(|_, _| {
                Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "autoprewarm is not supported"
                ))
            }),
        );
    }
}

/// `aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(relkind), name)`.
fn no_priv(relkind: u8, name: &str) -> ext::Error {
    let c = sqlstate::INSUFFICIENT_PRIVILEGE;
    match relkind {
        b'i' | b'I' => error!(c, "permission denied for index %s", name),
        b'S' => error!(c, "permission denied for sequence %s", name),
        b'v' => error!(c, "permission denied for view %s", name),
        b'm' => error!(c, "permission denied for materialized view %s", name),
        b'c' => error!(c, "permission denied for type %s", name),
        b'f' => error!(c, "permission denied for foreign table %s", name),
        _ => error!(c, "permission denied for table %s", name),
    }
}

// matches contrib/pg_prewarm/pg_prewarm.c pg_prewarm
fn prewarm(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let bad = |m: &'static str| {
        ext::Error::new(
            ext::Level::Error,
            sqlstate::INVALID_PARAMETER_VALUE,
            m,
            vec![],
        )
    };
    let relid = (a[0].as_ref())
        .ok_or_else(|| bad("relation cannot be null"))?
        .as_oid();
    let ty = s(a[1]
        .as_ref()
        .ok_or_else(|| bad("prewarm type cannot be null"))?);
    if !matches!(ty.as_str(), "prefetch" | "read" | "buffer") {
        return Err(bad("invalid prewarm type").hint(
            "Valid prewarm types are \"prefetch\", \"read\", and \"buffer\".",
            vec![],
        ));
    }
    let fork_name = s(a[2]
        .as_ref()
        .ok_or_else(|| bad("relation fork cannot be null"))?);
    let fork = Fork::from_name(&fork_name).ok_or_else(|| {
        bad("invalid fork name").hint(
            "Valid fork names are \"main\", \"fsm\", \"vm\", and \"init\".",
            vec![],
        )
    })?;
    let (i, r) = open(cx, relid)?;
    let priv_oid = match r.relkind {
        b'i' | b'I' => r.index.map(|x| x.heap).filter(|&o| o != 0),
        _ => Some(relid),
    };
    let Some(priv_oid) = priv_oid else {
        return Err(error!(
            sqlstate::UNDEFINED_TABLE,
            "could not find parent table of index \"%s\"",
            r.name.as_str()
        ));
    };
    if !cx.superuser() {
        let q = cx.query(
            "SELECT has_table_privilege($1, 'SELECT')",
            &[(ext::typoid::OID, Some(Datum::from_oid(priv_oid)))],
            true,
            0,
        )?;
        if q.rows[0][0].as_ref().is_some_and(|d| !d.as_bool()) {
            return Err(no_priv(r.relkind, &r.name));
        }
    }
    if r.locator.is_none() {
        return Err(no_storage(&r));
    }
    if !i.fork_exists(&r, fork)? {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "fork \"%s\" does not exist for this relation",
            fork_name.as_str()
        ));
    }
    let nblocks = i.nblocks(&r, fork)? as i64;
    let range = |d: &Option<Datum>, dflt: i64, m: &'static str| -> Result<i64> {
        let Some(d) = d else { return Ok(dflt) };
        let v = d.as_i64();
        if v < 0 || v >= nblocks {
            return Err(ext::Error::new(
                ext::Level::Error,
                sqlstate::INVALID_PARAMETER_VALUE,
                m,
                args![nblocks - 1],
            ));
        }
        Ok(v)
    };
    let first = range(&a[3], 0, "starting block number must be between 0 and %lld")?;
    let last = range(
        &a[4],
        nblocks - 1,
        "ending block number must be between 0 and %lld",
    )?;
    let mut done = 0i64;
    for blk in first..=last {
        // prefetch is only a hint (nothing to do); read and buffer both
        // bring the block into the pool (ponytail: `read` stock bypasses
        // shared buffers).
        if ty != "prefetch" {
            i.read_page(&r, fork, blk as u32)?;
        }
        done += 1;
    }
    Ok(Some(Datum::from_i64(done)))
}
