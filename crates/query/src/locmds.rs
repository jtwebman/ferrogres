//! ALTER LARGE OBJECT ... OWNER TO (matches
//! src/backend/commands/alter.c `ExecAlterOwnerStmt` and
//! catalog/objectaddress.c for large objects); COMMENT ON LARGE OBJECT and
//! GRANT/REVOKE are in `comment` and `grantcmds`.

use crate::QueryCtx;
use crate::utility::UtilityResult;
use errors::{Result, error, sqlstate};
use parser::ast::{Node, ObjectType, Stmt};
use storage::Oid;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::AlterOwner(a) => matches!(
            a.object_type,
            ObjectType::Largeobject | ObjectType::Tablespace
        ),
        Stmt::Rename(r) => r.rename_type == ObjectType::Tablespace,
        Stmt::AlterTableSpaceOptions(_) => true,
        _ => false,
    }
}

/// `oidparse`: a large object number from the parser.
pub(crate) fn oidparse(n: &Node) -> Result<Oid> {
    match n {
        Node::Integer(i) => Ok(*i as Oid),
        Node::Float(s) => s
            .parse::<u32>()
            .map_err(|_| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "OID out of range")),
        _ => Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unrecognized node type: %d", 0
        )),
    }
}

/// The address of a large object: it must exist.
pub(crate) fn lookup(ctx: &QueryCtx, n: &Node) -> Result<(Oid, catalog::LoMeta)> {
    let id = oidparse(n)?;
    match ctx.catalog.lo_meta(ctx.xact, &ctx.xact.snapshot(), id)? {
        Some(m) => Ok((id, m)),
        None => Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "large object %u does not exist", id
        )),
    }
}

pub(crate) fn compat(ctx: &QueryCtx) -> bool {
    ctx.guc.guc().bool("lo_compat_privileges")
}

/// ALTER TABLESPACE RENAME / OWNER TO / SET / RESET (tablespace.c
/// `RenameTableSpace`, `AlterTableSpaceOptions`, alter.c owner changes).
fn tablespace(stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let cat = ctx.catalog;
    let x = ctx.xact;
    let find = |name: &str| {
        cat.tablespace_by_name(x, name)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "tablespace \"%s\" does not exist", name
            )
        })
    };
    let not_owner = |name: &str| {
        error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of tablespace %s", name
        )
    };
    match stmt {
        Stmt::Rename(r) => {
            let old = r.subname.as_deref().unwrap_or_default();
            let spc = find(old)?;
            // Lock the tablespace before updating its catalog tuple.
            cat.shdep_lock_and_check(x, 1213, spc.oid)?;
            if !cat.has_privs_of_role(ctx.role, spc.spcowner) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied for tablespace %s", old
                ));
            }
            if r.newname.starts_with("pg_") && !ctx.guc.guc().bool("allow_system_table_mods") {
                return Err(error!(
                    sqlstate::RESERVED_NAME,
                    "unacceptable tablespace name \"%s\"",
                    r.newname.as_str()
                )
                .detail(
                    "The prefix \"pg_\" is reserved for system tablespaces.",
                    errors::args![],
                ));
            }
            if r.newname.contains(['\n', '\r']) {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "tablespace name \"%s\" contains a newline or carriage return character",
                    r.newname.as_str()
                ));
            }
            cat.rename_tablespace(x, &spc, &r.newname)?;
        }
        Stmt::AlterOwner(a) => {
            let name = match &a.object {
                Some(Node::String(s)) => s.as_str(),
                _ => "",
            };
            let new_owner = crate::tablecmds::role_oid(cat, ctx, &a.newowner)?;
            let spc = find(name)?;
            cat.shdep_lock_and_check(x, 1213, spc.oid)?;
            if spc.spcowner != new_owner {
                if !ctx.superuser {
                    if !cat.has_privs_of_role(ctx.role, spc.spcowner) {
                        return Err(not_owner(name));
                    }
                    crate::foreigncmds::check_can_set_role(ctx, new_owner)?;
                }
                cat.change_tablespace_owner(x, &spc, new_owner)?;
            }
        }
        Stmt::AlterTableSpaceOptions(o) => {
            let spc = find(&o.tablespacename)?;
            cat.shdep_lock_and_check(x, 1213, spc.oid)?;
            if !cat.has_privs_of_role(ctx.role, spc.spcowner) {
                return Err(not_owner(&o.tablespacename));
            }
            // transformRelOptions
            let mut items = cat.tablespace_options(x, spc.oid)?;
            let key = |s: &str| s.split('=').next().unwrap_or("").to_string();
            for d in &o.options {
                if d.defnamespace.is_some()
                    || !crate::vacuum::TABLESPACE_OPTIONS.contains(&d.defname.as_str())
                {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "unrecognized parameter \"%s\"", &d.defname
                    ));
                }
                items.retain(|i| key(i) != d.defname);
                if o.is_reset {
                    if d.arg.is_some() {
                        return Err(error!(
                            sqlstate::SYNTAX_ERROR,
                            "RESET must not include values for parameters"
                        ));
                    }
                } else {
                    let value = crate::vacuum::def_string(d)?;
                    crate::vacuum::check_tablespace_option(&d.defname, &value)?;
                    items.push(format!("{}={}", d.defname, value));
                }
            }
            cat.set_tablespace_options(x, spc.oid, &items)?;
        }
        _ => unreachable!(),
    }
    Ok(UtilityResult {
        tag: "ALTER TABLESPACE".into(),
        catalog: None,
        notices: Vec::new(),
        rows: None,
    })
}

pub fn run(_sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            if matches!(stmt, Stmt::AlterOwner(a) if a.object_type == ObjectType::Largeobject) {
                "ALTER LARGE OBJECT"
            } else {
                "ALTER TABLESPACE"
            }
        ));
    }
    if !matches!(stmt, Stmt::AlterOwner(a) if a.object_type == ObjectType::Largeobject) {
        return tablespace(stmt, ctx);
    }
    let Stmt::AlterOwner(a) = stmt else {
        unreachable!()
    };
    let cat = ctx.catalog;
    let new_owner = crate::tablecmds::role_oid(cat, ctx, &a.newowner)?;
    let (id, m) = lookup(ctx, a.object.as_ref().expect("large object"))?;
    // AlterLargeObjectOwner
    if m.owner != new_owner {
        if !ctx.superuser {
            if !compat(ctx) && !cat.has_privs_of_role(ctx.role, m.owner) {
                return Err(crate::aclchk::not_owner_error(
                    ObjectType::Largeobject,
                    &id.to_string(),
                ));
            }
            crate::foreigncmds::check_can_set_role(ctx, new_owner)?;
        }
        cat.lo_change_owner(ctx.xact, id, new_owner)?;
    }
    Ok(UtilityResult {
        tag: "ALTER LARGE OBJECT".into(),
        catalog: None,
        notices: Vec::new(),
        rows: None,
    })
}
