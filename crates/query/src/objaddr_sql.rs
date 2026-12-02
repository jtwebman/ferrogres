//! `pg_identify_object`, `pg_identify_object_as_address` and
//! `pg_get_object_address` (src/backend/catalog/objectaddress.c), over
//! [`crate::objaddr`].

use crate::objaddr::identify;
use catalog::{CatalogSnapshot, SearchPath};
use errors::{Result, error, sqlstate};
use storage::Oid;
use types::Datum;

fn text(s: &str) -> Option<Datum> {
    Some(Datum::from_bytes(types::textin(s)))
}

fn text_array(v: &[String]) -> Option<Datum> {
    let e: Vec<Datum> = v
        .iter()
        .map(|s| Datum::from_bytes(types::textin(s)))
        .collect();
    Some(catalog::make_array(25, 1, &e, -1, b'i'))
}

/// A text[] argument's items.
fn items(d: &Option<Datum>) -> Vec<String> {
    let Some(d) = d else { return Vec::new() };
    catalog::array_elems(d.as_bytes(), -1, b'i')
        .unwrap_or_default()
        .into_iter()
        .map(|e| {
            e.map_or(String::new(), |e| {
                String::from_utf8_lossy(e.as_bytes()).into_owned()
            })
        })
        .collect()
}

/// `pg_identify_object`.
pub(crate) fn pg_identify_object(
    cat: &CatalogSnapshot,
    temp: Option<Oid>,
    a: &[Option<Datum>],
) -> Vec<Option<Datum>> {
    let (Some(c), Some(o), Some(s)) = (&a[0], &a[1], &a[2]) else {
        return vec![None; 4];
    };
    match identify(cat, temp, (c.as_oid(), o.as_oid(), s.as_i32())) {
        Some(i) => vec![
            text(&i.type_desc),
            i.schema.as_deref().and_then(text),
            i.name.as_deref().and_then(text),
            text(&i.identity),
        ],
        None => vec![None; 4],
    }
}

/// `pg_identify_object_as_address`.
pub(crate) fn pg_identify_object_as_address(
    cat: &CatalogSnapshot,
    temp: Option<Oid>,
    a: &[Option<Datum>],
) -> Vec<Option<Datum>> {
    let (Some(c), Some(o), Some(s)) = (&a[0], &a[1], &a[2]) else {
        return vec![None; 3];
    };
    match identify(cat, temp, (c.as_oid(), o.as_oid(), s.as_i32())) {
        Some(i) => vec![
            text(&i.type_desc),
            text_array(&i.names),
            text_array(&i.args),
        ],
        None => vec![None; 3],
    }
}

/// `pg_get_object_address`.
// ponytail: the object types event triggers and the common DDL need; the
// others (operators, text search, ...) are "unsupported object type".
pub(crate) fn pg_get_object_address(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    a: &[Option<Datum>],
) -> Result<Vec<Option<Datum>>> {
    use catalog::*;
    const PG_REWRITE: Oid = 2618;
    const PG_CONSTRAINT: Oid = 2606;
    let Some(t) = &a[0] else {
        return Ok(vec![None; 3]);
    };
    let ty = String::from_utf8_lossy(t.as_bytes())
        .trim_end_matches('\0')
        .to_string();
    let names = items(&a[1]);
    let args = items(&a[2]);
    let missing = |what: &str, n: &[String]| {
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "%s \"%s\" does not exist",
            what,
            n.join(".")
        )
    };
    let nr: Vec<&str> = names.iter().map(String::as_str).collect();
    let relation = |nr: &[&str]| -> Result<Oid> {
        let (schema, name) = cat.deconstruct_qualified_name(nr)?;
        cat.range_var_get_relid(sp, None, schema, name, false)
            .map(|r| r.unwrap())
    };
    let one = |what: &str, found: Option<Oid>| found.ok_or_else(|| missing(what, &names));
    let addr = |class: Oid, o: Oid, sub: i32| -> Result<Vec<Option<Datum>>> {
        Ok(vec![
            Some(Datum::from_oid(class)),
            Some(Datum::from_oid(o)),
            Some(Datum::from_i32(sub)),
        ])
    };
    let n0 = names.first().map(String::as_str).unwrap_or("");
    match ty.as_str() {
        "table" | "index" | "sequence" | "view" | "materialized view" | "foreign table"
        | "composite type" => addr(PG_CLASS_RELID, relation(&nr)?, 0),
        "table column"
        | "index column"
        | "sequence column"
        | "view column"
        | "materialized view column"
        | "foreign table column"
        | "composite type column" => {
            let Some((col, rel)) = nr.split_last() else {
                return Err(missing("column", &names));
            };
            let r = relation(rel)?;
            let att = cat
                .columns(r)
                .iter()
                .find(|c| c.attname == *col && !c.attisdropped)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "column \"%s\" of relation \"%s\" does not exist",
                        *col,
                        rel.join(".")
                    )
                })?;
            addr(PG_CLASS_RELID, r, att.attnum as i32)
        }
        "schema" => addr(
            PG_NAMESPACE_RELID,
            one("schema", cat.namespace_by_name(n0).map(|n| n.oid))?,
            0,
        ),
        "extension" => addr(
            PG_EXTENSION,
            one("extension", cat.extension_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "role" => addr(1260, one("role", cat.authid_by_name(n0).map(|e| e.oid))?, 0),
        "database" => addr(
            PG_DATABASE_RELID,
            one("database", cat.database_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "event trigger" => addr(
            PG_EVENT_TRIGGER,
            one(
                "event trigger",
                cat.event_trigger_by_name(n0).map(|e| e.oid),
            )?,
            0,
        ),
        "language" => addr(
            PG_LANGUAGE_RELID,
            one("language", cat.language_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "foreign-data wrapper" => addr(
            PG_FOREIGN_DATA_WRAPPER,
            one("foreign-data wrapper", cat.fdw_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "server" => addr(
            PG_FOREIGN_SERVER,
            one("server", cat.server_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "trigger" | "policy" | "table constraint" | "rule" => {
            let Some((name, rel)) = nr.split_last() else {
                return Err(missing(&ty, &names));
            };
            let r = relation(rel)?;
            let found = match ty.as_str() {
                "trigger" => cat
                    .rows
                    .trigger
                    .iter()
                    .find(|t| t.tgrelid == r && t.tgname == *name)
                    .map(|t| (PG_TRIGGER, t.oid)),
                "policy" => cat
                    .policies(r)
                    .into_iter()
                    .find(|p| p.polname == *name)
                    .map(|p| (PG_POLICY, p.oid)),
                "rule" => cat
                    .rows
                    .rewrite
                    .iter()
                    .find(|p| p.ev_class == r && p.rulename == *name)
                    .map(|p| (PG_REWRITE, p.oid)),
                _ => cat
                    .rows
                    .constraint
                    .iter()
                    .find(|c| c.conrelid == r && c.conname == *name)
                    .map(|c| (PG_CONSTRAINT, c.oid)),
            };
            let (c, o) = found.ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "%s \"%s\" for relation \"%s\" does not exist",
                    ty.as_str(),
                    *name,
                    rel.join(".")
                )
            })?;
            addr(c, o, 0)
        }
        "type" | "domain" => {
            let (t, _) = crate::analyze::parse_type_string(cat, sp, &names.join("."))?;
            addr(PG_TYPE_RELID, t, 0)
        }
        "function" | "procedure" | "routine" | "aggregate" => {
            let mut argtypes = Vec::new();
            for s in &args {
                argtypes.push(crate::analyze::parse_type_string(cat, sp, s)?.0);
            }
            let (schema, name) = cat.deconstruct_qualified_name(&nr)?;
            let nsps: Vec<Oid> = match schema {
                Some(s) => vec![cat.get_namespace_oid(s, false)?.unwrap()],
                None => sp.path.clone(),
            };
            let p = nsps
                .iter()
                .find_map(|&n| cat.proc_by_signature(name, &argtypes, n))
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "function %s(%s) does not exist",
                        names.join("."),
                        args.join(",")
                    )
                })?;
            addr(PG_PROC_RELID, p.oid, 0)
        }
        _ => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "unsupported object type \"%s\"",
            ty.as_str()
        )),
    }
}
