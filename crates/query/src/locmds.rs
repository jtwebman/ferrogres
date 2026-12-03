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
    matches!(stmt, Stmt::AlterOwner(a) if a.object_type == ObjectType::Largeobject)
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

pub fn run(_sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let Stmt::AlterOwner(a) = stmt else {
        unreachable!()
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", "ALTER LARGE OBJECT"
        ));
    }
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
