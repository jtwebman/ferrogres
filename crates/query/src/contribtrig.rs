//! Trigger functions of contrib modules that run queries: lo_manage
//! (contrib/lo/lo.c) and contrib/spi's autoinc, refint, moddatetime and
//! insert_username. They are C functions of the extension scripts; the
//! trigger manager calls [`lookup`]'s function for them.

use crate::analyze::ParseParams;
use crate::exec::ExecCx;
use crate::exec::expr::Row;
use crate::spi::{Spi, SpiResult, TriggerCall};
use errors::{Result, error, sqlstate};
use parser::RawParseMode;
use std::cell::RefCell;
use types::Datum;
use types::typoid::{INT4, TEXT, TIMESTAMP, TIMESTAMPTZ};

pub type TrigFn = fn(&ExecCx, &TriggerCall) -> Result<Option<Row>>;

/// The Rust trigger function for symbol `symbol` of library `module`.
pub fn lookup(module: &str, symbol: &str) -> Option<TrigFn> {
    Some(match (module, symbol) {
        ("lo", "lo_manage") => lo_manage,
        ("autoinc", "autoinc") => autoinc,
        ("refint", "check_primary_key") => check_primary_key,
        ("refint", "check_foreign_key") => check_foreign_key,
        ("moddatetime", "moddatetime") => moddatetime,
        ("insert_username", "insert_username") => insert_username,
        _ => return None,
    })
}

fn internal(msg: &'static str) -> errors::PgError {
    errors::PgError::new(
        errors::Severity::Error,
        sqlstate::INTERNAL_ERROR,
        msg,
        vec![],
    )
}

fn spi<'a>(cx: &ExecCx<'a>) -> Result<Spi<'a>> {
    Spi::from_exec(cx, false).ok_or_else(|| internal("function needs a session but has none"))
}

fn run(
    spi: &Spi,
    sql: &str,
    types: &[types::Oid],
    params: &[Option<Datum>],
    n: u64,
) -> Result<SpiResult> {
    let pp = ParseParams {
        types: RefCell::new(types.to_vec()),
        variable: false,
    };
    // _SPI_error_callback: `SQL statement "..."` context
    let ctx = |e| {
        crate::exec::sqlfunc::add_context(
            e,
            errors::Msg {
                id: "SQL statement \"%s\"",
                args: vec![errors::Arg::from(sql)],
            },
        )
    };
    let plan = spi
        .prepare(sql, RawParseMode::Default, Some(&pp))
        .map_err(ctx)?;
    spi.execute(&plan, params, n).map_err(ctx)
}

/// `SPI_fnumber` (0-based here).
fn fnumber(c: &TriggerCall, name: &str) -> Option<usize> {
    c.cols.iter().position(|col| col.name == name)
}

/// The tuple the trigger manager is to use: the new row of an INSERT or
/// UPDATE, else the old one.
fn trigtuple(c: &TriggerCall) -> Option<Row> {
    c.new.clone().or_else(|| c.old.clone())
}

fn is(c: &TriggerCall, bit: i16) -> bool {
    c.event & bit != 0
}

pub(crate) fn quote_literal(s: &str) -> String {
    // quote_literal_cstr: backslashes force an E'' string
    let mut out = String::new();
    if s.contains('\\') {
        out.push('E');
    }
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' || ch == '\\' {
            out.push(ch);
        }
        out.push(ch);
    }
    out.push('\'');
    out
}

/// `SPI_getvalue`: the column's text, `None` for NULL.
fn getvalue(spi: &Spi, row: &Row, c: &TriggerCall, i: usize) -> Result<Option<String>> {
    let cat = spi.catalog()?;
    row[i]
        .as_ref()
        .map(|d| spi.output(&cat, c.cols[i].typ, d))
        .transpose()
}

use crate::trigger::{BEFORE, DELETE, INSERT, INSTEAD, ROW, UPDATE};

/// `TRIGGER_FIRED_AFTER`: neither BEFORE nor INSTEAD OF.
fn after(c: &TriggerCall) -> bool {
    c.event & (BEFORE | INSTEAD) == 0
}

// ---- lo_manage ----

fn lo_manage(cx: &ExecCx, c: &TriggerCall) -> Result<Option<Row>> {
    let name = &c.trigger.tgname;
    if !is(c, ROW) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "%s: must be fired for row", name
        ));
    }
    let Some(arg) = c.args.first() else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "%s: no column name provided in the trigger definition", name
        ));
    };
    let ret = if is(c, UPDATE) {
        c.new.clone()
    } else {
        c.old.clone()
    };
    let Some(attnum) = fnumber(c, arg) else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "%s: column \"%s\" does not exist", name, arg
        ));
    };
    let sp = spi(cx)?;
    let unlink = |sp: &Spi, oid: &str| -> Result<()> {
        // atooid
        let n: u32 = oid.parse().unwrap_or(0);
        run(
            sp,
            &format!("select pg_catalog.lo_unlink({n}::pg_catalog.oid)"),
            &[],
            &[],
            0,
        )?;
        Ok(())
    };
    if let (Some(new), Some(old)) = (&c.new, &c.old) {
        let orig = getvalue(&sp, old, c, attnum)?;
        let newv = getvalue(&sp, new, c, attnum)?;
        if let Some(o) = orig
            && newv.as_deref() != Some(o.as_str())
        {
            unlink(&sp, &o)?;
        }
    }
    if is(c, DELETE)
        && let Some(old) = &c.old
        && let Some(o) = getvalue(&sp, old, c, attnum)?
    {
        unlink(&sp, &o)?;
    }
    Ok(ret)
}

// ---- contrib/spi ----

fn autoinc(cx: &ExecCx, c: &TriggerCall) -> Result<Option<Row>> {
    if !is(c, ROW) {
        return Err(internal("must be fired for row"));
    }
    if !is(c, BEFORE) {
        return Err(internal("must be fired before event"));
    }
    if !is(c, INSERT) && !is(c, UPDATE) {
        return Err(internal("cannot process DELETE events"));
    }
    let mut row = trigtuple(c).ok_or_else(|| internal("no row"))?;
    let relname = &c.rel.relname;
    let args = c.args;
    if args.is_empty() || !args.len().is_multiple_of(2) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "autoinc (%s): even number gt 0 of arguments was expected", relname
        ));
    }
    let sp = spi(cx)?;
    for pair in args.chunks(2) {
        let Some(attnum) = fnumber(c, &pair[0]) else {
            return Err(error!(
                sqlstate::TRIGGERED_ACTION_EXCEPTION,
                "\"%s\" has no attribute \"%s\"", relname, &pair[0]
            ));
        };
        if c.cols[attnum].typ != INT4 {
            return Err(error!(
                sqlstate::TRIGGERED_ACTION_EXCEPTION,
                "attribute \"%s\" of \"%s\" must be type INT4", &pair[0], relname
            ));
        }
        if row[attnum].as_ref().is_some_and(|d| d.as_i32() != 0) {
            continue;
        }
        let sql = format!(
            "select pg_catalog.nextval({}::pg_catalog.text)",
            quote_literal(&pair[1])
        );
        let next = || -> Result<i32> {
            let r = run(&sp, &sql, &[], &[], 0)?;
            Ok(r.rows[0][0].as_ref().map_or(0, |d| d.as_i64() as i32))
        };
        let mut v = next()?;
        if v == 0 {
            v = next()?;
        }
        row[attnum] = Some(Datum::from_i32(v));
    }
    Ok(Some(row))
}

fn moddatetime(cx: &ExecCx, c: &TriggerCall) -> Result<Option<Row>> {
    if !is(c, ROW) {
        return Err(internal("moddatetime: must be fired for row"));
    }
    if !is(c, BEFORE) {
        return Err(internal("moddatetime: must be fired before event"));
    }
    if is(c, INSERT) {
        return Err(internal("moddatetime: cannot process INSERT events"));
    }
    if !is(c, UPDATE) {
        return Err(internal("moddatetime: cannot process DELETE events"));
    }
    let mut row = c.new.clone().ok_or_else(|| internal("no row"))?;
    let relname = &c.rel.relname;
    if c.args.len() != 1 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "moddatetime (%s): A single argument was expected", relname
        ));
    }
    let Some(attnum) = fnumber(c, &c.args[0]) else {
        return Err(error!(
            sqlstate::TRIGGERED_ACTION_EXCEPTION,
            "\"%s\" has no attribute \"%s\"", relname, &c.args[0]
        ));
    };
    let ty = match c.cols[attnum].typ {
        TIMESTAMP => "timestamp",
        TIMESTAMPTZ => "timestamptz",
        _ => {
            return Err(error!(
                sqlstate::TRIGGERED_ACTION_EXCEPTION,
                "attribute \"%s\" of \"%s\" must be type TIMESTAMP or TIMESTAMPTZ",
                &c.args[0],
                relname
            ));
        }
    };
    let r = run(
        &spi(cx)?,
        &format!("select 'now'::pg_catalog.{ty}"),
        &[],
        &[],
        0,
    )?;
    row[attnum] = r.rows[0][0].clone();
    Ok(Some(row))
}

fn insert_username(cx: &ExecCx, c: &TriggerCall) -> Result<Option<Row>> {
    if !is(c, ROW) {
        return Err(internal("insert_username: must be fired for row"));
    }
    if !is(c, BEFORE) {
        return Err(internal("insert_username: must be fired before event"));
    }
    if !is(c, INSERT) && !is(c, UPDATE) {
        return Err(internal("insert_username: cannot process DELETE events"));
    }
    let mut row = trigtuple(c).ok_or_else(|| internal("no row"))?;
    let relname = &c.rel.relname;
    if c.args.len() != 1 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "insert_username (%s): one argument was expected", relname
        ));
    }
    let Some(attnum) = fnumber(c, &c.args[0]) else {
        return Err(error!(
            sqlstate::TRIGGERED_ACTION_EXCEPTION,
            "\"%s\" has no attribute \"%s\"", relname, &c.args[0]
        ));
    };
    if c.cols[attnum].typ != TEXT {
        return Err(error!(
            sqlstate::TRIGGERED_ACTION_EXCEPTION,
            "attribute \"%s\" of \"%s\" must be type TEXT", &c.args[0], relname
        ));
    }
    let r = run(
        &spi(cx)?,
        "select current_user::pg_catalog.text",
        &[],
        &[],
        0,
    )?;
    row[attnum] = r.rows[0][0].clone();
    Ok(Some(row))
}

type KeyValues = (Vec<Option<Datum>>, Vec<types::Oid>);

/// `refint`'s argument check shared by both triggers: the key columns'
/// values (`None` if one is NULL) and types.
fn key_values(c: &TriggerCall, row: &Row, names: &[String]) -> Result<Option<KeyValues>> {
    let mut vals = Vec::new();
    let mut tys = Vec::new();
    for n in names {
        let Some(i) = fnumber(c, n) else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "there is no attribute \"%s\" in relation \"%s\"", n, &c.rel.relname
            ));
        };
        if row[i].is_none() {
            return Ok(None);
        }
        vals.push(row[i].clone());
        tys.push(c.cols[i].typ);
    }
    Ok(Some((vals, tys)))
}

fn check_primary_key(cx: &ExecCx, c: &TriggerCall) -> Result<Option<Row>> {
    if !is(c, ROW) {
        return Err(internal("check_primary_key: must be fired for row"));
    }
    if !after(c) {
        return Err(internal(
            "check_primary_key: must be fired by AFTER trigger",
        ));
    }
    let tuple = if is(c, INSERT) {
        c.new.clone()
    } else if is(c, DELETE) {
        return Err(internal("check_primary_key: cannot process DELETE events"));
    } else {
        c.new.clone()
    }
    .ok_or_else(|| internal("no row"))?;
    let args = c.args;
    if args.len() % 2 != 1 {
        return Err(internal(
            "check_primary_key: odd number of arguments should be specified",
        ));
    }
    let nkeys = args.len() / 2;
    let relname = &args[nkeys];
    let Some((kvals, tys)) = key_values(c, &tuple, &args[..nkeys])? else {
        return Ok(Some(tuple));
    };
    let quals: Vec<String> = (1..=nkeys)
        .map(|i| format!("{} = ${} ", args[i + nkeys], i))
        .collect();
    let sql = format!("select 1 from {} where {}", relname, quals.join("and "));
    let r = run(&spi(cx)?, &sql, &tys, &kvals, 1)?;
    if r.processed == 0 {
        return Err(error!(
            sqlstate::TRIGGERED_ACTION_EXCEPTION,
            "tuple references non-existent key"
        )
        .detail(
            "Trigger \"%s\" found tuple referencing non-existent key in \"%s\".",
            errors::args![&c.trigger.tgname, relname],
        ));
    }
    Ok(Some(tuple))
}

fn check_foreign_key(cx: &ExecCx, c: &TriggerCall) -> Result<Option<Row>> {
    if !is(c, ROW) {
        return Err(internal("check_foreign_key: must be fired for row"));
    }
    if is(c, INSERT) {
        return Err(internal("check_foreign_key: cannot process INSERT events"));
    }
    if !after(c) {
        return Err(internal(
            "check_foreign_key: must be fired by AFTER trigger",
        ));
    }
    let trigtuple = c.old.clone().ok_or_else(|| internal("no row"))?;
    let newtuple = if is(c, UPDATE) { c.new.clone() } else { None };
    let is_update = newtuple.is_some();
    let args = c.args;
    if args.len() < 5 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "check_foreign_key: too short %d (< 5) list of arguments",
            args.len() as i32
        ));
    }
    let nrefs: i32 = args[0].trim().parse().map_err(|_| {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", "integer", &args[0]
        )
    })?;
    if nrefs < 1 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "check_foreign_key: %d (< 1) number of references specified", nrefs
        ));
    }
    let nrefs = nrefs as usize;
    let action = args[1].bytes().next().map_or(0, |b| b.to_ascii_lowercase());
    if !matches!(action, b'r' | b'c' | b's') {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "check_foreign_key: invalid action %s", &args[1]
        ));
    }
    let rest = &args[2..];
    let nargs = rest.len();
    let nkeys = (nargs as i64 - nrefs as i64) / (nrefs as i64 + 1);
    if nkeys <= 0 || nargs as i64 != nrefs as i64 + nkeys * (nrefs as i64 + 1) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "check_foreign_key: invalid number of arguments %d for %d references",
            (nargs + 2) as i32,
            nrefs as i32
        ));
    }
    let nkeys = nkeys as usize;
    let keynames = &rest[..nkeys];
    let sp = spi(cx)?;
    // key values from the old row; stop if one is NULL, noting changes
    let mut kvals = Vec::new();
    let mut tys = Vec::new();
    let mut isequal = true;
    for n in keynames {
        let Some(i) = fnumber(c, n) else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "there is no attribute \"%s\" in relation \"%s\"", n, &c.rel.relname
            ));
        };
        if trigtuple[i].is_none() {
            return Ok(Some(newtuple.unwrap_or(trigtuple)));
        }
        if let Some(nt) = &newtuple {
            let oldval = getvalue(&sp, &trigtuple, c, i)?;
            let newval = getvalue(&sp, nt, c, i)?;
            if newval.is_none() || newval != oldval {
                isequal = false;
            }
        }
        kvals.push(trigtuple[i].clone());
        tys.push(c.cols[i].typ);
    }
    let refs = &rest[nkeys..];
    let mut sqls = Vec::new();
    for r in 0..nrefs {
        let a2 = &refs[r * (nkeys + 1)..(r + 1) * (nkeys + 1)];
        let relname = &a2[0];
        let mut sql = String::new();
        match action {
            b'r' => sql.push_str(&format!("select 1 from {relname} where ")),
            b'c' => {
                if is_update {
                    sql.push_str(&format!("update {relname} set "));
                    for k in 1..=nkeys {
                        let fnum = fnumber(c, &keynames[k - 1]).unwrap();
                        let nv = getvalue(&sp, newtuple.as_ref().unwrap(), c, fnum)?;
                        sql.push_str(&format!(
                            " {} = {} ",
                            a2[k],
                            nv.map_or("NULL".to_string(), |v| quote_literal(&v))
                        ));
                        if k < nkeys {
                            sql.push_str(", ");
                        }
                    }
                    sql.push_str(" where ");
                } else {
                    sql.push_str(&format!("delete from {relname} where "));
                }
            }
            _ => {
                sql.push_str(&format!("update {relname} set "));
                let sets: Vec<String> = a2[1..=nkeys]
                    .iter()
                    .map(|k| format!("{k} = null"))
                    .collect();
                sql.push_str(&sets.join(", "));
                sql.push_str(" where ");
            }
        }
        let quals: Vec<String> = a2[1..=nkeys]
            .iter()
            .enumerate()
            .map(|(i, k)| format!("{} = ${} ", k, i + 1))
            .collect();
        sql.push_str(&quals.join("and "));
        // SPI_prepare: errors in the query surface here
        let pp = ParseParams {
            types: RefCell::new(tys.clone()),
            variable: false,
        };
        sp.prepare(&sql, RawParseMode::Default, Some(&pp))?;
        sqls.push((relname, sql));
    }
    if let Some(nt) = &newtuple
        && isequal
    {
        return Ok(Some(nt.clone()));
    }
    for (relname, sql) in &sqls {
        let tcount = if action == b'r' { 1 } else { 0 };
        let res = run(&sp, sql, &tys, &kvals, tcount)?;
        if action != b'r' {
            // REFINT_VERBOSE is defined in the stock build
            let operation = match (action, is_update) {
                (b'c', true) => "updated",
                (b'c', false) => "deleted",
                _ => "set to null",
            };
            sp.notice(errors::report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "%s: %lu tuple(s) of %s are %s",
                &c.trigger.tgname,
                res.processed,
                *relname,
                operation
            ));
        }
        if action == b'r' && res.processed > 0 {
            return Err(error!(
                sqlstate::TRIGGERED_ACTION_EXCEPTION,
                "\"%s\": tuple is referenced in \"%s\"", &c.trigger.tgname, *relname
            ));
        }
    }
    Ok(Some(newtuple.unwrap_or(trigtuple)))
}
