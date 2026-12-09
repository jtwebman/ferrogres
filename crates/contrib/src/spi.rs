//! contrib/spi: the trigger functions autoinc (autoinc.c), refint's
//! check_primary_key/check_foreign_key (refint.c), moddatetime
//! (moddatetime.c) and insert_username (insert_username.c). Each is its own
//! library.

use ext::old::typoid::{INT4, TEXT, TIMESTAMP, TIMESTAMPTZ};
use ext::old::util::quote_literal;
use ext::old::{
    Cx, Datum, Function, Library, Oid, PgError, Registry, Result, TriggerData, args, error,
    sqlstate,
};

pub const AUTOINC: Library = Library {
    name: "autoinc",
    register: |r: &mut Registry| r.add("autoinc", Function::Trigger(autoinc)),
};

pub const REFINT: Library = Library {
    name: "refint",
    register: |r: &mut Registry| {
        r.add("check_primary_key", Function::Trigger(check_primary_key));
        r.add("check_foreign_key", Function::Trigger(check_foreign_key));
    },
};

pub const MODDATETIME: Library = Library {
    name: "moddatetime",
    register: |r: &mut Registry| r.add("moddatetime", Function::Trigger(moddatetime)),
};

pub const INSERT_USERNAME: Library = Library {
    name: "insert_username",
    register: |r: &mut Registry| r.add("insert_username", Function::Trigger(insert_username)),
};

type Row = Vec<Option<Datum>>;

fn internal(msg: &'static str) -> PgError {
    PgError::new(
        ext::old::errors::Severity::Error,
        sqlstate::INTERNAL_ERROR,
        msg,
        vec![],
    )
}

fn quote(s: &str) -> String {
    String::from_utf8_lossy(&quote_literal(s.as_bytes())).into_owned()
}

/// `SPI_getvalue` on a row of the trigger's table.
fn text(cx: &dyn Cx, t: &TriggerData, row: &Row, i: usize) -> Result<Option<String>> {
    (row[i].as_ref())
        .map(|d| cx.type_output(t.columns[i].typid, d))
        .transpose()
}

/// The tuple the trigger manager is to use: the new row of an INSERT or
/// UPDATE, else the old one.
fn trigtuple(t: &TriggerData) -> Option<Row> {
    t.new.clone().or_else(|| t.old.clone())
}

/// `select ...` returning one value.
fn one(cx: &dyn Cx, sql: &str) -> Result<Option<Datum>> {
    let r = cx.query(sql, &[], false, 0)?;
    Ok(r.rows
        .into_iter()
        .next()
        .and_then(|r| r.into_iter().next().flatten()))
}

// ---- autoinc ----

fn autoinc(cx: &dyn Cx, t: &TriggerData) -> Result<Option<Row>> {
    if !t.for_row() {
        return Err(internal("must be fired for row"));
    }
    if !t.before() {
        return Err(internal("must be fired before event"));
    }
    if !t.insert() && !t.update() {
        return Err(internal("cannot process DELETE events"));
    }
    let mut row = trigtuple(t).ok_or_else(|| internal("no row"))?;
    let relname = t.relname;
    let args = t.args;
    if args.is_empty() || !args.len().is_multiple_of(2) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "autoinc (%s): even number gt 0 of arguments was expected", relname
        ));
    }
    for pair in args.chunks(2) {
        let Some(attnum) = t.fnumber(&pair[0]) else {
            return Err(error!(
                sqlstate::TRIGGERED_ACTION_EXCEPTION,
                "\"%s\" has no attribute \"%s\"", relname, &pair[0]
            ));
        };
        if t.columns[attnum].typid != INT4 {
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
            quote(&pair[1])
        );
        let next = || -> Result<i32> { Ok(one(cx, &sql)?.map_or(0, |d| d.as_i64() as i32)) };
        let mut v = next()?;
        if v == 0 {
            v = next()?;
        }
        row[attnum] = Some(Datum::from_i32(v));
    }
    Ok(Some(row))
}

// ---- moddatetime ----

fn moddatetime(cx: &dyn Cx, t: &TriggerData) -> Result<Option<Row>> {
    if !t.for_row() {
        return Err(internal("moddatetime: must be fired for row"));
    }
    if !t.before() {
        return Err(internal("moddatetime: must be fired before event"));
    }
    if t.insert() {
        return Err(internal("moddatetime: cannot process INSERT events"));
    }
    if !t.update() {
        return Err(internal("moddatetime: cannot process DELETE events"));
    }
    let mut row = t.new.clone().ok_or_else(|| internal("no row"))?;
    let relname = t.relname;
    if t.args.len() != 1 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "moddatetime (%s): A single argument was expected", relname
        ));
    }
    let Some(attnum) = t.fnumber(&t.args[0]) else {
        return Err(error!(
            sqlstate::TRIGGERED_ACTION_EXCEPTION,
            "\"%s\" has no attribute \"%s\"", relname, &t.args[0]
        ));
    };
    let ty = match t.columns[attnum].typid {
        TIMESTAMP => "timestamp",
        TIMESTAMPTZ => "timestamptz",
        _ => {
            return Err(error!(
                sqlstate::TRIGGERED_ACTION_EXCEPTION,
                "attribute \"%s\" of \"%s\" must be type TIMESTAMP or TIMESTAMPTZ",
                &t.args[0],
                relname
            ));
        }
    };
    row[attnum] = one(cx, &format!("select 'now'::pg_catalog.{ty}"))?;
    Ok(Some(row))
}

// ---- insert_username ----

fn insert_username(cx: &dyn Cx, t: &TriggerData) -> Result<Option<Row>> {
    if !t.for_row() {
        return Err(internal("insert_username: must be fired for row"));
    }
    if !t.before() {
        return Err(internal("insert_username: must be fired before event"));
    }
    if !t.insert() && !t.update() {
        return Err(internal("insert_username: cannot process DELETE events"));
    }
    let mut row = trigtuple(t).ok_or_else(|| internal("no row"))?;
    let relname = t.relname;
    if t.args.len() != 1 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "insert_username (%s): one argument was expected", relname
        ));
    }
    let Some(attnum) = t.fnumber(&t.args[0]) else {
        return Err(error!(
            sqlstate::TRIGGERED_ACTION_EXCEPTION,
            "\"%s\" has no attribute \"%s\"", relname, &t.args[0]
        ));
    };
    if t.columns[attnum].typid != TEXT {
        return Err(error!(
            sqlstate::TRIGGERED_ACTION_EXCEPTION,
            "attribute \"%s\" of \"%s\" must be type TEXT", &t.args[0], relname
        ));
    }
    row[attnum] = one(cx, "select current_user::pg_catalog.text")?;
    Ok(Some(row))
}

// ---- refint ----

/// Key column values (`None` if one is NULL) as query parameters.
fn key_params(
    t: &TriggerData,
    row: &Row,
    names: &[String],
) -> Result<Option<Vec<ext::old::Param>>> {
    let mut out = Vec::new();
    for n in names {
        let Some(i) = t.fnumber(n) else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "there is no attribute \"%s\" in relation \"%s\"", n, t.relname
            ));
        };
        if row[i].is_none() {
            return Ok(None);
        }
        out.push((t.columns[i].typid, row[i].clone()));
    }
    Ok(Some(out))
}

fn check_primary_key(cx: &dyn Cx, t: &TriggerData) -> Result<Option<Row>> {
    if !t.for_row() {
        return Err(internal("check_primary_key: must be fired for row"));
    }
    if !t.after() {
        return Err(internal(
            "check_primary_key: must be fired by AFTER trigger",
        ));
    }
    if t.delete() {
        return Err(internal("check_primary_key: cannot process DELETE events"));
    }
    let tuple = t.new.clone().ok_or_else(|| internal("no row"))?;
    let args = t.args;
    if args.len() % 2 != 1 {
        return Err(internal(
            "check_primary_key: odd number of arguments should be specified",
        ));
    }
    let nkeys = args.len() / 2;
    let relname = &args[nkeys];
    let Some(params) = key_params(t, &tuple, &args[..nkeys])? else {
        return Ok(Some(tuple));
    };
    let quals: Vec<String> = (1..=nkeys)
        .map(|i| format!("{} = ${} ", args[i + nkeys], i))
        .collect();
    let sql = format!("select 1 from {} where {}", relname, quals.join("and "));
    let r = cx.query(&sql, &params, false, 1)?;
    if r.processed == 0 {
        return Err(error!(
            sqlstate::TRIGGERED_ACTION_EXCEPTION,
            "tuple references non-existent key"
        )
        .detail(
            "Trigger \"%s\" found tuple referencing non-existent key in \"%s\".",
            args![t.name, relname],
        ));
    }
    Ok(Some(tuple))
}

fn check_foreign_key(cx: &dyn Cx, t: &TriggerData) -> Result<Option<Row>> {
    if !t.for_row() {
        return Err(internal("check_foreign_key: must be fired for row"));
    }
    if t.insert() {
        return Err(internal("check_foreign_key: cannot process INSERT events"));
    }
    if !t.after() {
        return Err(internal(
            "check_foreign_key: must be fired by AFTER trigger",
        ));
    }
    let trigtuple = t.old.clone().ok_or_else(|| internal("no row"))?;
    let newtuple = if t.update() { t.new.clone() } else { None };
    let is_update = newtuple.is_some();
    let args = t.args;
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
    // key values from the old row; stop if one is NULL, noting changes
    let mut params = Vec::new();
    let mut isequal = true;
    for n in keynames {
        let Some(i) = t.fnumber(n) else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "there is no attribute \"%s\" in relation \"%s\"", n, t.relname
            ));
        };
        if trigtuple[i].is_none() {
            return Ok(Some(newtuple.unwrap_or(trigtuple)));
        }
        if let Some(nt) = &newtuple {
            let oldval = text(cx, t, &trigtuple, i)?;
            let newval = text(cx, t, nt, i)?;
            if newval.is_none() || newval != oldval {
                isequal = false;
            }
        }
        params.push((t.columns[i].typid, trigtuple[i].clone()));
    }
    let types: Vec<Oid> = params.iter().map(|p| p.0).collect();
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
                        let fnum = t.fnumber(&keynames[k - 1]).unwrap();
                        let nv = text(cx, t, newtuple.as_ref().unwrap(), fnum)?;
                        sql.push_str(&format!(
                            " {} = {} ",
                            a2[k],
                            nv.map_or("NULL".to_string(), |v| quote(&v))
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
        cx.check_query(&sql, &types)?;
        sqls.push((relname, sql));
    }
    if let Some(nt) = &newtuple
        && isequal
    {
        return Ok(Some(nt.clone()));
    }
    for (relname, sql) in &sqls {
        let tcount = if action == b'r' { 1 } else { 0 };
        let res = cx.query(sql, &params, false, tcount)?;
        if action != b'r' {
            // REFINT_VERBOSE is defined in the stock build
            let operation = match (action, is_update) {
                (b'c', true) => "updated",
                (b'c', false) => "deleted",
                _ => "set to null",
            };
            cx.notice(ext::old::errors::report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "%s: %lu tuple(s) of %s are %s",
                t.name,
                res.processed,
                *relname,
                operation
            ));
        }
        if action == b'r' && res.processed > 0 {
            return Err(error!(
                sqlstate::TRIGGERED_ACTION_EXCEPTION,
                "\"%s\": tuple is referenced in \"%s\"", t.name, *relname
            ));
        }
    }
    Ok(Some(newtuple.unwrap_or(trigtuple)))
}
