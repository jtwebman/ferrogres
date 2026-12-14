//! Foreign-data wrappers, foreign servers and user mappings
//! (src/backend/commands/foreigncmds.c, src/backend/foreign/foreign.c):
//! CREATE/ALTER/DROP FOREIGN DATA WRAPPER, SERVER, USER MAPPING, the
//! renames and owner changes, IMPORT FOREIGN SCHEMA (no wrapper has a
//! working handler, so it only gets as far as upstream's checks), and the
//! option handling the foreign table commands share
//! ([`transform_generic_options`]). Rows are written by
//! `catalog::foreign`.

use crate::QueryCtx;
use crate::analyze::{Cx, not_supported};
use crate::utility::UtilityResult;
use catalog::{
    ACL_CREATE, ACL_USAGE, CatalogSnapshot, FdwAlter, ObjAddr, PG_FDW_RELID,
    PG_FOREIGN_DATA_WRAPPER, PG_FOREIGN_SERVER, PG_FOREIGN_SERVER_RELID, PG_NAMESPACE_RELID,
    PG_USER_MAPPING,
};
use errors::{Arg, Msg, PgError, Result, args, error, report, sqlstate};
use parser::ast::{
    self, DefElem, DefElemAction, DropBehavior, Node, ObjectType, RoleSpec, RoleSpecType, Stmt,
};
use std::sync::Arc;
use storage::Oid;

const TEXTARRAY: Oid = 1009;
const OID: Oid = 26;
const INTERNAL: Oid = 2281;
const TEXT: Oid = 25;
const FDW_HANDLER: Oid = 3115;

/// Whether [`run`] handles `stmt`.
pub fn handles(stmt: &Stmt) -> bool {
    let fdw_or_server = |t: ObjectType| matches!(t, ObjectType::Fdw | ObjectType::ForeignServer);
    match stmt {
        Stmt::CreateFdw(_)
        | Stmt::AlterFdw(_)
        | Stmt::CreateForeignServer(_)
        | Stmt::AlterForeignServer(_)
        | Stmt::CreateUserMapping(_)
        | Stmt::AlterUserMapping(_)
        | Stmt::DropUserMapping(_)
        | Stmt::ImportForeignSchema(_) => true,
        Stmt::Drop(d) => fdw_or_server(d.remove_type),
        Stmt::Rename(r) => fdw_or_server(r.rename_type),
        Stmt::AlterOwner(a) => fdw_or_server(a.object_type),
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    let by_type = |t: ObjectType, verb: &'static str| match (t, verb) {
        (ObjectType::Fdw, "DROP") => "DROP FOREIGN DATA WRAPPER",
        (ObjectType::Fdw, _) => "ALTER FOREIGN DATA WRAPPER",
        (_, "DROP") => "DROP SERVER",
        _ => "ALTER SERVER",
    };
    match stmt {
        Stmt::CreateFdw(_) => "CREATE FOREIGN DATA WRAPPER",
        Stmt::AlterFdw(_) => "ALTER FOREIGN DATA WRAPPER",
        Stmt::CreateForeignServer(_) => "CREATE SERVER",
        Stmt::AlterForeignServer(_) => "ALTER SERVER",
        Stmt::CreateUserMapping(_) => "CREATE USER MAPPING",
        Stmt::AlterUserMapping(_) => "ALTER USER MAPPING",
        Stmt::DropUserMapping(_) => "DROP USER MAPPING",
        Stmt::ImportForeignSchema(_) => "IMPORT FOREIGN SCHEMA",
        Stmt::Drop(d) => by_type(d.remove_type, "DROP"),
        Stmt::Rename(r) => by_type(r.rename_type, "ALTER"),
        Stmt::AlterOwner(a) => by_type(a.object_type, "ALTER"),
        _ => unreachable!(),
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let tag = tag(stmt);
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", tag
        ));
    }
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut notices = Vec::new();
    let catalog = match stmt {
        Stmt::CreateFdw(s) => Some(create_fdw(&cx, ctx, s)?),
        Stmt::AlterFdw(s) => Some(alter_fdw(&cx, ctx, s)?),
        Stmt::CreateForeignServer(s) => create_server(&cx, ctx, s, &mut notices)?,
        Stmt::AlterForeignServer(s) => Some(alter_server(&cx, ctx, s)?),
        Stmt::CreateUserMapping(s) => create_user_mapping(&cx, ctx, s, &mut notices)?,
        Stmt::AlterUserMapping(s) => Some(alter_user_mapping(&cx, ctx, s)?),
        Stmt::DropUserMapping(s) => drop_user_mapping(&cx, ctx, s, &mut notices)?,
        Stmt::ImportForeignSchema(s) => import_foreign_schema(&cx, ctx, s, &mut notices)?,
        Stmt::Drop(d) => drop_objects(&cx, ctx, d, &mut notices)?,
        Stmt::Rename(r) => Some(rename(&cx, ctx, r)?),
        Stmt::AlterOwner(a) => alter_owner(&cx, ctx, a)?,
        _ => unreachable!(),
    };
    ctx.xact.command_counter_increment()?;
    notices.extend(cx.warnings.take());
    Ok(UtilityResult {
        tag: tag.into(),
        catalog,
        notices,
        rows: None,
    })
}

fn notice(msg: &'static str, args: Vec<Arg>) -> PgError {
    PgError::new(
        errors::Severity::Notice,
        sqlstate::SUCCESSFUL_COMPLETION,
        msg,
        args,
    )
}

fn warning(msg: &'static str) -> PgError {
    PgError::new(errors::Severity::Warning, sqlstate::WARNING, msg, vec![])
}

// --- options -----------------------------------------------------------------

/// `untransformRelOptions`: `name=value` items to `(name, value)`.
fn untransform(opts: &[String]) -> Vec<(String, Option<String>)> {
    opts.iter()
        .map(|s| match s.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (s.clone(), None),
        })
        .collect()
}

/// `defGetString` of a generic option's value.
pub(crate) fn def_string(d: &DefElem) -> String {
    match &d.arg {
        Some(Node::String(s)) => s.clone(),
        Some(Node::Integer(i)) => i.to_string(),
        Some(Node::Boolean(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, &cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The "invalid option" error of a validator, with the hint of the
/// closest of the `valid` options (initClosestMatch(.., 4),
/// updateClosestMatch, getClosestMatch).
pub(crate) fn invalid_option(code: errors::SqlState, name: &str, valid: &[&str]) -> PgError {
    let mut best: Option<(usize, &str)> = None;
    for &cand in valid {
        if name.is_empty() || name.len() > 255 {
            continue;
        }
        let d = levenshtein(name, cand);
        if d <= 4 && d <= name.len() / 2 && best.is_none_or(|b| d < b.0) {
            best = Some((d, cand));
        }
    }
    let e = error!(code, "invalid option \"%s\"", name);
    match (valid.is_empty(), best) {
        (false, Some((_, m))) => e.hint("Perhaps you meant the option \"%s\".", args![m]),
        (false, None) => e,
        (true, _) => e.hint("There are no valid options in this context.", vec![]),
    }
}

/// `postgresql_fdw_validator`: `catalog` is the class the options are for.
/// (matches src/backend/foreign/foreign.c)
pub(crate) fn postgresql_fdw_validator(options: &[String], catalog: Oid) -> Result<()> {
    // libpq_conninfo_options
    const OPTIONS: &[(&str, Oid)] = &[
        ("authtype", PG_FOREIGN_SERVER),
        ("service", PG_FOREIGN_SERVER),
        ("user", PG_USER_MAPPING),
        ("password", PG_USER_MAPPING),
        ("connect_timeout", PG_FOREIGN_SERVER),
        ("dbname", PG_FOREIGN_SERVER),
        ("host", PG_FOREIGN_SERVER),
        ("hostaddr", PG_FOREIGN_SERVER),
        ("port", PG_FOREIGN_SERVER),
        ("tty", PG_FOREIGN_SERVER),
        ("options", PG_FOREIGN_SERVER),
        ("requiressl", PG_FOREIGN_SERVER),
        ("sslmode", PG_FOREIGN_SERVER),
        ("gsslib", PG_FOREIGN_SERVER),
        ("gssdelegation", PG_FOREIGN_SERVER),
    ];
    for (name, _) in untransform(options) {
        if OPTIONS.iter().any(|&(n, c)| c == catalog && n == name) {
            continue;
        }
        let valid: Vec<&str> = (OPTIONS.iter().filter(|o| o.1 == catalog))
            .map(|o| o.0)
            .collect();
        return Err(invalid_option(sqlstate::SYNTAX_ERROR, &name, &valid));
    }
    Ok(())
}

/// Call a validator function (`OidFunctionCall2(fdwvalidator, options, catalog)`).
fn call_validator(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    validator: Oid,
    options: &[String],
    class: Oid,
) -> Result<()> {
    let Some(p) = cat.proc(validator) else {
        return Ok(());
    };
    if p.prosrc == "postgresql_fdw_validator" {
        return postgresql_fdw_validator(options, class);
    }
    if p.prolang == catalog::C_LANGUAGE_ID
        && let Some(ext::Function::WithCx(f)) =
            crate::funccmds::ext_function(cat, p.probin.as_deref().unwrap_or_default(), &p.prosrc)
    {
        // a validator on the extension API: (text[], oid)
        let items = (options.iter())
            .map(|o| Some(ext::Datum::from_bytes(o.as_bytes())))
            .collect();
        let arr = ext::array::Array::from_items(ext::typoid::TEXT, items);
        let args = [
            Some(arr.encode(&ext::array::TEXT)),
            Some(ext::Datum::from_oid(class)),
        ];
        let spi = crate::spi::Spi::from_ctx(ctx);
        let io = spi.io(cat);
        let ecx = crate::funccmds::ExtCx::statement(ctx, &io, validator);
        return ext::host::host_result(f(&ecx, &args)).map(|_| ());
    }
    // ponytail: only the built-in validator can run; others are not called
    // (C and PL validators need the fmgr, which DDL has no access to).
    Ok(())
}

/// `transformGenericOptions`: apply `options` (ADD/SET/DROP) to `old`
/// (`None` or empty if there are none), validate the result with
/// `validator` and return the new `name=value` items.
pub(crate) fn transform_generic_options(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    class: Oid,
    old: Option<&[String]>,
    options: &[DefElem],
    validator: Oid,
) -> Result<Vec<String>> {
    let mut result = untransform(old.unwrap_or_default());
    for od in options {
        let pos = result.iter().position(|(n, _)| *n == od.defname);
        match (od.defaction, pos) {
            (DefElemAction::Drop, None) | (DefElemAction::Set, None) => {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "option \"%s\" not found",
                    od.defname.as_str()
                ));
            }
            (DefElemAction::Drop, Some(i)) => {
                result.remove(i);
            }
            (DefElemAction::Set, Some(i)) => result[i] = (od.defname.clone(), Some(def_string(od))),
            (_, Some(_)) => {
                return Err(error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "option \"%s\" provided more than once",
                    od.defname.as_str()
                ));
            }
            (_, None) => result.push((od.defname.clone(), Some(def_string(od)))),
        }
    }
    let mut items = Vec::new();
    for (n, v) in &result {
        // optionListToArray
        if n.contains('=') {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid option name \"%s\": must not contain \"=\"",
                n.as_str()
            ));
        }
        items.push(format!("{n}={}", v.as_deref().unwrap_or("")));
    }
    if validator != 0 {
        call_validator(ctx, cat, validator, &items, class)?;
    }
    Ok(items)
}

// --- name lookups ------------------------------------------------------------

fn fdw_missing(name: &str) -> PgError {
    error!(
        sqlstate::UNDEFINED_OBJECT,
        "foreign-data wrapper \"%s\" does not exist", name
    )
}

fn server_missing(name: &str) -> PgError {
    error!(
        sqlstate::UNDEFINED_OBJECT,
        "server \"%s\" does not exist", name
    )
}

fn node_name(n: &Option<Node>) -> &str {
    match n {
        Some(Node::String(s)) => s,
        _ => "",
    }
}

fn names_of(n: &Option<Node>) -> Vec<String> {
    match n {
        Some(Node::List(l)) => l
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `MappingUserName`.
pub(crate) fn mapping_user_name(cat: &CatalogSnapshot, user: Oid) -> String {
    if user == 0 {
        "public".into()
    } else {
        cat.role_name(user)
    }
}

/// `get_rolespec_oid` (0 for PUBLIC, which the user mapping commands take).
fn mapping_user(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    r: &RoleSpec,
    missing_ok: bool,
) -> Result<Oid> {
    if r.roletype == RoleSpecType::Public {
        return Ok(0);
    }
    if missing_ok
        && r.roletype == RoleSpecType::CString
        && cat
            .authid_by_name(r.rolename.as_deref().unwrap_or_default())
            .is_none()
    {
        return Ok(u32::MAX);
    }
    crate::tablecmds::role_oid(cat, ctx, r)
}

/// `object_aclcheck(ForeignServerRelationId, ...)` of USAGE.
fn server_usage(ctx: &QueryCtx, server: Oid, role: Oid) -> bool {
    ctx.superuser
        || ctx
            .catalog
            .object_aclcheck(PG_FOREIGN_SERVER_RELID, server, role, ACL_USAGE)
}

fn fdw_usage(ctx: &QueryCtx, fdw: Oid, role: Oid) -> bool {
    ctx.superuser
        || ctx
            .catalog
            .object_aclcheck(PG_FDW_RELID, fdw, role, ACL_USAGE)
}

pub(crate) fn check_can_set_role(ctx: &QueryCtx, role: Oid) -> Result<()> {
    if ctx.superuser || ctx.catalog.member_can_set_role(ctx.role, role) {
        return Ok(());
    }
    Err(error!(
        sqlstate::INSUFFICIENT_PRIVILEGE,
        "must be able to SET ROLE \"%s\"",
        ctx.catalog.role_name(role)
    ))
}

// --- foreign-data wrappers -----------------------------------------------------

/// The function options of CREATE/ALTER FDW, each `Some(oid)` (0 for NO ...)
/// if given.
#[derive(Default)]
struct FuncOptions {
    handler: Option<Oid>,
    validator: Option<Oid>,
    connection: Option<Oid>,
}

/// `parse_func_options`.
fn parse_func_options(cx: &Cx, opts: &[DefElem]) -> Result<FuncOptions> {
    let mut r = FuncOptions::default();
    let conflict = |d: &DefElem| {
        cx.pos(
            error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
            d.location,
        )
    };
    for d in opts {
        let names = names_of(&d.arg);
        let has = d.arg.is_some();
        match d.defname.as_str() {
            "handler" => {
                if r.handler.is_some() {
                    return Err(conflict(d));
                }
                r.handler = Some(if has {
                    let f = crate::opcmds::lookup_func_name(cx, &names, &[], false)?.unwrap();
                    if crate::opcmds::rettype(cx.cat, f) != FDW_HANDLER {
                        return Err(error!(
                            sqlstate::WRONG_OBJECT_TYPE,
                            "function %s must return type %s",
                            names.join("."),
                            "fdw_handler"
                        ));
                    }
                    f
                } else {
                    0
                });
            }
            "validator" => {
                if r.validator.is_some() {
                    return Err(conflict(d));
                }
                r.validator = Some(if has {
                    crate::opcmds::lookup_func_name(cx, &names, &[TEXTARRAY, OID], false)?.unwrap()
                } else {
                    0
                });
            }
            "connection" => {
                if r.connection.is_some() {
                    return Err(conflict(d));
                }
                r.connection = Some(if has {
                    let f =
                        crate::opcmds::lookup_func_name(cx, &names, &[OID, OID, INTERNAL], false)?
                            .unwrap();
                    if crate::opcmds::rettype(cx.cat, f) != TEXT {
                        return Err(error!(
                            sqlstate::WRONG_OBJECT_TYPE,
                            "function %s must return type %s",
                            names.join("."),
                            "text"
                        ));
                    }
                    f
                } else {
                    0
                });
            }
            other => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "option \"%s\" not recognized", other
                ));
            }
        }
    }
    Ok(r)
}

fn create_fdw(cx: &Cx, ctx: &QueryCtx, s: &ast::CreateFdwStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to create foreign-data wrapper \"%s\"",
            s.fdwname.as_str()
        )
        .hint(
            "Must be superuser to create a foreign-data wrapper.",
            vec![],
        ));
    }
    if cat.fdw_by_name(&s.fdwname).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "foreign-data wrapper \"%s\" already exists",
            s.fdwname.as_str()
        ));
    }
    let f = parse_func_options(cx, &s.func_options)?;
    let validator = f.validator.unwrap_or(0);
    let options = transform_generic_options(
        ctx,
        cat,
        PG_FOREIGN_DATA_WRAPPER,
        None,
        &s.options,
        validator,
    )?;
    let funcs = [f.handler.unwrap_or(0), validator, f.connection.unwrap_or(0)];
    Ok(cat
        .fdw_insert(ctx.xact, &s.fdwname, ctx.role, funcs, &options)?
        .1)
}

fn alter_fdw(cx: &Cx, ctx: &QueryCtx, s: &ast::AlterFdwStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to alter foreign-data wrapper \"%s\"",
            s.fdwname.as_str()
        )
        .hint("Must be superuser to alter a foreign-data wrapper.", vec![]));
    }
    let Some(fdw) = cat.fdw_by_name(&s.fdwname) else {
        return Err(fdw_missing(&s.fdwname));
    };
    let f = parse_func_options(cx, &s.func_options)?;
    let mut alter = FdwAlter {
        handler: f.handler,
        validator: f.validator,
        connection: f.connection,
        options: None,
    };
    let mut warnings = Vec::new();
    if f.handler.is_some() {
        warnings.push(warning(
            "changing the foreign-data wrapper handler can change behavior of existing foreign tables",
        ));
    }
    if let Some(v) = f.validator
        && v != 0
    {
        warnings.push(warning(
            "changing the foreign-data wrapper validator can cause the options for dependent objects to become invalid",
        ));
    }
    if let Some(c) = f.connection
        && fdw.fdwconnection != 0
    {
        warnings.push(if c != 0 {
            warning(
                "changing the foreign-data wrapper connection function can cause the options for dependent objects to become invalid",
            )
        } else {
            warning(
                "removing the foreign-data wrapper connection function will cause dependent subscriptions to fail",
            )
        });
    }
    if !s.options.is_empty() {
        let validator = f.validator.unwrap_or(fdw.fdwvalidator);
        alter.options = Some(transform_generic_options(
            ctx,
            cat,
            PG_FOREIGN_DATA_WRAPPER,
            fdw.fdwoptions.as_deref(),
            &s.options,
            validator,
        )?);
    }
    cx.warnings.borrow_mut().extend(warnings);
    cat.fdw_alter(ctx.xact, fdw.oid, &alter)
}

// --- servers -----------------------------------------------------------------

fn create_server(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreateForeignServerStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    if let Some(sv) = cat.server_by_name(&s.servername) {
        if s.if_not_exists {
            crate::extension::check_membership_in_current_extension(cx, ctx, (1417, sv.oid, 0))?;
            notices.push(PgError::new(
                errors::Severity::Notice,
                sqlstate::DUPLICATE_OBJECT,
                "server \"%s\" already exists, skipping",
                args![s.servername.as_str()],
            ));
            return Ok(None);
        }
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "server \"%s\" already exists",
            s.servername.as_str()
        ));
    }
    let Some(fdw) = cat.fdw_by_name(&s.fdwname) else {
        return Err(fdw_missing(&s.fdwname));
    };
    if !fdw_usage(ctx, fdw.oid, ctx.role) {
        return Err(crate::aclchk::aclcheck_error(ObjectType::Fdw, &fdw.fdwname));
    }
    let options = transform_generic_options(
        ctx,
        cat,
        PG_FOREIGN_SERVER,
        None,
        &s.options,
        fdw.fdwvalidator,
    )?;
    Ok(Some(
        cat.server_insert(
            ctx.xact,
            &s.servername,
            ctx.role,
            fdw.oid,
            s.servertype.as_deref(),
            s.version.as_deref(),
            &options,
        )?
        .1,
    ))
}

fn alter_server(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::AlterForeignServerStmt,
) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let Some(srv) = cat.server_by_name(&s.servername) else {
        return Err(server_missing(&s.servername));
    };
    if !crate::aclchk::owns(ctx, srv.srvowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::ForeignServer,
            &s.servername,
        ));
    }
    let options = if s.options.is_empty() {
        None
    } else {
        let fdw = cat.fdw_by_oid(srv.srvfdw).expect("server's wrapper");
        Some(transform_generic_options(
            ctx,
            cat,
            PG_FOREIGN_SERVER,
            srv.srvoptions.as_deref(),
            &s.options,
            fdw.fdwvalidator,
        )?)
    };
    let version = s.has_version.then_some(s.version.as_deref());
    cat.server_alter(ctx.xact, srv.oid, version, options.as_deref())
}

// --- user mappings -------------------------------------------------------------

/// `user_mapping_ddl_aclcheck`.
fn user_mapping_aclcheck(ctx: &QueryCtx, umuser: Oid, srv: Oid, servername: &str) -> Result<()> {
    let owner = ctx.catalog.server_by_oid(srv).map_or(0, |s| s.srvowner);
    if crate::aclchk::owns(ctx, owner) {
        return Ok(());
    }
    if umuser == ctx.role {
        if !server_usage(ctx, srv, ctx.role) {
            return Err(crate::aclchk::aclcheck_error(
                ObjectType::ForeignServer,
                servername,
            ));
        }
        return Ok(());
    }
    Err(crate::aclchk::not_owner_error(
        ObjectType::ForeignServer,
        servername,
    ))
}

fn create_user_mapping(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreateUserMappingStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let user = mapping_user(cat, ctx, &s.user, false)?;
    let Some(srv) = cat.server_by_name(&s.servername) else {
        return Err(server_missing(&s.servername));
    };
    user_mapping_aclcheck(ctx, user, srv.oid, &s.servername)?;
    if cat.user_mapping(user, srv.oid).is_some() {
        if s.if_not_exists {
            notices.push(PgError::new(
                errors::Severity::Notice,
                sqlstate::DUPLICATE_OBJECT,
                "user mapping for \"%s\" already exists for server \"%s\", skipping",
                args![mapping_user_name(cat, user), s.servername.as_str()],
            ));
            return Ok(None);
        }
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "user mapping for \"%s\" already exists for server \"%s\"",
            mapping_user_name(cat, user),
            s.servername.as_str()
        ));
    }
    let fdw = cat.fdw_by_oid(srv.srvfdw).expect("server's wrapper");
    let options = transform_generic_options(
        ctx,
        cat,
        PG_USER_MAPPING,
        None,
        &s.options,
        fdw.fdwvalidator,
    )?;
    Ok(Some(
        cat.user_mapping_insert(ctx.xact, user, srv.oid, &options)?
            .1,
    ))
}

fn alter_user_mapping(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::AlterUserMappingStmt,
) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let user = mapping_user(cat, ctx, &s.user, false)?;
    let Some(srv) = cat.server_by_name(&s.servername) else {
        return Err(server_missing(&s.servername));
    };
    let Some(um) = cat.user_mapping(user, srv.oid) else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "user mapping for \"%s\" does not exist for server \"%s\"",
            mapping_user_name(cat, user),
            s.servername.as_str()
        ));
    };
    user_mapping_aclcheck(ctx, user, srv.oid, &s.servername)?;
    let fdw = cat.fdw_by_oid(srv.srvfdw).expect("server's wrapper");
    let options = transform_generic_options(
        ctx,
        cat,
        PG_USER_MAPPING,
        um.umoptions.as_deref(),
        &s.options,
        fdw.fdwvalidator,
    )?;
    cat.user_mapping_alter(ctx.xact, um.oid, &options)
}

fn drop_user_mapping(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::DropUserMappingStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let user = mapping_user(cat, ctx, &s.user, s.missing_ok)?;
    if user == u32::MAX {
        notices.push(notice(
            "role \"%s\" does not exist, skipping",
            args![s.user.rolename.clone().unwrap_or_default()],
        ));
        return Ok(None);
    }
    let Some(srv) = cat.server_by_name(&s.servername) else {
        if !s.missing_ok {
            return Err(server_missing(&s.servername));
        }
        notices.push(notice(
            "server \"%s\" does not exist, skipping",
            args![s.servername.as_str()],
        ));
        return Ok(None);
    };
    let Some(um) = cat.user_mapping(user, srv.oid) else {
        if !s.missing_ok {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "user mapping for \"%s\" does not exist for server \"%s\"",
                mapping_user_name(cat, user),
                s.servername.as_str()
            ));
        }
        notices.push(notice(
            "user mapping for \"%s\" does not exist for server \"%s\", skipping",
            args![mapping_user_name(cat, user), s.servername.as_str()],
        ));
        return Ok(None);
    };
    user_mapping_aclcheck(ctx, user, srv.oid, &srv.srvname)?;
    let roots = [(PG_USER_MAPPING, um.oid, 0)];
    crate::typecmds::perform_deletion(cx, ctx, &roots, true, &mut Vec::new()).map(Some)
}

// --- DROP, RENAME, OWNER -----------------------------------------------------------

fn drop_objects(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let is_fdw = d.remove_type == ObjectType::Fdw;
    let mut roots: Vec<ObjAddr> = Vec::new();
    for o in &d.objects {
        let Node::String(name) = o else {
            return Err(not_supported("this DROP target"));
        };
        let (addr, owner) = if is_fdw {
            match cat.fdw_by_name(name) {
                Some(f) => ((PG_FOREIGN_DATA_WRAPPER, f.oid, 0), f.fdwowner),
                None => {
                    if !d.missing_ok {
                        return Err(fdw_missing(name));
                    }
                    notices.push(notice(
                        "foreign-data wrapper \"%s\" does not exist, skipping",
                        args![name.as_str()],
                    ));
                    continue;
                }
            }
        } else {
            match cat.server_by_name(name) {
                Some(f) => ((PG_FOREIGN_SERVER, f.oid, 0), f.srvowner),
                None => {
                    if !d.missing_ok {
                        return Err(server_missing(name));
                    }
                    notices.push(notice(
                        "server \"%s\" does not exist, skipping",
                        args![name.as_str()],
                    ));
                    continue;
                }
            }
        };
        if !crate::aclchk::owns(ctx, owner) {
            return Err(crate::aclchk::not_owner_error(d.remove_type, name));
        }
        if !roots.contains(&addr) {
            roots.push(addr);
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    let cascade = d.behavior == DropBehavior::Cascade;
    crate::typecmds::perform_deletion(cx, ctx, &roots, cascade, notices).map(Some)
}

fn rename(cx: &Cx, ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let name = node_name(&r.object);
    if r.rename_type == ObjectType::Fdw {
        let Some(f) = cat.fdw_by_name(name) else {
            return Err(fdw_missing(name));
        };
        if !crate::aclchk::owns(ctx, f.fdwowner) {
            return Err(crate::aclchk::not_owner_error(ObjectType::Fdw, name));
        }
        if cat.fdw_by_name(&r.newname).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "foreign-data wrapper \"%s\" already exists",
                r.newname.as_str()
            ));
        }
        cat.fdw_rename(ctx.xact, f.oid, &r.newname)
    } else {
        let Some(f) = cat.server_by_name(name) else {
            return Err(server_missing(name));
        };
        if !crate::aclchk::owns(ctx, f.srvowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::ForeignServer,
                name,
            ));
        }
        if cat.server_by_name(&r.newname).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "server \"%s\" already exists",
                r.newname.as_str()
            ));
        }
        cat.server_rename(ctx.xact, f.oid, &r.newname)
    }
}

fn alter_owner(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterOwnerStmt,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let name = node_name(&a.object);
    let new_owner = crate::tablecmds::role_oid(cat, ctx, &a.newowner)?;
    if a.object_type == ObjectType::Fdw {
        let Some(f) = cat.fdw_by_name(name) else {
            return Err(fdw_missing(name));
        };
        // AlterForeignDataWrapperOwner_internal
        if !ctx.superuser {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to change owner of foreign-data wrapper \"%s\"", name
            )
            .hint(
                "Must be superuser to change owner of a foreign-data wrapper.",
                vec![],
            ));
        }
        if !cat.is_superuser(new_owner) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to change owner of foreign-data wrapper \"%s\"", name
            )
            .hint(
                "The owner of a foreign-data wrapper must be a superuser.",
                vec![],
            ));
        }
        if f.fdwowner == new_owner {
            return Ok(None);
        }
        Ok(Some(cat.foreign_set_owner(
            ctx.xact,
            PG_FOREIGN_DATA_WRAPPER,
            f.oid,
            new_owner,
        )?))
    } else {
        let Some(f) = cat.server_by_name(name) else {
            return Err(server_missing(name));
        };
        if f.srvowner == new_owner {
            return Ok(None);
        }
        if !ctx.superuser {
            if !cat.has_privs_of_role(ctx.role, f.srvowner) {
                return Err(crate::aclchk::not_owner_error(
                    ObjectType::ForeignServer,
                    name,
                ));
            }
            check_can_set_role(ctx, new_owner)?;
            if !cat.object_aclcheck(PG_FDW_RELID, f.srvfdw, new_owner, ACL_USAGE) {
                let fdw = cat.fdw_by_oid(f.srvfdw).map_or("", |f| f.fdwname.as_str());
                return Err(crate::aclchk::aclcheck_error(ObjectType::Fdw, fdw));
            }
        }
        Ok(Some(cat.foreign_set_owner(
            ctx.xact,
            PG_FOREIGN_SERVER,
            f.oid,
            new_owner,
        )?))
    }
}

// --- foreign tables -------------------------------------------------------------

/// `transformColumnDefinition` and `transformTableConstraint` for a foreign
/// table: no key or foreign key constraints.
pub(crate) fn check_foreign_table_elts(cx: &Cx, stmt: &ast::CreateStmt) -> Result<()> {
    use ast::{ConstrType, TableElt};
    let bad = |c: &ast::Constraint| -> Option<PgError> {
        let what = match c.contype {
            ConstrType::Primary => "primary key",
            ConstrType::Unique => "unique",
            ConstrType::Exclusion => "exclusion",
            ConstrType::Foreign => "foreign key",
            _ => return None,
        };
        let e = error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "%s constraints are not supported on foreign tables", what
        );
        Some(cx.pos(e, c.location))
    };
    for elt in &stmt.table_elts {
        match elt {
            TableElt::ColumnDef(c) => {
                for k in &c.constraints {
                    if k.contype != ConstrType::Exclusion
                        && let Some(e) = bad(k)
                    {
                        return Err(e);
                    }
                }
            }
            TableElt::Constraint(k) => {
                if let Some(e) = bad(k) {
                    return Err(e);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// `CreateForeignTable` after `DefineRelation`, then the per-column
/// `ALTER FOREIGN TABLE ... ALTER COLUMN ... OPTIONS` that
/// `transformColumnDefinition` queued.
pub(crate) fn create_foreign_table(
    cx: &Cx,
    ctx: &QueryCtx,
    snap: CatalogSnapshot,
    relid: Oid,
    ft: &ast::CreateForeignTableStmt,
) -> Result<CatalogSnapshot> {
    let Some(srv) = snap.server_by_name(&ft.servername) else {
        return Err(server_missing(&ft.servername));
    };
    if !server_usage(ctx, srv.oid, ctx.role) {
        return Err(crate::aclchk::aclcheck_error(
            ObjectType::ForeignServer,
            &srv.srvname,
        ));
    }
    let fdw = snap.fdw_by_oid(srv.srvfdw).expect("server's wrapper");
    let options = transform_generic_options(
        ctx,
        &snap,
        catalog::PG_FOREIGN_TABLE,
        None,
        &ft.options,
        fdw.fdwvalidator,
    )?;
    let mut snap = snap.foreign_table_insert(ctx.xact, relid, srv.oid, &options)?;
    for elt in &ft.base.table_elts {
        if let ast::TableElt::ColumnDef(c) = elt
            && !c.fdwoptions.is_empty()
        {
            ctx.xact.command_counter_increment()?;
            alter_column_fdw_options(&snap, ctx, relid, &c.colname, &c.fdwoptions)?;
            snap = CatalogSnapshot::new(snap.db, snap.rows.clone());
        }
    }
    let _ = cx;
    Ok(snap)
}

/// `ATExecGenericOptions`: ALTER FOREIGN TABLE ... OPTIONS.
pub(crate) fn alter_foreign_table_options(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    relid: Oid,
    defs: &[DefElem],
) -> Result<CatalogSnapshot> {
    let relname = cat.rel(relid).map_or("", |r| r.relname.as_str());
    let Some(ft) = cat.foreign_table(relid) else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "foreign table \"%s\" does not exist", relname
        ));
    };
    let srv = cat.server_by_oid(ft.ftserver).expect("table's server");
    let fdw = cat.fdw_by_oid(srv.srvfdw).expect("server's wrapper");
    let options = transform_generic_options(
        ctx,
        cat,
        catalog::PG_FOREIGN_TABLE,
        ft.ftoptions.as_deref(),
        defs,
        fdw.fdwvalidator,
    )?;
    cat.foreign_table_set_options(ctx.xact, relid, &options)
}

/// `ATExecAlterColumnGenericOptions`: the column's `attfdwoptions`.
pub(crate) fn alter_column_fdw_options(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    relid: Oid,
    col: &str,
    defs: &[DefElem],
) -> Result<CatalogSnapshot> {
    let relname = cat.rel(relid).map_or("", |r| r.relname.as_str());
    let ft = cat.foreign_table(relid);
    let fdw = ft
        .and_then(|f| cat.server_by_oid(f.ftserver))
        .and_then(|s| cat.fdw_by_oid(s.srvfdw));
    let Some(att) = cat
        .attribute_by_name(relid, col)
        .filter(|a| !a.attisdropped)
    else {
        return Err(error!(
            sqlstate::UNDEFINED_COLUMN,
            "column \"%s\" of relation \"%s\" does not exist", col, relname
        ));
    };
    if att.attnum <= 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot alter system column \"%s\"", col
        ));
    }
    let old = cat.attribute_options(ctx.xact, relid, att.attnum, "attfdwoptions")?;
    let options = transform_generic_options(
        ctx,
        cat,
        1249,
        Some(&old),
        defs,
        fdw.map_or(0, |f| f.fdwvalidator),
    )?;
    cat.set_attfdwoptions(ctx.xact, relid, att.attnum, &options)
}

// --- IMPORT FOREIGN SCHEMA -------------------------------------------------------------

/// `GetFdwRoutine`/`GetFdwRoutineByRelId`'s first check, for a wrapper
/// without a handler.
pub(crate) fn no_handler_error(fdwname: &str) -> PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "foreign-data wrapper \"%s\" has no handler", fdwname
    )
}

/// What calling `handler` does when it isn't a wrapper we implement
/// ([`crate::fdw::routine`]): an ordinary extension function is called as
/// upstream's `GetFdwRoutine` does, and its error is the answer.
pub(crate) fn call_handler(cat: &CatalogSnapshot, handler: Oid) -> PgError {
    let f = cat.proc(handler).and_then(|p| {
        let l = p.probin.as_deref()?;
        crate::funccmds::ext_function(cat, l, &p.prosrc)
    });
    match f {
        Some(ext::Function::WithCx(f)) => match f(&crate::plan::support::no_cx(), &[]) {
            Err(e) => ext::host::host_error(e),
            Ok(_) => not_supported("foreign-data wrapper handlers"),
        },
        _ => not_supported("foreign-data wrapper handlers"),
    }
}

fn import_foreign_schema(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::ImportForeignSchemaStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let Some(srv) = cat.server_by_name(&s.server_name) else {
        return Err(server_missing(&s.server_name));
    };
    if !server_usage(ctx, srv.oid, ctx.role) {
        return Err(crate::aclchk::aclcheck_error(
            ObjectType::ForeignServer,
            &srv.srvname,
        ));
    }
    // LookupCreationNamespace
    let Some(nsp) = cat.namespace_by_name(&s.local_schema) else {
        return Err(error!(
            sqlstate::UNDEFINED_SCHEMA,
            "schema \"%s\" does not exist",
            s.local_schema.as_str()
        ));
    };
    if !ctx.superuser && !cat.object_aclcheck(PG_NAMESPACE_RELID, nsp.oid, ctx.role, ACL_CREATE) {
        return Err(crate::aclchk::aclcheck_error(
            ObjectType::Schema,
            &s.local_schema,
        ));
    }
    let fdw = cat.fdw_by_oid(srv.srvfdw).expect("server's wrapper");
    if fdw.fdwhandler == 0 {
        return Err(no_handler_error(&fdw.fdwname));
    }
    let routine = crate::fdw::routine(cat, fdw.fdwhandler)?;
    let bx = crate::copy::bare_cx(ctx);
    let Some(cmds) = routine.import_schema(&bx, s, srv.oid) else {
        return Err(error!(
            sqlstate::FDW_NO_SCHEMAS,
            "foreign-data wrapper \"%s\" does not support IMPORT FOREIGN SCHEMA", &fdw.fdwname
        ));
    };
    let cmds = cmds?;
    let importable = |name: &str| match s.list_type {
        ast::ImportForeignSchemaType::All => true,
        ast::ImportForeignSchemaType::LimitTo => s.table_list.iter().any(|r| r.relname == name),
        ast::ImportForeignSchemaType::Except => !s.table_list.iter().any(|r| r.relname == name),
    };
    let mut snap: Option<Arc<CatalogSnapshot>> = None;
    let mut parse_notices = Vec::new();
    for cmd in &cmds {
        let stmts = parser::raw_parser_mode(
            cmd,
            parser::RawParseMode::Default,
            Default::default(),
            &mut parse_notices,
        )
        .map_err(|mut e| {
            // import_error_callback: a syntax error shows the command
            if let Some(p) = e.position.take() {
                e.internal_position = Some(p);
                e.internal_query = Some(cmd.clone());
            }
            e
        })?;
        for raw in stmts {
            let Stmt::CreateForeignTable(mut c) = raw.stmt else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "foreign-data wrapper \"%s\" returned incorrect statement type %d",
                    fdw.fdwname.as_str(),
                    0
                ));
            };
            if !importable(&c.base.relation.relname) {
                continue;
            }
            let table = c.base.relation.relname.clone();
            c.base.relation.schemaname = Some(s.local_schema.clone());
            let stmt = Stmt::CreateForeignTable(c);
            let cat = snap.as_deref().unwrap_or(cat);
            let sub = QueryCtx {
                catalog: cat,
                ..*ctx
            };
            let was = crate::evtrig::set_subcommand(ctx.session, true);
            let r = crate::utility::utility(cmd, &stmt, &sub);
            crate::evtrig::set_subcommand(ctx.session, was);
            let r = r.map_err(|mut e| {
                // import_error_callback: a position is in the command
                if let Some(p) = e.position.take() {
                    e.internal_position = Some(p);
                    e.internal_query = Some(cmd.clone());
                }
                if e.context.is_none() {
                    e.context = Some(Msg {
                        id: "importing foreign table \"%s\"",
                        args: args![table.as_str()],
                    });
                }
                e
            })?;
            notices.extend(r.notices);
            if let Some(c) = r.catalog {
                let c = Arc::new(c);
                ctx.session.set_catalog(c.clone());
                snap = Some(c);
            }
            ctx.xact.command_counter_increment()?;
        }
    }
    Ok(None)
}

// --- descriptions ---------------------------------------------------------------------

/// `getObjectDescription` of a foreign-data object.
pub(crate) fn describe(cx: &Cx, class: Oid, obj: Oid) -> Msg {
    let cat = cx.cat;
    match class {
        PG_FOREIGN_DATA_WRAPPER => Msg {
            id: "foreign-data wrapper %s",
            args: args![cat.fdw_by_oid(obj).map_or("", |f| f.fdwname.as_str())],
        },
        PG_FOREIGN_SERVER => Msg {
            id: "server %s",
            args: args![cat.server_by_oid(obj).map_or("", |f| f.srvname.as_str())],
        },
        _ => {
            let um = cat.user_mapping_by_oid(obj);
            Msg {
                id: "user mapping for %s on server %s",
                args: args![
                    um.map_or(String::new(), |u| mapping_user_name(cat, u.umuser)),
                    um.and_then(|u| cat.server_by_oid(u.umserver))
                        .map_or("", |s| s.srvname.as_str())
                ],
            }
        }
    }
}

#[allow(dead_code)]
fn _unused() -> PgError {
    report!(Notice, sqlstate::SUCCESSFUL_COMPLETION, "x")
}
