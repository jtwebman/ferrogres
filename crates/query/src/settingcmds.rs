//! ALTER DATABASE ... SET and ALTER ROLE ... SET: the `setconfig` arrays
//! (guc.c `GUCArrayAdd`/`GUCArrayDelete`/`GUCArrayReset`,
//! `validate_option_array_item`) and user.c `AlterRoleSet`; run by the server
//! at top level and by procedural code (`EXECUTE 'ALTER DATABASE ... SET'`).

use catalog::CatalogSnapshot;
use errors::{Result, args, error, sqlstate};
use guc::{Action, Context, Guc, Source};
use parser::ast::{
    AlterDatabaseSetStmt, AlterRoleSetStmt, RoleSpecType, VariableSetKind as V, VariableSetStmt,
};
use storage::{Oid, Transaction};

pub fn handles(stmt: &parser::ast::Stmt) -> bool {
    matches!(
        stmt,
        parser::ast::Stmt::AlterDatabaseSet(_) | parser::ast::Stmt::AlterRoleSet(_)
    )
}

/// The canonical spelling of a parameter name (`find_option`'s record name).
pub(crate) fn canonical(name: &str) -> &str {
    Guc::definition(name).map_or(name, |d| d.name)
}

/// Who edits a settings array: a superuser, or a role that may hold
/// `GRANT SET ON PARAMETER` (`grants`: the catalog and the current user).
#[derive(Clone, Copy)]
pub struct Setter<'a> {
    pub superuser: bool,
    pub grants: Option<(&'a CatalogSnapshot, Oid)>,
}

impl Setter<'_> {
    /// `pg_parameter_aclcheck(name, GetUserId(), ACL_SET)`.
    fn granted(&self, name: &str) -> bool {
        self.grants.is_some_and(|(c, r)| {
            c.parameter_aclcheck(r, &guc::name_for_parameter_acl(name), catalog::ACL_SET)
        })
    }
}

/// guc.c `validate_option_array_item`: may this user put `name=value`
/// (`value: None` = remove it) into a settings array? `Ok(false)` only
/// with `skip_no_perm`.
fn validate_item(
    guc: &mut Guc,
    name: &str,
    value: Option<&str>,
    who: Setter,
    skip_no_perm: bool,
) -> Result<bool> {
    let superuser = who.superuser;
    // a known SUSET parameter may also be set by an explicit grant
    let granted = !superuser
        && guc
            .def_of(name)
            .is_some_and(|d| d.context == Context::Suset)
        && who.granted(name);
    let ctx = if superuser || granted {
        Context::Suset
    } else {
        Context::Userset
    };
    let test = |guc: &mut Guc| {
        guc.set_ext(
            name,
            value,
            ctx,
            Source::Test,
            Action::Set,
            false,
            None,
            false,
        )
        .map(drop)
    };
    match guc.def_of(name) {
        // Unknown: a valid custom name becomes a placeholder, which only a
        // superuser may store; anything else is an error. Removing one is
        // allowed also under a reserved prefix (`reset_custom`).
        None => {
            let reset_custom = value.is_none() && guc::valid_custom_name(name);
            if !skip_no_perm && !reset_custom {
                test(guc)?;
            }
            if superuser || who.granted(name) {
                Ok(true)
            } else if skip_no_perm {
                Ok(false)
            } else {
                Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to set parameter \"%s\"", name
                ))
            }
        }
        Some(d) => {
            let allowed = d.context == Context::Userset
                || (d.context == Context::Suset && (superuser || granted));
            if !allowed && skip_no_perm {
                return Ok(false);
            }
            test(guc)?;
            Ok(true)
        }
    }
}

/// `GUCArrayAdd`.
pub fn array_add(
    guc: &mut Guc,
    a: Option<Vec<String>>,
    name: &str,
    value: &str,
    who: Setter,
) -> Result<Option<Vec<String>>> {
    validate_item(guc, name, Some(value), who, false)?;
    let name = canonical(name);
    let item = format!("{name}={value}");
    let prefix = format!("{name}=");
    let mut a = a.unwrap_or_default();
    match a.iter_mut().find(|c| c.starts_with(&prefix)) {
        Some(c) => *c = item,
        None => a.push(item),
    }
    Ok(Some(a))
}

/// `GUCArrayDelete`.
pub fn array_delete(
    guc: &mut Guc,
    a: Option<Vec<String>>,
    name: &str,
    who: Setter,
) -> Result<Option<Vec<String>>> {
    validate_item(guc, name, None, who, false)?;
    let prefix = format!("{}=", canonical(name));
    let rest: Vec<String> = a
        .into_iter()
        .flatten()
        .filter(|c| !c.starts_with(&prefix))
        .collect();
    Ok((!rest.is_empty()).then_some(rest))
}

/// `GUCArrayReset`: drop what this user may drop.
pub fn array_reset(
    guc: &mut Guc,
    a: Option<Vec<String>>,
    who: Setter,
) -> Result<Option<Vec<String>>> {
    let Some(a) = a else { return Ok(None) };
    if who.superuser {
        return Ok(None);
    }
    let mut keep = Vec::new();
    for c in a {
        let name = c.split('=').next().unwrap_or("");
        if !validate_item(guc, name, None, who, true)? {
            keep.push(c);
        }
    }
    Ok((!keep.is_empty()).then_some(keep))
}

/// `flatten_set_variable_args` for ALTER ... SET: the value (`None` = RESET).
pub fn setting_value(guc: &mut Guc, s: &VariableSetStmt) -> Result<Option<String>> {
    let name = s.name.as_deref().unwrap_or("");
    match s.kind {
        V::Value => {
            let args = s
                .args
                .iter()
                .map(crate::varcmds::set_arg)
                .collect::<Result<Vec<_>>>()?;
            guc.flatten_set_args(name, &args)
        }
        V::Current => Ok(Some(guc.show(name)?.1)),
        _ => Ok(None),
    }
}

/// Who runs it: the current user, the session user's name, the settings.
pub struct Who {
    pub user: Oid,
    pub user_name: String,
    pub session_user: String,
    pub superuser: bool,
}

impl Who {
    fn setter<'a>(&self, cat: &'a CatalogSnapshot) -> Setter<'a> {
        Setter {
            superuser: self.superuser,
            grants: Some((cat, self.user)),
        }
    }
}

/// `AlterSetting(db, role, setstmt)`.
fn alter_setting(
    guc: &mut Guc,
    cat: &CatalogSnapshot,
    x: &Transaction,
    who: Setter,
    db: Oid,
    role: Oid,
    s: &VariableSetStmt,
) -> Result<()> {
    let value = setting_value(guc, s)?;
    let name = s.name.as_deref().unwrap_or("");
    let edit = |old: Option<Vec<String>>| match (s.kind, &value) {
        (V::ResetAll, _) => array_reset(guc, old, who),
        (_, Some(v)) => array_add(guc, old, name, v, who),
        (_, None) => array_delete(guc, old, name, who),
    };
    cat.alter_setting(x, db, role, edit)
}

/// `AlterDatabaseSet`.
pub fn alter_database_set(
    guc: &mut Guc,
    cat: &CatalogSnapshot,
    x: &Transaction,
    w: &Who,
    s: &AlterDatabaseSetStmt,
) -> Result<()> {
    let db = cat.alter_database_target(x, &s.dbname, w.user, w.superuser)?;
    alter_setting(guc, cat, x, w.setter(cat), db, 0, &s.setstmt)
}

/// user.c `AlterRoleSet`.
pub fn alter_role_set(
    guc: &mut Guc,
    cat: &CatalogSnapshot,
    x: &Transaction,
    w: &Who,
    s: &AlterRoleSetStmt,
) -> Result<()> {
    let (user, superuser) = (w.user, w.superuser);
    let mut role = 0;
    if let Some(r) = &s.role {
        let name = match r.roletype {
            RoleSpecType::CString => r.rolename.clone().unwrap_or_default(),
            RoleSpecType::SessionUser => w.session_user.clone(),
            RoleSpecType::CurrentRole | RoleSpecType::CurrentUser => w.user_name.clone(),
            RoleSpecType::Public => "public".to_string(),
        };
        if r.roletype == RoleSpecType::CString && name.starts_with("pg_") {
            return Err(error!(
                sqlstate::RESERVED_NAME,
                "role name \"%s\" is reserved", &name
            )
            .detail("Cannot alter reserved roles.", args![]));
        }
        let a = (r.roletype != RoleSpecType::Public)
            .then(|| cat.authid_by_name(&name))
            .flatten()
            .ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "role \"%s\" does not exist", &name
                )
            })?;
        if a.rolsuper && !superuser {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to alter role"
            )
            .detail(
                "Only roles with the %s attribute may alter roles with the %s attribute.",
                args!["SUPERUSER", "SUPERUSER"],
            ));
        }
        let createrole = cat.authid(user).is_some_and(|u| u.rolcreaterole);
        if !a.rolsuper
            && !superuser
            && a.oid != user
            && !(createrole && cat.is_admin_of_role(user, a.oid))
        {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to alter role"
            )
            .detail(
                "Only roles with the %s attribute and the %s option on role \"%s\" may alter this role.",
                args!["CREATEROLE", "ADMIN", a.rolname.as_str()],
            ));
        }
        role = a.oid;
    }
    let mut db = 0;
    if let Some(name) = &s.database {
        db = if s.role.is_none() {
            cat.alter_database_target(x, name, user, superuser)?
        } else {
            cat.alter_database_target(x, name, user, true)?
        };
    }
    if s.role.is_none() && s.database.is_none() && !superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to alter setting"
        )
        .detail(
            "Only roles with the %s attribute may alter settings globally.",
            args!["SUPERUSER"],
        ));
    }
    alter_setting(guc, cat, x, w.setter(cat), db, role, &s.setstmt)
}

/// Runs the statement from procedural code (the server runs a top-level one).
pub fn run(
    stmt: &parser::ast::Stmt,
    ctx: &crate::QueryCtx,
) -> Result<crate::utility::UtilityResult> {
    use parser::ast::Stmt;
    let tag = match stmt {
        Stmt::AlterDatabaseSet(_) => "ALTER DATABASE",
        _ => "ALTER ROLE",
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", tag
        ));
    }
    let mut guc = ctx.guc.guc();
    let session_user = guc.str("session_authorization").to_string();
    let user_name = ctx
        .catalog
        .authid(ctx.role)
        .map_or(session_user.clone(), |a| a.rolname.clone());
    let w = Who {
        user: ctx.role,
        user_name,
        session_user,
        superuser: ctx.superuser,
    };
    match stmt {
        Stmt::AlterDatabaseSet(s) => alter_database_set(&mut guc, ctx.catalog, ctx.xact, &w, s)?,
        Stmt::AlterRoleSet(s) => alter_role_set(&mut guc, ctx.catalog, ctx.xact, &w, s)?,
        _ => unreachable!(),
    }
    Ok(crate::utility::UtilityResult {
        tag: tag.into(),
        catalog: None,
        notices: Vec::new(),
        rows: None,
    })
}
