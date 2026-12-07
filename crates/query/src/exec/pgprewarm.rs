//! contrib/pg_prewarm (pg_prewarm.c). The autoprewarm worker is not here.

use super::funcs::{FnCx, Native};
use super::pageinspect::{open, s};
use errors::{Result, error, sqlstate};
use storage::Fork;
use types::Datum;

fn bad_arg(m: &'static str, a: Vec<errors::Arg>) -> errors::PgError {
    errors::PgError::new(
        errors::Severity::Error,
        sqlstate::INVALID_PARAMETER_VALUE,
        m,
        a,
    )
}

// matches contrib/pg_prewarm/pg_prewarm.c pg_prewarm
fn prewarm(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let bad = |m: &'static str| bad_arg(m, vec![]);
    let relid = a[0]
        .as_ref()
        .ok_or_else(|| bad("relation cannot be null"))?
        .as_oid();
    let ty = a[1]
        .as_ref()
        .ok_or_else(|| bad("prewarm type cannot be null"))?;
    let ty = s(ty);
    if !matches!(ty.as_str(), "prefetch" | "read" | "buffer") {
        return Err(bad("invalid prewarm type").hint(
            "Valid prewarm types are \"prefetch\", \"read\", and \"buffer\".",
            vec![],
        ));
    }
    let fork = a[2]
        .as_ref()
        .ok_or_else(|| bad("relation fork cannot be null"))?;
    let fork_name = s(fork);
    let fork = match fork_name.as_str() {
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
    };
    let ctx = cx.env()?;
    let r = open(cx, relid)?;
    let cat = cx.io.cat;
    let priv_oid = if r.relkind == b'i' || r.relkind == b'I' {
        cat.index(relid).map(|i| i.indrelid).filter(|&o| o != 0)
    } else {
        Some(relid)
    };
    let Some(priv_oid) = priv_oid else {
        return Err(error!(
            sqlstate::UNDEFINED_TABLE,
            "could not find parent table of index \"%s\"",
            r.name.as_str()
        ));
    };
    if !ctx.superuser
        && cat.pg_class_aclmask(
            priv_oid,
            ctx.role,
            catalog::ACL_SELECT,
            catalog::MaskHow::Any,
        ) == 0
    {
        return Err(crate::aclchk::aclcheck_error(
            crate::aclchk::relkind_objtype(r.relkind),
            r.name.as_str(),
        ));
    }
    let Some(loc) = r.loc else {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" does not have storage",
            r.name.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    };
    if !r.cluster.smgr.exists(&loc, fork) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "fork \"%s\" does not exist for this relation",
            fork_name.as_str()
        ));
    }
    let nblocks = r.nblocks(fork)? as i64;
    let range = |d: &Option<Datum>, dflt: i64, m: &'static str| -> Result<i64> {
        let Some(d) = d else { return Ok(dflt) };
        let v = d.as_i64();
        if v < 0 || v >= nblocks {
            return Err(bad_arg(m, errors::args![nblocks - 1]));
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
            r.page(fork, blk as u32)?;
        }
        done += 1;
    }
    Ok(Some(Datum::from_i64(done)))
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_prewarm" => Native::Scalar(prewarm),
        // ponytail: no autoprewarm worker (it needs a bgworker thread and
        // the autoprewarm.blocks dump); the test suite doesn't use them.
        "autoprewarm_start_worker" | "autoprewarm_dump_now" => Native::Scalar(|_, _| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "autoprewarm is not supported"
            ))
        }),
        _ => return None,
    })
}
