//! `pg_restore_extended_stats` and `pg_clear_extended_stats`
//! (src/backend/statistics/extended_stats_funcs.c).

use crate::exec::funcs::{FnCx, Native};
use crate::statsimport::{ArgInfo, Ctx, ai, lookup_target, required, restore, text_of};
use catalog::CatalogSnapshot;
use errors::{Arg, PgError, Result, Severity, args, error, sqlstate};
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
            Native::Scalar(|cx, a| restore(cx, a, EXT_ARGS, extended_update))
        }
        "pg_clear_extended_stats" => Native::Scalar(clear_extended),
        _ => return None,
    })
}

/// The statistics object `statistics_schemaname.statistics_name` on
/// `relid`: `None` after the WARNING if there is none.
fn find_statext(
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

fn required_ext(a: &Args) -> Result<()> {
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

/// `extended_statistics_update`, up to storing the data: the argument
/// checks are stock's, but ndistinct, dependencies, MCV and expression
/// values can't be validated or stored yet.
// ponytail: no pg_ndistinct/pg_dependencies/pg_mcv_list I/O, so restoring
// data for them is an error; add with those types' parsers.
fn extended_update(c: &Ctx, a: &Args) -> Result<bool> {
    let mut success = true;
    let (mut has_nd, mut has_dep, mut has_expr) = (a[5].is_some(), a[6].is_some(), a[10].is_some());
    let mut has_mcv = a[7].is_some() && a[8].is_some() && a[9].is_some();
    required_ext(a)?;
    let relid = lookup_target(
        c,
        &text_of(a[0].as_ref().unwrap()),
        &text_of(a[1].as_ref().unwrap()),
    )?;
    let cat = c.cat();
    let Some(st) = find_statext(c, &cat, relid, a, true) else {
        return Ok(false);
    };
    let (nspname, stxname) = (
        text_of(a[2].as_ref().unwrap()),
        text_of(a[3].as_ref().unwrap()),
    );
    let enabled = |k: u8| st.stxkind.contains(&k);
    let unsupported =
        |id: &'static str, args: Vec<Arg>| {
            c.warn(
            PgError::new(Severity::Warning, sqlstate::INVALID_PARAMETER_VALUE, id, args).hint(
                "Extended statistics object \"%s.%s\" does not support statistics of this type.",
                args![nspname.as_str(), stxname.as_str()],
            ),
        );
        };
    if has_nd && !enabled(b'd') {
        unsupported("cannot specify parameter \"%s\"", args![EXT_ARGS[5].name]);
        has_nd = false;
        success = false;
    }
    if has_dep && !enabled(b'f') {
        unsupported("cannot specify parameter \"%s\"", args![EXT_ARGS[6].name]);
        has_dep = false;
        success = false;
    }
    let any_mcv = a[7].is_some() || a[8].is_some() || a[9].is_some();
    if !enabled(b'm') {
        if any_mcv {
            unsupported(
                "cannot specify parameters \"%s\", \"%s\", or \"%s\"",
                args![EXT_ARGS[7].name, EXT_ARGS[8].name, EXT_ARGS[9].name],
            );
            has_mcv = false;
            success = false;
        }
    } else if !has_mcv && any_mcv {
        c.warn(PgError::new(
            Severity::Warning,
            sqlstate::INVALID_PARAMETER_VALUE,
            "could not use \"%s\", \"%s\", and \"%s\": missing one or more parameters",
            args![EXT_ARGS[7].name, EXT_ARGS[8].name, EXT_ARGS[9].name],
        ));
        success = false;
    }
    if has_expr && !enabled(b'e') {
        unsupported("cannot specify parameter \"%s\"", args![EXT_ARGS[10].name]);
        has_expr = false;
        success = false;
    }
    if has_nd || has_dep || has_mcv || has_expr {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "restoring extended statistics data is not supported yet"
        ));
    }
    Ok(success)
}
