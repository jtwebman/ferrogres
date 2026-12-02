//! `pg_restore_extended_stats` and `pg_clear_extended_stats`
//! (src/backend/statistics/extended_stats_funcs.c).

use crate::exec::funcs::{FnCx, Native};
use crate::statsimport::{ArgInfo, Ctx, ai, lookup_target, required, restore, text_of};
use catalog::CatalogSnapshot;
use errors::{Arg, PgError, Result, Severity, args, sqlstate};
use storage::Oid;
use types::Datum;

const TEXT: Oid = 25;
const BOOL: Oid = 16;
const PG_STATISTIC_EXT_DATA_RELID: Oid = 3429;

pub(crate) const EXT_ARGS: &[ArgInfo] = &[
    ai("schemaname", TEXT),
    ai("relname", TEXT),
    ai("statistics_schemaname", TEXT),
    ai("statistics_name", TEXT),
    ai("inherited", BOOL),
    ai("n_distinct", 3361),
    ai("dependencies", 3402),
    ai("most_common_vals", 1009),
    ai("most_common_freqs", 1022),
    ai("most_common_base_freqs", 1022),
    ai("exprs", 3802),
];

type Args = Vec<Option<Datum>>;

pub(crate) fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_restore_extended_stats" => {
            Native::Scalar(|cx, a| {
            restore(cx, a, EXT_ARGS, crate::statsext_import::extended_update)
        })
        }
        "pg_clear_extended_stats" => Native::Scalar(clear_extended),
        "pg_stats_ext_mcvlist_items" => Native::Set(crate::statsext_import::mcvlist_items),
        _ => return None,
    })
}

/// The statistics object `statistics_schemaname.statistics_name` on
/// `relid`: `None` after the WARNING if there is none.
pub(crate) fn find_statext(
    c: &Ctx,
    cat: &CatalogSnapshot,
    relid: Oid,
    a: &Args,
    restore: bool,
) -> Option<catalog::PgStatisticExt> {
    let nspname = text_of(a[2].as_ref().unwrap());
    let stxname = text_of(a[3].as_ref().unwrap());
    let warn = |code, id: &'static str, args: Vec<Arg>| {
        c.warn(PgError::new(Severity::Warning, code, id, args));
    };
    let Some(ns) = cat.namespace_by_name(&nspname) else {
        warn(
            sqlstate::UNDEFINED_OBJECT,
            "could not find schema \"%s\"",
            args![nspname],
        );
        return None;
    };
    let Some(st) = cat.statext_by_name(&stxname, ns.oid) else {
        warn(
            sqlstate::UNDEFINED_OBJECT,
            "could not find extended statistics object \"%s.%s\"",
            args![nspname, stxname],
        );
        return None;
    };
    if st.stxrelid != relid {
        let msg = if restore {
            "could not restore extended statistics object \"%s.%s\": incorrect relation \"%s.%s\" specified"
        } else {
            "could not clear extended statistics object \"%s.%s\": incorrect relation \"%s.%s\" specified"
        };
        warn(
            sqlstate::INVALID_PARAMETER_VALUE,
            msg,
            args![
                nspname,
                stxname,
                text_of(a[0].as_ref().unwrap()),
                text_of(a[1].as_ref().unwrap())
            ],
        );
        return None;
    }
    Some(st.clone())
}

pub(crate) fn required_ext(a: &Args) -> Result<()> {
    for i in 0..5 {
        required(a, EXT_ARGS, i)?;
    }
    Ok(())
}

fn clear_extended(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let c = Ctx::new(cx)?;
    let args: Args = a.to_vec();
    required_ext(&args)?;
    let relid = lookup_target(
        &c,
        &text_of(a[0].as_ref().unwrap()),
        &text_of(a[1].as_ref().unwrap()),
    )?;
    let cat = c.cat();
    if let Some(st) = find_statext(&c, &cat, relid, &args, false) {
        let inh = a[4].as_ref().unwrap().as_bool();
        cat.catalog_delete(c.env.xact, PG_STATISTIC_EXT_DATA_RELID, 2, |v| {
            v[0].as_ref().map(|d| d.as_oid()) == Some(st.oid)
                && v[1].as_ref().map(|d| d.as_bool()) == Some(inh)
        })?;
        c.env.xact.command_counter_increment()?;
    }
    Ok(Some(Datum::ByVal(0)))
}

