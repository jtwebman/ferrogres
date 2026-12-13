//! CREATE/ALTER/DROP ROLE (USER, GROUP), ALTER ROLE ... RENAME and
//! GRANT/REVOKE of role membership (src/backend/commands/user.c
//! `CreateRole`, `AlterRole`, `DropRole`, `RenameRole`, `GrantRole`,
//! `AddRoleMems`, `DelRoleMems`; catalog/pg_shdepend.c
//! `checkSharedDependencies`).
//!
//! ponytail: DROP OWNED and REASSIGN OWNED are not here.

use crate::QueryCtx;
use crate::analyze::Cx;
use crate::crypt::{PasswordType, encrypt_password, get_password_type, verifies_empty};
use crate::grantcmds::{rolespec_oid, session_user_oid};
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, NewRole, ROLE_PG_DATABASE_OWNER};
use errors::{PgError, Result, args, error, report, sqlstate};
use parser::ast::{
    CreateRoleStmt, DefElem, DropBehavior, GrantRoleStmt, Node, ObjectType, RoleSpec, RoleSpecType,
    RoleStmtType, Stmt,
};
use storage::Oid;
use storage::lmgr::ACCESS_SHARE;
use types::Datum;

const BOOTSTRAP: Oid = catalog::BOOTSTRAP_SUPERUSERID;
const SPEC_ADMIN: u8 = 1;
const SPEC_INHERIT: u8 = 2;
const SPEC_SET: u8 = 4;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateRole(_)
        | Stmt::AlterRole(_)
        | Stmt::DropRole(_)
        | Stmt::GrantRole(_)
        | Stmt::DropOwned(_)
        | Stmt::ReassignOwned(_) => true,
        Stmt::Rename(r) => r.rename_type == ObjectType::Role,
        // reached from procedural code only: the server runs a top-level one
        Stmt::AlterOwner(a) => a.object_type == ObjectType::Database,
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::CreateRole(c) => match c.stmt_type {
            RoleStmtType::Role => "CREATE ROLE",
            RoleStmtType::User => "CREATE ROLE",
            RoleStmtType::Group => "CREATE ROLE",
        },
        Stmt::AlterOwner(_) => "ALTER DATABASE",
        Stmt::AlterRole(_) | Stmt::Rename(_) => "ALTER ROLE",
        Stmt::DropRole(_) => "DROP ROLE",
        Stmt::DropOwned(_) => "DROP OWNED",
        Stmt::ReassignOwned(_) => "REASSIGN OWNED",
        Stmt::GrantRole(g) if g.is_grant => "GRANT ROLE",
        _ => "REVOKE ROLE",
    }
}

/// The catalogs as edited so far by the statement.
struct St<'a, 'b> {
    ctx: &'a QueryCtx<'b>,
    cx: Cx<'a>,
    cur: Option<CatalogSnapshot>,
    notices: Vec<PgError>,
}

impl St<'_, '_> {
    fn cat(&self) -> &CatalogSnapshot {
        self.cur.as_ref().unwrap_or(self.ctx.catalog)
    }
    fn me(&self) -> Oid {
        self.ctx.role
    }
    /// `check_password_hook`: the loaded libraries' hooks, in load order.
    fn check_password(&self, role: &str, p: &str, valid: Option<i64>) -> Result<()> {
        let hooks = crate::modules::password_check_hooks(
            &self.ctx.catalog.rows.libraries,
            &self.ctx.guc.guc(),
        );
        if hooks.is_empty() {
            return Ok(());
        }
        let ty = match get_password_type(p) {
            PasswordType::Plaintext => ext::hooks::PasswordType::Plaintext,
            PasswordType::Md5 => ext::hooks::PasswordType::Md5,
            PasswordType::Scram => ext::hooks::PasswordType::Scram,
        };
        let spi = crate::spi::Spi::from_ctx(self.ctx);
        let io = spi.io(self.cat());
        let ecx = crate::funccmds::ExtCx::statement(self.ctx, &io, 0);
        for h in hooks {
            ext::host::host_result(h.check_password(&ecx, role, p, ty, valid))?;
        }
        Ok(())
    }
    /// user.c: `encrypt_password(Password_encryption, role, password)`.
    fn hash_password(&mut self, role: &str, p: &str) -> Result<String> {
        let g = self.ctx.guc.guc();
        let target = if g.get("password_encryption").as_deref() == Some("md5") {
            PasswordType::Md5
        } else {
            PasswordType::Scram
        };
        let (iters, warn) = (g.int("scram_iterations"), g.bool("md5_password_warnings"));
        let h = encrypt_password(target, role, p, iters, warn, &mut self.notices)?;
        // Ferrogres (DEVIATIONS.md): storing an md5 hash is classical crypto.
        if get_password_type(&h) == PasswordType::Md5 && !g.bool("ferrogres.allow_classical_crypto")
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "storing an md5 password hash is classical cryptography and is refused"
            )
            .hint(
                "Start the server with ferrogres.allow_classical_crypto = on to allow it.",
                args![],
            ));
        }
        Ok(h)
    }
    fn superuser(&self) -> bool {
        self.cat().is_superuser(self.me())
    }
    fn cci(&self) -> Result<()> {
        self.ctx.xact.command_counter_increment()
    }
    fn role_name(&self, r: Oid) -> String {
        self.cat().role_name(r)
    }
    fn spec_name(&self, s: &RoleSpec) -> String {
        match s.roletype {
            RoleSpecType::CString => s.rolename.clone().unwrap_or_default(),
            RoleSpecType::CurrentRole | RoleSpecType::CurrentUser => self.role_name(self.me()),
            RoleSpecType::SessionUser => self.role_name(session_user_oid(self.ctx)),
            RoleSpecType::Public => "public".into(),
        }
    }
    /// `get_rolespec_oid`, against the catalogs as edited so far.
    fn spec_oid(&self, s: &RoleSpec) -> Result<Oid> {
        match (s.roletype, &s.rolename) {
            (RoleSpecType::CString, Some(n)) => match self.cat().authid_by_name(n) {
                Some(a) => Ok(a.oid),
                None => Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "role \"%s\" does not exist",
                    n.as_str()
                )),
            },
            _ => rolespec_oid(self.ctx, s, false),
        }
    }
}

fn conflicting(cx: &Cx, d: &DefElem) -> PgError {
    cx.pos(
        error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
        d.location,
    )
}

fn bool_arg(d: &DefElem) -> bool {
    matches!(d.arg, Some(Node::Boolean(true)))
}

fn role_list(d: &DefElem) -> Vec<RoleSpec> {
    match &d.arg {
        Some(Node::List(l)) => l
            .iter()
            .filter_map(|n| match n {
                Node::RoleSpec(r) => Some(r.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn reserved(name: &str) -> PgError {
    error!(
        sqlstate::RESERVED_NAME,
        "role name \"%s\" is reserved", name
    )
    .detail("Role names starting with \"pg_\" are reserved.", args![])
}

fn valid_until(cx: &Cx, s: &str) -> Result<i64> {
    types::datetime::timestamp::timestamptz_in(s, -1, cx.dt)
}

/// Options shared by CREATE and ALTER.
#[derive(Default)]
struct Opts<'d> {
    password: Option<&'d DefElem>,
    superuser: Option<&'d DefElem>,
    inherit: Option<&'d DefElem>,
    createrole: Option<&'d DefElem>,
    createdb: Option<&'d DefElem>,
    canlogin: Option<&'d DefElem>,
    replication: Option<&'d DefElem>,
    connlimit: Option<&'d DefElem>,
    addroleto: Option<&'d DefElem>,
    rolemembers: Option<&'d DefElem>,
    adminmembers: Option<&'d DefElem>,
    valid: Option<&'d DefElem>,
    bypassrls: Option<&'d DefElem>,
}

fn parse_opts<'d>(
    cx: &Cx,
    options: &'d [DefElem],
    create: bool,
    alter_members: bool,
    notices: &mut Vec<PgError>,
) -> Result<Opts<'d>> {
    let mut o = Opts::default();
    for d in options {
        let slot = match d.defname.as_str() {
            "password" => &mut o.password,
            "sysid" if create => {
                notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "SYSID can no longer be specified"
                ));
                continue;
            }
            "superuser" => &mut o.superuser,
            "inherit" => &mut o.inherit,
            "createrole" => &mut o.createrole,
            "createdb" => &mut o.createdb,
            "canlogin" => &mut o.canlogin,
            "isreplication" => &mut o.replication,
            "connectionlimit" => &mut o.connlimit,
            "addroleto" if create => &mut o.addroleto,
            "rolemembers" if create || alter_members => &mut o.rolemembers,
            "adminmembers" if create => &mut o.adminmembers,
            "validUntil" => &mut o.valid,
            "bypassrls" => &mut o.bypassrls,
            _ => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "option \"%s\" not recognized",
                    d.defname.as_str()
                ));
            }
        };
        if slot.is_some() {
            return Err(conflicting(cx, d));
        }
        *slot = Some(d);
    }
    Ok(o)
}

fn connlimit(o: &Opts) -> Result<Option<i32>> {
    let Some(d) = o.connlimit else {
        return Ok(None);
    };
    let v = match d.arg {
        Some(Node::Integer(i)) => i,
        _ => -1,
    };
    if v < -1 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid connection limit: %d", v
        ));
    }
    Ok(Some(v))
}

#[derive(Clone, Copy)]
struct Popt {
    specified: u8,
    admin: bool,
    inherit: bool,
    set: bool,
}

impl Popt {
    fn new() -> Popt {
        Popt {
            specified: 0,
            admin: false,
            inherit: false,
            set: true,
        }
    }
}

impl St<'_, '_> {
    fn create_role(&mut self, s: &CreateRoleStmt) -> Result<()> {
        let me = self.me();
        if s.role.contains(['\n', '\r']) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "role name \"%s\" contains a newline or carriage return character",
                s.role.as_str()
            ));
        }
        let o = parse_opts(&self.cx, &s.options, true, false, &mut self.notices)?;
        let b = |d: Option<&DefElem>, default: bool| d.map_or(default, bool_arg);
        let issuper = b(o.superuser, false);
        let createdb = b(o.createdb, false);
        let isrepl = b(o.replication, false);
        let bypass = b(o.bypassrls, false);
        let canlogin = b(o.canlogin, s.stmt_type == RoleStmtType::User);
        let limit = connlimit(&o)?.unwrap_or(-1);
        let password = match o.password.and_then(|d| d.arg.as_ref()) {
            Some(Node::String(p)) => Some(p.clone()),
            _ => None,
        };
        if !self.superuser() {
            let cat = self.cat();
            let denied = |m: &'static str, a: &'static str| {
                let _ = m;
                a
            };
            let _ = denied;
            if !cat.has_createrole_privilege(me) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to create role"
                )
                .detail(
                    "Only roles with the %s attribute may create roles.",
                    args!["CREATEROLE"],
                ));
            }
            let attr = |attr: &'static str| {
                error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to create role"
                )
                .detail(
                    "Only roles with the %s attribute may create roles with the %s attribute.",
                    args![attr, attr],
                )
            };
            let a = cat.authid(me);
            if issuper {
                return Err(attr("SUPERUSER"));
            }
            if createdb && !a.is_some_and(|a| a.rolcreatedb) {
                return Err(attr("CREATEDB"));
            }
            if isrepl && !a.is_some_and(|a| a.rolreplication) {
                return Err(attr("REPLICATION"));
            }
            if bypass && !a.is_some_and(|a| a.rolbypassrls) {
                return Err(attr("BYPASSRLS"));
            }
        }
        if s.role.starts_with("pg_") {
            return Err(reserved(&s.role));
        }
        if self.cat().authid_by_name(&s.role).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "role \"%s\" already exists",
                s.role.as_str()
            ));
        }
        let valid = match o.valid.and_then(|d| d.arg.as_ref()) {
            Some(Node::String(v)) => Some(valid_until(&self.cx, v)?),
            _ => None,
        };
        if let Some(p) = &password {
            self.check_password(&s.role, p, valid)?;
        }
        let password = match password {
            Some(p) if p.is_empty() || verifies_empty(&s.role, &p) => {
                self.notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "empty string is not a valid password, clearing password"
                ));
                None
            }
            Some(p) => Some(self.hash_password(&s.role, &p)?),
            None => None,
        };
        let new = NewRole {
            name: s.role.clone(),
            superuser: issuper,
            inherit: b(o.inherit, true),
            createrole: b(o.createrole, false),
            createdb,
            canlogin,
            replication: isrepl,
            bypassrls: bypass,
            connlimit: limit,
            password,
            valid_until: valid,
        };
        let (roleid, snap) = self.cat().create_role(self.ctx.xact, &new)?;
        self.cur = Some(snap);
        let addroleto = o.addroleto.map(role_list).unwrap_or_default();
        let members = o.rolemembers.map(role_list).unwrap_or_default();
        let admins = o.adminmembers.map(role_list).unwrap_or_default();
        if !addroleto.is_empty() || !members.is_empty() || !admins.is_empty() {
            self.cci()?;
        }
        let popt = Popt::new();
        let me_spec = RoleSpec {
            roletype: RoleSpecType::CString,
            rolename: Some(s.role.clone()),
            location: -1,
        };
        for old in &addroleto {
            let oldid = self.spec_oid(old)?;
            let oldname = self.role_name(oldid);
            self.check_membership_auth(oldid, true)?;
            self.add_role_mems(
                me,
                &oldname,
                oldid,
                std::slice::from_ref(&me_spec),
                &[roleid],
                0,
                popt,
            )?;
        }
        if !self.superuser() {
            let cur = RoleSpec {
                roletype: RoleSpecType::CurrentRole,
                rolename: None,
                location: -1,
            };
            let ps = Popt {
                specified: SPEC_ADMIN | SPEC_INHERIT | SPEC_SET,
                admin: true,
                inherit: false,
                set: false,
            };
            self.add_role_mems(
                BOOTSTRAP,
                &s.role,
                roleid,
                std::slice::from_ref(&cur),
                &[me],
                BOOTSTRAP,
                ps,
            )?;
            self.cci()?;
            // createrole_self_grant (assign_createrole_self_grant)
            let setting = self
                .ctx
                .guc
                .guc()
                .get("createrole_self_grant")
                .unwrap_or_default();
            let (mut inherit, mut set) = (false, false);
            for t in setting.split(',') {
                match t.trim().to_ascii_lowercase().as_str() {
                    "inherit" => inherit = true,
                    "set" => set = true,
                    _ => {}
                }
            }
            if inherit || set {
                let ps = Popt {
                    specified: SPEC_ADMIN | SPEC_INHERIT | SPEC_SET,
                    admin: false,
                    inherit,
                    set,
                };
                self.add_role_mems(
                    me,
                    &s.role,
                    roleid,
                    std::slice::from_ref(&cur),
                    &[me],
                    me,
                    ps,
                )?;
                self.cci()?;
            }
        }
        let ids = self.spec_ids(&members)?;
        self.add_role_mems(me, &s.role, roleid, &members, &ids, 0, popt)?;
        let mut popt = popt;
        popt.specified |= SPEC_ADMIN;
        popt.admin = true;
        let ids = self.spec_ids(&admins)?;
        self.add_role_mems(me, &s.role, roleid, &admins, &ids, 0, popt)
    }

    fn spec_ids(&self, v: &[RoleSpec]) -> Result<Vec<Oid>> {
        v.iter().map(|r| self.spec_oid(r)).collect()
    }

    fn alter_role(&mut self, s: &parser::ast::AlterRoleStmt) -> Result<()> {
        let me = self.me();
        if s.role.roletype == RoleSpecType::CString
            && let Some(n) = &s.role.rolename
            && n.starts_with("pg_")
        {
            return Err(error!(
                sqlstate::RESERVED_NAME,
                "role name \"%s\" is reserved",
                n.as_str()
            )
            .detail("Cannot alter reserved roles.", args![]));
        }
        let o = parse_opts(
            &self.cx,
            &s.options,
            false,
            s.action != 0,
            &mut self.notices,
        )?;
        let limit = connlimit(&o)?;
        let roleid = self.spec_oid(&s.role)?;
        let (rolename, rolsuper) = {
            let a = self.cat().authid(roleid).unwrap();
            (a.rolname.clone(), a.rolsuper)
        };
        let su = self.superuser();
        let denied = || {
            error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to alter role"
            )
        };
        if !su && rolsuper {
            return Err(denied().detail(
                "Only roles with the %s attribute may alter roles with the %s attribute.",
                args!["SUPERUSER", "SUPERUSER"],
            ));
        }
        if !su && o.superuser.is_some() {
            return Err(denied().detail(
                "Only roles with the %s attribute may change the %s attribute.",
                args!["SUPERUSER", "SUPERUSER"],
            ));
        }
        let cat = self.cat();
        if !cat.has_createrole_privilege(me) || !cat.is_admin_of_role(me, roleid) {
            if o.inherit.is_some()
                || o.createrole.is_some()
                || o.createdb.is_some()
                || o.canlogin.is_some()
                || o.connlimit.is_some()
                || o.valid.is_some()
                || o.replication.is_some()
                || o.bypassrls.is_some()
            {
                return Err(denied().detail(
                    "Only roles with the %s attribute and the %s option on role \"%s\" may alter this role.",
                    args!["CREATEROLE", "ADMIN", rolename.as_str()],
                ));
            }
            if o.password.is_some() && roleid != me {
                return Err(denied().detail(
                    "To change another role's password, the current user must have the %s attribute and the %s option on the role.",
                    args!["CREATEROLE", "ADMIN"],
                ));
            }
        } else if !su {
            let a = cat.authid(me);
            let attr = |x: &'static str| {
                denied().detail(
                    "Only roles with the %s attribute may change the %s attribute.",
                    args![x, x],
                )
            };
            if o.createdb.is_some() && !a.is_some_and(|a| a.rolcreatedb) {
                return Err(attr("CREATEDB"));
            }
            if o.replication.is_some() && !a.is_some_and(|a| a.rolreplication) {
                return Err(attr("REPLICATION"));
            }
            if o.bypassrls.is_some() && !a.is_some_and(|a| a.rolbypassrls) {
                return Err(attr("BYPASSRLS"));
            }
        }
        if o.rolemembers.is_some() && !cat.has_admin_privs_of_role(me, roleid) {
            return Err(denied().detail(
                "Only roles with the %s option on role \"%s\" may add or drop members.",
                args!["ADMIN", rolename.as_str()],
            ));
        }
        let mut sets: Vec<(&'static str, Option<Datum>)> = Vec::new();
        let flag = |c: &'static str, d: &DefElem| (c, Some(Datum::from_bool(bool_arg(d))));
        if let Some(d) = o.superuser {
            if !bool_arg(d) && roleid == BOOTSTRAP {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "permission denied to alter role"
                )
                .detail(
                    "The bootstrap superuser must have the %s attribute.",
                    args!["SUPERUSER"],
                ));
            }
            sets.push(flag("rolsuper", d));
        }
        for (c, d) in [
            ("rolinherit", o.inherit),
            ("rolcreaterole", o.createrole),
            ("rolcreatedb", o.createdb),
            ("rolcanlogin", o.canlogin),
            ("rolreplication", o.replication),
            ("rolbypassrls", o.bypassrls),
        ] {
            if let Some(d) = d {
                sets.push(flag(c, d));
            }
        }
        if let Some(l) = limit {
            sets.push(("rolconnlimit", Some(Datum::from_i32(l))));
        }
        if let Some(d) = o.password {
            let rolename = self
                .cat()
                .authid(roleid)
                .map(|a| a.rolname.clone())
                .unwrap_or_default();
            if let Some(Node::String(p)) = &d.arg {
                let valid = match o.valid.and_then(|d| d.arg.as_ref()) {
                    Some(Node::String(v)) => Some(valid_until(&self.cx, v)?),
                    _ => None,
                };
                self.check_password(&rolename, p, valid)?;
            }
            match &d.arg {
                Some(Node::String(p)) if !p.is_empty() && !verifies_empty(&rolename, p) => {
                    let h = self.hash_password(&rolename, p)?;
                    sets.push(("rolpassword", Some(Datum::from_bytes(h.as_bytes()))))
                }
                Some(Node::String(_)) => {
                    self.notices.push(report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "empty string is not a valid password, clearing password"
                    ));
                    sets.push(("rolpassword", None));
                }
                _ => sets.push(("rolpassword", None)),
            }
        }
        if let Some(Node::String(v)) = o.valid.and_then(|d| d.arg.as_ref()) {
            sets.push((
                "rolvaliduntil",
                Some(Datum::from_i64(valid_until(&self.cx, v)?)),
            ));
        }
        if !sets.is_empty() {
            let snap = self.cat().alter_authid(self.ctx.xact, roleid, sets)?;
            self.cur = Some(snap);
        }
        if let Some(d) = o.rolemembers {
            let members = role_list(d);
            self.cci()?;
            let ids = self.spec_ids(&members)?;
            if s.action == 1 {
                self.add_role_mems(me, &rolename, roleid, &members, &ids, 0, Popt::new())?;
            } else if s.action == -1 {
                self.del_role_mems(
                    me,
                    &rolename,
                    roleid,
                    &members,
                    &ids,
                    0,
                    Popt::new(),
                    DropBehavior::Restrict,
                )?;
            }
        }
        Ok(())
    }

    fn rename_role(&mut self, old: &str, new: &str) -> Result<()> {
        if new.contains(['\n', '\r']) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "role name \"%s\" contains a newline or carriage return character", new
            ));
        }
        let Some(a) = self.cat().authid_by_name(old) else {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "role \"%s\" does not exist", old
            ));
        };
        let (roleid, rolsuper) = (a.oid, a.rolsuper);
        if roleid == session_user_oid(self.ctx) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "session user cannot be renamed"
            ));
        }
        if roleid == self.me() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "current user cannot be renamed"
            ));
        }
        if old.starts_with("pg_") {
            return Err(reserved(old));
        }
        if new.starts_with("pg_") {
            return Err(reserved(new));
        }
        if self.cat().authid_by_name(new).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "role \"%s\" already exists", new
            ));
        }
        let denied = || {
            error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to rename role"
            )
        };
        if rolsuper {
            if !self.superuser() {
                return Err(denied().detail(
                    "Only roles with the %s attribute may rename roles with the %s attribute.",
                    args!["SUPERUSER", "SUPERUSER"],
                ));
            }
        } else if !self.cat().has_createrole_privilege(self.me())
            || !self.cat().is_admin_of_role(self.me(), roleid)
        {
            return Err(denied().detail(
                "Only roles with the %s attribute and the %s option on role \"%s\" may rename this role.",
                args!["CREATEROLE", "ADMIN", old],
            ));
        }
        let mut sets = vec![("rolname", Some(Datum::from_bytes(types::name_padded(new))))];
        // MD5 uses the user name as salt, so clear it on a rename.
        let md5 = self
            .cat()
            .authid(roleid)
            .and_then(|a| a.rolpassword.as_deref())
            .is_some_and(|p| get_password_type(p) == PasswordType::Md5);
        if md5 {
            sets.push(("rolpassword", None));
            self.notices.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "MD5 password cleared because of role rename"
            ));
        }
        let snap = self.cat().alter_authid(self.ctx.xact, roleid, sets)?;
        self.cur = Some(snap);
        Ok(())
    }

    fn drop_roles(&mut self, s: &parser::ast::DropRoleStmt) -> Result<()> {
        let me = self.me();
        if !self.cat().has_createrole_privilege(me) {
            return Err(error!(sqlstate::INSUFFICIENT_PRIVILEGE, "permission denied to drop role")
                .detail(
                    "Only roles with the %s attribute and the %s option on the target roles may drop roles.",
                    args!["CREATEROLE", "ADMIN"],
                ));
        }
        let mut ids: Vec<Oid> = Vec::new();
        for r in &s.roles {
            if r.roletype != RoleSpecType::CString {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "cannot use special role specifier in DROP ROLE"
                ));
            }
            let name = r.rolename.clone().unwrap_or_default();
            let Some(a) = self.cat().authid_by_name(&name) else {
                if !s.missing_ok {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "role \"%s\" does not exist",
                        name.as_str()
                    ));
                }
                self.notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "role \"%s\" does not exist, skipping",
                    name.as_str()
                ));
                continue;
            };
            let (id, rolsuper) = (a.oid, a.rolsuper);
            if id == me {
                return Err(error!(
                    sqlstate::OBJECT_IN_USE,
                    "current user cannot be dropped"
                ));
            }
            if id == session_user_oid(self.ctx) {
                return Err(error!(
                    sqlstate::OBJECT_IN_USE,
                    "session user cannot be dropped"
                ));
            }
            let denied = || {
                error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to drop role"
                )
            };
            if rolsuper && !self.superuser() {
                return Err(denied().detail(
                    "Only roles with the %s attribute may drop roles with the %s attribute.",
                    args!["SUPERUSER", "SUPERUSER"],
                ));
            }
            if !self.cat().is_admin_of_role(me, id) {
                return Err(denied().detail(
                    "Only roles with the %s attribute and the %s option on role \"%s\" may drop this role.",
                    args!["CREATEROLE", "ADMIN", name.as_str()],
                ));
            }
            // Lock the role, so nobody can add dependencies to it while we
            // drop it (user.c DropRole, LockSharedObject).
            (self.cat()).lock_object(self.ctx.xact, 1260, id, storage::lmgr::ACCESS_EXCLUSIVE)?;
            // Memberships go first (stock deletes them before the check).
            let gone: Vec<Oid> = self
                .cat()
                .rows
                .auth_members
                .iter()
                .filter(|m| m.roleid == id || m.member == id)
                .map(|m| m.oid)
                .collect();
            for g in gone {
                let snap = self.cat().delete_auth_member(self.ctx.xact, g)?;
                self.cur = Some(snap);
            }
            self.cci()?;
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        for id in ids {
            let name = self.role_name(id);
            let deps = self.cat().shared_dependents(self.ctx.xact, id)?;
            if !deps.is_empty() {
                return Err(error!(
                    sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                    "role \"%s\" cannot be dropped because some objects depend on it",
                    name.as_str()
                )
                .detail("%s", args![self.describe_deps(&deps)]));
            }
            let snap = self.cat().drop_role(self.ctx.xact, id)?;
            self.cur = Some(snap);
        }
        Ok(())
    }

    /// `checkSharedDependencies`'s detail text.
    fn describe_deps(&self, deps: &[catalog::ShDep]) -> String {
        let cat = self.cat();
        let here = cat.db.oid;
        let mut local: Vec<_> = deps.iter().filter(|d| d.0 == here || d.0 == 0).collect();
        local.sort_by_key(|d| (d.2, d.1, d.3 as u32, d.6));
        let mut lines: Vec<String> = Vec::new();
        for d in local {
            let Some(desc) = self.object_description(d.1, d.2, d.3) else {
                continue;
            };
            lines.push(match d.6 {
                b'o' => format!("owner of {desc}"),
                b'a' => format!("privileges for {desc}"),
                b'i' => format!("initial privileges for {desc}"),
                b'r' => format!("target of {desc}"),
                _ => format!("tablespace for {desc}"),
            });
        }
        let mut remote: Vec<(Oid, usize)> = Vec::new();
        for d in deps.iter().filter(|d| d.0 != here && d.0 != 0) {
            match remote.iter_mut().find(|r| r.0 == d.0) {
                Some(r) => r.1 += 1,
                None => remote.push((d.0, 1)),
            }
        }
        for (db, n) in remote {
            let name = cat
                .database(db)
                .map_or(db.to_string(), |d| d.datname.clone());
            lines.push(if n == 1 {
                format!("1 object in database {name}")
            } else {
                format!("{n} objects in database {name}")
            });
        }
        lines.join("\n")
    }

    /// `getObjectDescription` for the kinds that can depend on a role.
    fn object_description(&self, classid: Oid, objid: Oid, subid: i32) -> Option<String> {
        let cat = self.cat();
        let q = |s: &str| guc::quote_identifier(s, false);
        Some(match classid {
            1259 => {
                let r = cat.rel(objid)?;
                let nsp = (!cat.relation_is_visible(self.ctx.search_path, objid))
                    .then(|| cat.namespace(r.relnamespace).map(|n| n.nspname.clone()))
                    .flatten();
                let name = match nsp {
                    Some(n) => format!("{}.{}", q(&n), q(&r.relname)),
                    None => q(&r.relname),
                };
                let kind = match r.relkind {
                    b'i' | b'I' => "index",
                    b'S' => "sequence",
                    b'v' => "view",
                    b'm' => "materialized view",
                    b'c' => "composite type",
                    b'f' => "foreign table",
                    b't' => "toast table",
                    _ => "table",
                };
                if subid > 0 {
                    let col = cat.attribute(objid, subid as i16)?;
                    format!("column {} of {kind} {name}", col.attname)
                } else {
                    format!("{kind} {name}")
                }
            }
            2615 => format!("schema {}", cat.namespace(objid)?.nspname),
            1255 => {
                let p = cat.proc(objid)?;
                let kind = match p.prokind {
                    b'p' => "procedure",
                    b'a' => "aggregate",
                    _ => "function",
                };
                format!(
                    "{kind} {}",
                    crate::funccmds::format_procedure(&self.cx, objid)
                )
            }
            1247 => format!(
                "type {}",
                crate::analyze::format_type_be(cat, self.ctx.search_path, objid)
            ),
            1262 => format!("database {}", cat.database(objid)?.datname),
            3256 => {
                let p = cat.rows.policy.iter().find(|p| p.oid == objid)?;
                let t = self.object_description(1259, p.polrelid, 0)?;
                format!("policy {} on {t}", p.polname)
            }
            catalog::PG_STATISTIC_EXT => {
                cat.statext(objid)?;
                crate::statscmds::describe(&self.cx, objid).render()
            }
            catalog::PG_FOREIGN_DATA_WRAPPER => {
                format!("foreign-data wrapper {}", cat.fdw_by_oid(objid)?.fdwname)
            }
            catalog::PG_FOREIGN_SERVER => format!("server {}", cat.server_by_oid(objid)?.srvname),
            catalog::PG_EVENT_TRIGGER => {
                format!("event trigger {}", cat.event_trigger(objid)?.evtname)
            }
            catalog::PG_DEFAULT_ACL => crate::grantcmds::describe_default_acl(cat, objid).render(),
            catalog::PG_PUBLICATION => {
                format!("publication {}", cat.publication_by_oid(objid)?.pubname)
            }
            catalog::PG_SUBSCRIPTION => {
                format!("subscription {}", cat.subscription_by_oid(objid)?.subname)
            }
            catalog::PG_PARAMETER_ACL => format!(
                "parameter {}",
                cat.rows
                    .parameter_acl
                    .iter()
                    .find(|p| p.oid == objid)?
                    .parname
            ),
            catalog::PG_USER_MAPPING => {
                let u = cat.user_mapping_by_oid(objid)?;
                let name = if u.umuser == 0 {
                    "public".to_string()
                } else {
                    cat.role_name(u.umuser)
                };
                format!(
                    "user mapping for {name} on server {}",
                    cat.server_by_oid(u.umserver)?.srvname
                )
            }
            1213 => format!(
                "tablespace {}",
                cat.tablespace_by_oid(self.ctx.xact, objid).ok()??.spcname
            ),
            2612 => format!(
                "language {}",
                cat.rows.language.iter().find(|l| l.oid == objid)?.lanname
            ),
            1261 => {
                let m = cat.rows.auth_members.iter().find(|m| m.oid == objid)?;
                format!(
                    "membership of role {} in role {}",
                    cat.role_name(m.member),
                    cat.role_name(m.roleid)
                )
            }
            _ => return None,
        })
    }

    /// `check_role_membership_authorization`.
    fn check_membership_auth(&self, roleid: Oid, is_grant: bool) -> Result<()> {
        let cat = self.cat();
        let me = self.me();
        let name = self.role_name(roleid);
        if is_grant && roleid == ROLE_PG_DATABASE_OWNER {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "role \"%s\" cannot have explicit members",
                name.as_str()
            ));
        }
        let denied = |g: bool| {
            if g {
                error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to grant role \"%s\"",
                    name.as_str()
                )
            } else {
                error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to revoke role \"%s\"",
                    name.as_str()
                )
            }
        };
        if cat.is_superuser(roleid) {
            if !cat.is_superuser(me) {
                return Err(if is_grant {
                    denied(true).detail(
                        "Only roles with the %s attribute may grant roles with the %s attribute.",
                        args!["SUPERUSER", "SUPERUSER"],
                    )
                } else {
                    denied(false).detail(
                        "Only roles with the %s attribute may revoke roles with the %s attribute.",
                        args!["SUPERUSER", "SUPERUSER"],
                    )
                });
            }
        } else if !cat.has_admin_privs_of_role(me, roleid) {
            return Err(if is_grant {
                denied(true).detail(
                    "Only roles with the %s option on role \"%s\" may grant this role.",
                    args!["ADMIN", name.as_str()],
                )
            } else {
                denied(false).detail(
                    "Only roles with the %s option on role \"%s\" may revoke this role.",
                    args!["ADMIN", name.as_str()],
                )
            });
        }
        Ok(())
    }

    /// `check_role_grantor`.
    fn check_role_grantor(
        &self,
        me: Oid,
        roleid: Oid,
        grantor: Oid,
        is_grant: bool,
    ) -> Result<Oid> {
        let cat = self.cat();
        if grantor == 0 {
            if cat.is_superuser(me) {
                return Ok(BOOTSTRAP);
            }
            let g = cat.select_best_admin(me, roleid);
            if g == 0 {
                return Err(error!(sqlstate::INTERNAL_ERROR, "no possible grantors"));
            }
            return Ok(g);
        }
        let gname = self.role_name(grantor);
        if is_grant {
            if !cat.has_privs_of_role(me, grantor) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to grant privileges as role \"%s\"",
                    gname.as_str()
                )
                .detail(
                    "Only roles with privileges of role \"%s\" may grant privileges as this role.",
                    args![gname.as_str()],
                ));
            }
            if grantor != BOOTSTRAP && cat.select_best_admin(grantor, roleid) != grantor {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to grant privileges as role \"%s\"",
                    gname.as_str()
                )
                .detail(
                    "The grantor must have the %s option on role \"%s\".",
                    args!["ADMIN", self.role_name(roleid).as_str()],
                ));
            }
        } else if !cat.has_privs_of_role(me, grantor) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to revoke privileges granted by role \"%s\"", gname.as_str()
            )
            .detail(
                "Only roles with privileges of role \"%s\" may revoke privileges granted by this role.",
                args![gname.as_str()],
            ));
        }
        Ok(grantor)
    }

    /// `AddRoleMems`.
    #[allow(clippy::too_many_arguments)]
    fn add_role_mems(
        &mut self,
        me: Oid,
        rolename: &str,
        roleid: Oid,
        specs: &[RoleSpec],
        ids: &[Oid],
        grantor: Oid,
        popt: Popt,
    ) -> Result<()> {
        let grantor = self.check_role_grantor(me, roleid, grantor, true)?;
        for (spec, &mid) in specs.iter().zip(ids) {
            if mid == ROLE_PG_DATABASE_OWNER {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "role \"%s\" cannot be a member of any role",
                    self.spec_name(spec).as_str()
                ));
            }
            if self.cat().is_member_of_role_nosuper(roleid, mid) {
                return Err(error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "role \"%s\" is a member of role \"%s\"",
                    rolename,
                    self.spec_name(spec).as_str()
                ));
            }
        }
        if popt.admin && grantor != BOOTSTRAP {
            let mem: Vec<_> = self.cat().members_of(roleid).into_iter().cloned().collect();
            let mut deleted = vec![false; mem.len()];
            for &mid in ids {
                if mid == BOOTSTRAP {
                    return Err(error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "%s option cannot be granted back to your own grantor", "ADMIN"
                    ));
                }
                for i in 0..mem.len() {
                    if mem[i].member == mid {
                        plan_recursive(&mem, &mut vec![Act::Noop; mem.len()], &mut deleted, i);
                    }
                }
            }
            if !mem
                .iter()
                .enumerate()
                .any(|(i, m)| !deleted[i] && m.member == grantor && m.admin_option)
            {
                return Err(error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "%s option cannot be granted back to your own grantor", "ADMIN"
                ));
            }
        }
        for (spec, &mid) in specs.iter().zip(ids) {
            let existing = self
                .cat()
                .rows
                .auth_members
                .iter()
                .find(|m| m.roleid == roleid && m.member == mid && m.grantor == grantor)
                .cloned();
            let snap = match existing {
                Some(m) => {
                    let mut sets: Vec<(&'static str, Option<Datum>)> = Vec::new();
                    if popt.specified & SPEC_ADMIN != 0 && m.admin_option != popt.admin {
                        sets.push(("admin_option", Some(Datum::from_bool(popt.admin))));
                    }
                    if popt.specified & SPEC_INHERIT != 0 && m.inherit_option != popt.inherit {
                        sets.push(("inherit_option", Some(Datum::from_bool(popt.inherit))));
                    }
                    if popt.specified & SPEC_SET != 0 && m.set_option != popt.set {
                        sets.push(("set_option", Some(Datum::from_bool(popt.set))));
                    }
                    if sets.is_empty() {
                        self.notices.push(report!(
                            Notice,
                            sqlstate::SUCCESSFUL_COMPLETION,
                            "role \"%s\" has already been granted membership in role \"%s\" by role \"%s\"",
                            self.spec_name(spec).as_str(),
                            rolename,
                            self.role_name(grantor).as_str()
                        ));
                        continue;
                    }
                    self.cat().update_auth_member(self.ctx.xact, m.oid, sets)?
                }
                None => {
                    let inherit = if popt.specified & SPEC_INHERIT != 0 {
                        popt.inherit
                    } else {
                        self.cat().authid(mid).is_some_and(|a| a.rolinherit)
                    };
                    self.cat().insert_auth_member(
                        self.ctx.xact,
                        roleid,
                        mid,
                        grantor,
                        popt.admin,
                        inherit,
                        popt.set,
                    )?
                }
            };
            self.cur = Some(snap);
            self.cci()?;
        }
        Ok(())
    }

    /// `DelRoleMems`.
    #[allow(clippy::too_many_arguments)]
    fn del_role_mems(
        &mut self,
        me: Oid,
        rolename: &str,
        roleid: Oid,
        specs: &[RoleSpec],
        ids: &[Oid],
        grantor: Oid,
        popt: Popt,
        behavior: DropBehavior,
    ) -> Result<()> {
        let grantor = self.check_role_grantor(me, roleid, grantor, false)?;
        let mem: Vec<_> = self.cat().members_of(roleid).into_iter().cloned().collect();
        let mut acts = vec![Act::Noop; mem.len()];
        for (spec, &mid) in specs.iter().zip(ids) {
            let Some(i) = mem
                .iter()
                .position(|m| m.member == mid && m.grantor == grantor)
            else {
                self.notices.push(report!(
                    Warning,
                    sqlstate::WARNING,
                    "role \"%s\" has not been granted membership in role \"%s\" by role \"%s\"",
                    self.spec_name(spec).as_str(),
                    rolename,
                    self.role_name(grantor).as_str()
                ));
                continue;
            };
            if popt.specified & SPEC_INHERIT != 0 {
                acts[i] = Act::RemoveInherit;
            } else if popt.specified & SPEC_SET != 0 {
                acts[i] = Act::RemoveSet;
            } else {
                recursive_revoke(
                    &mem,
                    &mut acts,
                    i,
                    popt.specified & SPEC_ADMIN != 0,
                    behavior,
                )?;
            }
        }
        for (i, a) in acts.iter().enumerate() {
            let snap = match a {
                Act::Noop => continue,
                Act::Delete => self.cat().delete_auth_member(self.ctx.xact, mem[i].oid)?,
                Act::RemoveAdmin => self.cat().update_auth_member(
                    self.ctx.xact,
                    mem[i].oid,
                    vec![("admin_option", Some(Datum::from_bool(false)))],
                )?,
                Act::RemoveInherit => self.cat().update_auth_member(
                    self.ctx.xact,
                    mem[i].oid,
                    vec![("inherit_option", Some(Datum::from_bool(false)))],
                )?,
                Act::RemoveSet => self.cat().update_auth_member(
                    self.ctx.xact,
                    mem[i].oid,
                    vec![("set_option", Some(Datum::from_bool(false)))],
                )?,
            };
            self.cur = Some(snap);
        }
        Ok(())
    }

    fn grant_role(&mut self, g: &GrantRoleStmt) -> Result<()> {
        let me = self.me();
        let mut popt = Popt::new();
        for d in &g.opt {
            let name = d.defname.as_str();
            let bit = match name {
                "admin" => SPEC_ADMIN,
                "inherit" => SPEC_INHERIT,
                "set" => SPEC_SET,
                _ => {
                    return Err(self.cx.pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "unrecognized role option \"%s\"", name
                        ),
                        d.location,
                    ));
                }
            };
            popt.specified |= bit;
            let v = match &d.arg {
                Some(Node::Boolean(b)) => *b,
                _ => true,
            };
            match bit {
                SPEC_ADMIN => popt.admin = v,
                SPEC_INHERIT => popt.inherit = v,
                _ => popt.set = v,
            }
        }
        let grantor = match &g.grantor {
            Some(r) => self.spec_oid(r)?,
            None => 0,
        };
        let ids = self.spec_ids(&g.grantee_roles)?;
        for p in &g.granted_roles {
            let Some(rolename) = p.priv_name.clone().filter(|_| p.cols.is_empty()) else {
                return Err(error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "column names cannot be included in GRANT/REVOKE ROLE"
                ));
            };
            let Some(a) = self.cat().authid_by_name(&rolename) else {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "role \"%s\" does not exist",
                    rolename.as_str()
                ));
            };
            let roleid = a.oid;
            self.check_membership_auth(roleid, g.is_grant)?;
            if g.is_grant {
                self.add_role_mems(me, &rolename, roleid, &g.grantee_roles, &ids, grantor, popt)?;
            } else {
                self.del_role_mems(
                    me,
                    &rolename,
                    roleid,
                    &g.grantee_roles,
                    &ids,
                    grantor,
                    popt,
                    g.behavior,
                )?;
            }
        }
        Ok(())
    }
}

impl St<'_, '_> {
    /// The shared dependencies on `role` that live in this database or
    /// in the shared catalogs.
    fn local_deps(&self, role: Oid) -> Result<Vec<catalog::ShDep>> {
        let here = self.cat().db.oid;
        Ok(self
            .cat()
            .shared_dependents(self.ctx.xact, role)?
            .into_iter()
            .filter(|d| d.0 == here || d.0 == 0)
            .collect())
    }

    fn pinned_error(&self, role: Oid, drop: bool) -> PgError {
        let desc = format!("role {}", self.role_name(role));
        if drop {
            error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop objects owned by %s because they are required by the database system",
                desc.as_str()
            )
        } else {
            error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot reassign ownership of objects owned by %s because they are required by the database system",
                desc.as_str()
            )
        }
    }

    /// `DropOwnedObjects` / `shdepDropOwned`.
    fn drop_owned(&mut self, s: &parser::ast::DropOwnedStmt) -> Result<()> {
        let me = self.me();
        let ids = self.spec_ids(&s.roles)?;
        for &r in &ids {
            if !self.cat().has_privs_of_role(me, r) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to drop objects"
                )
                .detail(
                    "Only roles with privileges of role \"%s\" may drop objects owned by it.",
                    args![self.role_name(r).as_str()],
                ));
            }
        }
        let mut members: Vec<Oid> = Vec::new();
        let mut tables: Vec<Oid> = Vec::new();
        let mut doomed_pols: Vec<Oid> = Vec::new();
        let mut foreign: Vec<catalog::ObjAddr> = Vec::new();
        let mut large_objects: Vec<Oid> = Vec::new();
        for &r in &ids {
            if CatalogSnapshot::role_is_pinned(r) {
                return Err(self.pinned_error(r, true));
            }
            let mut targets: Vec<(Oid, Oid)> = Vec::new();
            for d in self.local_deps(r)? {
                match (d.6, d.1) {
                    (_, 1261) => {
                        // shdepDropOwned: AcquireDeletionLock, then recheck
                        // (ours: a wait retries the statement)
                        (self.cat()).acquire_deletion_lock(self.ctx.xact, (1261, d.2, 0))?;
                        if !members.contains(&d.2) {
                            members.push(d.2);
                        }
                    }
                    (b'a', c) => {
                        // Lock tablespaces before updating their catalog tuple.
                        if c == 1213 {
                            (self.cat()).lock_object(self.ctx.xact, c, d.2, ACCESS_SHARE)?;
                        }
                        if !targets.contains(&(c, d.2)) {
                            targets.push((c, d.2));
                        }
                    }
                    (b'o', 1259) => {
                        if !tables.contains(&d.2) {
                            tables.push(d.2);
                        }
                    }
                    (b'r', catalog::PG_POLICY) => {
                        if !self.remove_role_from_policy(r, d.2)? && !doomed_pols.contains(&d.2) {
                            doomed_pols.push(d.2);
                        }
                    }
                    (
                        b'o',
                        c @ (catalog::PG_FOREIGN_DATA_WRAPPER
                        | catalog::PG_FOREIGN_SERVER
                        | catalog::PG_USER_MAPPING
                        | catalog::PG_EVENT_TRIGGER
                        | catalog::PG_NAMESPACE_RELID
                        | catalog::PG_DEFAULT_ACL
                        | catalog::PG_STATISTIC_EXT
                        | catalog::PG_PUBLICATION
                        | catalog::PG_TYPE_RELID
                        | catalog::PG_PROC_RELID
                        | catalog::PG_COLLATION
                        | catalog::PG_CONVERSION
                        | catalog::PG_OPERATOR
                        | catalog::PG_OPCLASS
                        | catalog::PG_OPFAMILY
                        | catalog::PG_TS_DICT
                        | catalog::PG_TS_PARSER
                        | catalog::PG_TS_CONFIG
                        | catalog::PG_TS_TEMPLATE),
                    ) => {
                        if !foreign.contains(&(c, d.2, 0)) {
                            foreign.push((c, d.2, 0));
                        }
                    }
                    // shared objects are not dropped here
                    // (tablespaces and databases too: dbid is not ours)
                    (b'o', catalog::PG_SUBSCRIPTION | 1213 | 1262) => {}
                    (b'o', catalog::PG_LARGEOBJECT) => {
                        if !large_objects.contains(&d.2) {
                            large_objects.push(d.2);
                        }
                    }
                    (b'o', _) => {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "DROP OWNED of this kind of object is not supported yet"
                        ));
                    }
                    // SHARED_DEPENDENCY_INITACL
                    (b'i', c) => {
                        (self.cat()).remove_role_from_init_priv(self.ctx.xact, r, c, d.2, d.3)?;
                    }
                    _ => {}
                }
            }
            let (defs, targets): (Vec<_>, Vec<_>) = targets
                .into_iter()
                .partition(|t| t.0 == catalog::PG_DEFAULT_ACL);
            for (_, id) in defs {
                let cx = Cx {
                    cat: self.cat(),
                    sp: self.ctx.search_path,
                    dt: self.ctx.dt,
                    sql: self.cx.sql,
                    params: None,
                    warnings: Default::default(),
                    opened: Default::default(),
                };
                let mut n = Vec::new();
                let snap = crate::grantcmds::remove_role_from_default_acl(
                    &cx,
                    self.ctx,
                    self.cat(),
                    r,
                    id,
                    &mut n,
                )?;
                self.notices.extend(n);
                if let Some(snap) = snap {
                    self.cur = Some(snap);
                }
            }
            if !targets.is_empty() {
                let mut n = Vec::new();
                let snap =
                    crate::grantcmds::revoke_role_from_objects(self.ctx, r, &targets, &mut n)?;
                self.notices.extend(n);
                self.cur = Some(snap);
                self.cci()?;
            }
        }
        for m in members {
            let snap = self.cat().delete_auth_member(self.ctx.xact, m)?;
            self.cur = Some(snap);
        }
        if !doomed_pols.is_empty() {
            let snap = self.cat().drop_policies(self.ctx.xact, &doomed_pols)?;
            self.cur = Some(snap);
            self.cci()?;
        }
        // shdepDropOwned: one performMultipleDeletions over everything owned
        for lo in large_objects {
            self.cat().lo_drop(self.ctx.xact, lo)?;
        }
        for t in tables {
            if self.cat().rel(t).is_some() {
                foreign.push((1259, t, 0));
            }
        }
        if !foreign.is_empty() {
            let cx = Cx {
                cat: self.cat(),
                sp: self.ctx.search_path,
                dt: self.ctx.dt,
                sql: self.cx.sql,
                params: None,
                warnings: Default::default(),
                opened: Default::default(),
            };
            let mut notices = Vec::new();
            let snap = crate::typecmds::perform_deletion(
                &cx,
                self.ctx,
                &foreign,
                s.behavior == DropBehavior::Cascade,
                &mut notices,
            )?;
            self.notices.extend(notices);
            self.cur = Some(snap);
        }
        Ok(())
    }

    /// `RemoveRoleFromObjectPolicy`: false if no role would remain (the
    /// policy goes instead).
    fn remove_role_from_policy(&mut self, role: Oid, pol: Oid) -> Result<bool> {
        let cat = self.cat();
        let Some(p) = cat.rows.policy.iter().find(|p| p.oid == pol).cloned() else {
            return Ok(true);
        };
        let rel = cat.rel(p.polrelid).cloned();
        let owner = rel.as_ref().map_or(0, |r| r.relowner);
        if !(self.ctx.superuser || cat.has_privs_of_role(self.me(), owner)) {
            self.notices.push(PgError::new(
                errors::Severity::Warning,
                sqlstate::WARNING_PRIVILEGE_NOT_REVOKED,
                "role \"%s\" could not be removed from policy \"%s\" for table \"%s\"",
                args![
                    self.role_name(role).as_str(),
                    p.polname.as_str(),
                    rel.map_or(String::new(), |r| r.relname).as_str()
                ],
            ));
            return Ok(true);
        }
        let left: Vec<Oid> = p.polroles.iter().copied().filter(|&r| r != role).collect();
        if left.is_empty() {
            return Ok(false);
        }
        let snap = cat.remove_policy_role(self.ctx.xact, pol, &left)?;
        self.cur = Some(snap);
        self.cci()?;
        Ok(true)
    }

    /// `ReassignOwnedObjects` / `shdepReassignOwned`.
    fn reassign_owned(&mut self, s: &parser::ast::ReassignOwnedStmt) -> Result<()> {
        let me = self.me();
        let ids = self.spec_ids(&s.roles)?;
        for &r in &ids {
            if !self.cat().has_privs_of_role(me, r) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "permission denied to reassign objects"
                )
                .detail(
                    "Only roles with privileges of role \"%s\" may reassign objects owned by it.",
                    args![self.role_name(r).as_str()],
                ));
            }
        }
        let newrole = self.spec_oid(&s.newrole)?;
        if !self.cat().member_can_set_role(me, newrole) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be able to SET ROLE \"%s\"",
                self.role_name(newrole).as_str()
            ));
        }
        for r in ids {
            if CatalogSnapshot::role_is_pinned(r) {
                return Err(self.pinned_error(r, false));
            }
            for d in self.local_deps(r)? {
                // shdepReassignOwned_InitAcl
                if d.6 == b'i' {
                    (self.cat()).replace_role_in_init_priv(
                        self.ctx.xact,
                        r,
                        newrole,
                        d.1,
                        d.2,
                        d.3,
                    )?;
                    continue;
                }
                if d.6 != b'o' {
                    continue;
                }
                // shdepReassignOwned_Owner: AlterDatabaseOwner
                if d.1 == catalog::PG_DATABASE_RELID {
                    let name = self.cat().database(d.2).map(|x| x.datname.clone());
                    if let Some(name) = name {
                        let (me, su) = (self.me(), self.superuser());
                        self.cat()
                            .change_database_owner(self.ctx.xact, &name, newrole, me, su)?;
                        self.cci()?;
                    }
                    continue;
                }
                // Lock tablespaces before updating their catalog tuple.
                if d.1 == 1213 {
                    self.cat()
                        .lock_object(self.ctx.xact, 1213, d.2, ACCESS_SHARE)?;
                    if let Some(spc) = self.cat().tablespace_by_oid(self.ctx.xact, d.2)? {
                        self.cat()
                            .change_tablespace_owner(self.ctx.xact, &spc, newrole)?;
                    }
                    continue;
                }
                let snap = match d.1 {
                    1259 => match self.cat().rel(d.2).map(|c| c.relkind) {
                        Some(b'i' | b'I' | b't') | None => continue,
                        Some(_) => self.cat().change_owner(self.ctx.xact, d.2, newrole)?,
                    },
                    2615 => self
                        .cat()
                        .change_namespace_owner(self.ctx.xact, d.2, newrole)?,
                    c @ (catalog::PG_FOREIGN_DATA_WRAPPER | catalog::PG_FOREIGN_SERVER) => self
                        .cat()
                        .foreign_set_owner(self.ctx.xact, c, d.2, newrole)?,
                    // AlterSubscriptionOwner_oid: only this database's
                    // subscriptions (their objects live in it)
                    catalog::PG_SUBSCRIPTION
                        if !(self.cat().subscription_by_oid(d.2))
                            .is_some_and(|s| s.subdbid == self.cat().db.oid) =>
                    {
                        continue;
                    }
                    c @ (catalog::PG_PUBLICATION | catalog::PG_SUBSCRIPTION) => self
                        .cat()
                        .pubsub_set_owner(self.ctx.xact, c, d.2, newrole)?,
                    1255 => self.cat().alter_proc(
                        self.ctx.xact,
                        d.2,
                        &vec![("proowner", Some(Datum::from_oid(newrole)))],
                    )?,
                    catalog::PG_TYPE_RELID => {
                        self.cat().set_type_owner(self.ctx.xact, d.2, newrole)?
                    }
                    catalog::PG_EXTENSION => {
                        self.cat()
                            .change_extension_owner(self.ctx.xact, d.2, newrole)?
                    }
                    catalog::PG_STATISTIC_EXT => self.cat().alter_statext(
                        self.ctx.xact,
                        d.2,
                        &vec![("stxowner", Some(Datum::from_oid(newrole)))],
                    )?,
                    _ => continue,
                };
                self.cur = Some(snap);
                self.cci()?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Noop,
    Delete,
    RemoveAdmin,
    RemoveInherit,
    RemoveSet,
}

/// `plan_recursive_revoke` (cascading), recording deletions in `deleted`.
fn plan_recursive(
    mem: &[catalog::PgAuthMembers],
    acts: &mut [Act],
    deleted: &mut [bool],
    i: usize,
) {
    let _ = recursive_revoke(mem, acts, i, false, DropBehavior::Cascade);
    for (j, a) in acts.iter().enumerate() {
        if *a == Act::Delete {
            deleted[j] = true;
        }
    }
}

/// `plan_recursive_revoke`.
fn recursive_revoke(
    mem: &[catalog::PgAuthMembers],
    acts: &mut [Act],
    i: usize,
    admin_only: bool,
    behavior: DropBehavior,
) -> Result<()> {
    if acts[i] == Act::Delete || (acts[i] == Act::RemoveAdmin && admin_only) {
        return Ok(());
    }
    if !admin_only {
        acts[i] = Act::Delete;
        if !mem[i].admin_option {
            return Ok(());
        }
    } else {
        if !mem[i].admin_option {
            return Ok(());
        }
        acts[i] = Act::RemoveAdmin;
    }
    if mem
        .iter()
        .enumerate()
        .any(|(j, m)| m.member == mem[i].member && m.admin_option && acts[j] == Act::Noop)
    {
        return Ok(());
    }
    for j in 0..mem.len() {
        if mem[j].grantor == mem[i].member && acts[j] != Act::Delete {
            if behavior == DropBehavior::Restrict {
                return Err(error!(
                    sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                    "dependent privileges exist"
                )
                .hint("Use CASCADE to revoke them too.", args![]));
            }
            recursive_revoke(mem, acts, j, false, behavior)?;
        }
    }
    Ok(())
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let t = tag(stmt);
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            match stmt {
                Stmt::CreateRole(_) => "CREATE ROLE",
                Stmt::AlterOwner(_) => "ALTER DATABASE",
                Stmt::AlterRole(_) | Stmt::Rename(_) => "ALTER ROLE",
                Stmt::DropRole(_) => "DROP ROLE",
                Stmt::DropOwned(_) => "DROP OWNED",
                Stmt::ReassignOwned(_) => "REASSIGN OWNED",
                Stmt::GrantRole(g) if g.is_grant => "GRANT ROLE",
                _ => "REVOKE ROLE",
            }
        ));
    }
    let mut st = St {
        ctx,
        cx: Cx {
            cat: ctx.catalog,
            sp: ctx.search_path,
            dt: ctx.dt,
            sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
        },
        cur: None,
        notices: Vec::new(),
    };
    match stmt {
        Stmt::CreateRole(c) => st.create_role(c)?,
        Stmt::AlterRole(a) => st.alter_role(a)?,
        Stmt::DropRole(d) => st.drop_roles(d)?,
        Stmt::GrantRole(g) => st.grant_role(g)?,
        Stmt::DropOwned(d) => st.drop_owned(d)?,
        Stmt::ReassignOwned(r) => st.reassign_owned(r)?,
        Stmt::Rename(r) => st.rename_role(r.subname.as_deref().unwrap_or_default(), &r.newname)?,
        Stmt::AlterOwner(a) => {
            // AlterDatabaseOwner
            let new_owner = st.spec_oid(&a.newowner)?;
            let dbname = match &a.object {
                Some(parser::ast::Node::String(s)) => s.as_str(),
                _ => "",
            };
            ctx.catalog.change_database_owner(
                ctx.xact,
                dbname,
                new_owner,
                ctx.role,
                ctx.superuser,
            )?;
            // pg_database is cached in the snapshot: show the new owner
            // (pg_database_owner membership follows datdba) at once.
            // ponytail: the cached datacl keeps the old owner's entries
            let mut rows = ctx.catalog.rows.clone();
            if let Some(d) = rows.database.iter_mut().find(|d| d.datname == dbname) {
                d.datdba = new_owner;
            }
            st.cur = Some(catalog::CatalogSnapshot::new(ctx.catalog.db, rows));
        }
        _ => unreachable!(),
    }
    Ok(UtilityResult {
        tag: t.into(),
        catalog: st.cur,
        notices: st.notices,
        rows: None,
    })
}
