//! CREATE / DROP CONVERSION (matches src/backend/commands/conversioncmds.c
//! `CreateConversionCommand`, catalog/pg_conversion.c `ConversionCreate`);
//! RENAME, OWNER TO and SET SCHEMA go through `opcmds` (alter.c).

use crate::QueryCtx;
use crate::analyze::Cx;
use crate::opcmds::{
    check_schema_create, creation_namespace, lookup_func_name, name_list, names_of, names_ref,
    schema_missing, skip,
};
use crate::utility::UtilityResult;
use catalog::{ACL_EXECUTE, CatalogSnapshot, PG_CONVERSION};
use errors::{PgError, Result, args, error, sqlstate};
use parser::ast::{self, DropBehavior, ObjectType, Stmt};
use storage::Oid;

const PG_PROC_RELID: Oid = 1255;
const INT4OID: Oid = 23;
const BOOLOID: Oid = 16;
const CSTRINGOID: Oid = 2275;
const INTERNALOID: Oid = 2281;
const PG_SQL_ASCII: i32 = 0;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateConversion(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::Conversion,
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::CreateConversion(_) => "CREATE CONVERSION",
        _ => "DROP CONVERSION",
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            tag(stmt)
        ));
    }
    let mut notices = Vec::new();
    let catalog = match stmt {
        Stmt::CreateConversion(c) => Some(create(&cx, ctx, c)?),
        Stmt::Drop(d) => drop_objects(&cx, ctx, d, &mut notices)?,
        _ => unreachable!(),
    };
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

/// `get_conversion_oid`: a conversion by (possibly qualified) name.
pub(crate) fn lookup(cx: &Cx, names: &[String], missing_ok: bool) -> Result<Option<Oid>> {
    let (schema, name) = cx.cat.deconstruct_qualified_name(&names_ref(names))?;
    let found = match schema {
        Some(sc) => match cx.cat.lookup_explicit_namespace(cx.sp, sc, missing_ok)? {
            Some(ns) => cx.cat.conversion_by_name(name, ns).map(|c| c.oid),
            None => None,
        },
        None => cx
            .sp
            .path
            .iter()
            .find_map(|&ns| cx.cat.conversion_by_name(name, ns))
            .map(|c| c.oid),
    };
    if found.is_none() && !missing_ok {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "conversion \"%s\" does not exist",
            name_list(names)
        ));
    }
    Ok(found)
}

/// `CreateConversionCommand`.
fn create(cx: &Cx, ctx: &QueryCtx, c: &ast::CreateConversionStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let (ns, name) = creation_namespace(cx, &c.conversion_name)?;
    check_schema_create(cat, ctx, ns)?;
    let from = catalog::encoding_by_name(&c.for_encoding_name);
    if from < 0 {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "source encoding \"%s\" does not exist",
            c.for_encoding_name.as_str()
        ));
    }
    let to = catalog::encoding_by_name(&c.to_encoding_name);
    if to < 0 {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "destination encoding \"%s\" does not exist",
            c.to_encoding_name.as_str()
        ));
    }
    if from == PG_SQL_ASCII || to == PG_SQL_ASCII {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "encoding conversion to or from \"SQL_ASCII\" is not supported"
        ));
    }
    let funcargs = [INT4OID, INT4OID, CSTRINGOID, INTERNALOID, INT4OID, BOOLOID];
    let func = lookup_func_name(cx, &c.func_name, &funcargs, false)?.unwrap();
    if crate::opcmds::rettype(cat, func) != INT4OID {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "encoding conversion function %s must return type %s",
            name_list(&c.func_name),
            "integer"
        ));
    }
    if !ctx.superuser && !cat.object_aclcheck(PG_PROC_RELID, func, ctx.role, ACL_EXECUTE) {
        return Err(crate::aclchk::aclcheck_error(
            ObjectType::Function,
            &name_list(&c.func_name),
        ));
    }
    // ponytail: stock calls the function once with an empty string to check
    // it suits the encoding pair; we don't run it.
    // ConversionCreate
    if cat.conversion_by_name(&name, ns).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "conversion \"%s\" already exists",
            name.as_str()
        ));
    }
    if c.def
        && cat.rows.conversion.iter().any(|x| {
            x.connamespace == ns
                && x.conforencoding == from
                && x.contoencoding == to
                && x.condefault
        })
    {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "default conversion for %s to %s already exists",
            catalog::encoding_name(from),
            catalog::encoding_name(to)
        ));
    }
    let (_, snap) = cat.conversion_insert(ctx.xact, &name, ns, ctx.role, from, to, func, c.def)?;
    Ok(snap)
}

/// DROP CONVERSION (`RemoveObjects`).
fn drop_objects(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let mut roots = Vec::new();
    for obj in &s.objects {
        let names = names_of(obj);
        // schema errors first, as in get_object_address
        let (schema, _) = cx.cat.deconstruct_qualified_name(&names_ref(&names))?;
        let found = match schema {
            Some(sc) => match cx.cat.lookup_explicit_namespace(cx.sp, sc, s.missing_ok)? {
                Some(_) => lookup(cx, &names, s.missing_ok)?,
                None => None,
            },
            None => lookup(cx, &names, s.missing_ok)?,
        };
        match found {
            Some(id) => {
                let c = cx.cat.conversion(id).unwrap();
                if !crate::aclchk::owns(ctx, c.conowner) {
                    return Err(crate::aclchk::not_owner_error(
                        ObjectType::Conversion,
                        &name_list(&names),
                    ));
                }
                if !roots.contains(&(PG_CONVERSION, id, 0)) {
                    roots.push((PG_CONVERSION, id, 0));
                }
            }
            None => notices.push(match schema_missing(cx, &names) {
                Some(sc) => skip("schema \"%s\" does not exist, skipping", args![sc]),
                None => skip(
                    "conversion \"%s\" does not exist, skipping",
                    args![name_list(&names)],
                ),
            }),
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    crate::typecmds::perform_deletion(
        cx,
        ctx,
        &roots,
        s.behavior == DropBehavior::Cascade,
        notices,
    )
    .map(Some)
}

/// `getObjectDescription` of a conversion.
pub(crate) fn describe(cx: &Cx, obj: Oid) -> errors::Msg {
    match cx.cat.conversion(obj) {
        Some(c) => {
            let visible = cx
                .sp
                .path
                .iter()
                .find_map(|&n| cx.cat.conversion_by_name(&c.conname, n).map(|v| v.oid))
                == Some(obj);
            let q = |s: &str| guc::quote_identifier(s, false);
            let name = if visible {
                q(&c.conname)
            } else {
                let nsp = cx
                    .cat
                    .namespace(c.connamespace)
                    .map_or(String::new(), |n| n.nspname.clone());
                format!("{}.{}", q(&nsp), q(&c.conname))
            };
            errors::Msg {
                id: "conversion %s",
                args: args![name],
            }
        }
        None => errors::Msg {
            id: "conversion %u",
            args: args![obj],
        },
    }
}
