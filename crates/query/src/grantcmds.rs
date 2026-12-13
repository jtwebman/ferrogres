//! GRANT and REVOKE on objects (src/backend/catalog/aclchk.c
//! `ExecuteGrantStmt`, `ExecGrant_Relation`, `ExecGrant_Attribute`,
//! `ExecGrant_common`, `restrict_and_check_grant`).
//!
//! Every object kind, large objects and parameters (`ExecGrant_Parameter`,
//! rows in pg_parameter_acl) included, and ALTER DEFAULT PRIVILEGES.

use crate::QueryCtx;
use crate::aclchk::aclcheck_error;
use crate::analyze::Cx;
use crate::utility::UtilityResult;
use catalog::{
    ACL_ALL_RIGHTS_COLUMN, ACL_ALL_RIGHTS_FUNCTION, ACL_ALL_RIGHTS_RELATION, ACL_ALL_RIGHTS_SCHEMA,
    ACL_ALL_RIGHTS_SEQUENCE, ACL_ALL_RIGHTS_TYPE, ACL_ID_PUBLIC, ACL_USAGE, Acl, AclKind, AclMode,
    Behavior, CatalogSnapshot, MaskHow, PG_ATTRIBUTE_RELID, PG_CLASS_RELID, PG_DATABASE_RELID,
    PG_LANGUAGE_RELID, PG_NAMESPACE_RELID, PG_PROC_RELID, PG_TYPE_RELID, acl_default,
    grant_option_for, option_to_privs,
};
use errors::{PgError, Result, error, report, sqlstate};
use parser::ast::{
    AccessPriv, DropBehavior, GrantStmt, GrantTargetType, Node, ObjectType, RoleSpec, RoleSpecType,
    Stmt,
};
use std::collections::HashMap;
use storage::Oid;

pub fn handles(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::AlterDefaultPrivileges(_))
        || matches!(stmt, Stmt::Grant(g) if g.targtype != GrantTargetType::Defaults)
}

pub fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::AlterDefaultPrivileges(_) => "ALTER DEFAULT PRIVILEGES",
        Stmt::Grant(g) if g.is_grant => "GRANT",
        _ => "REVOKE",
    }
}

/// `get_rolespec_oid` (PUBLIC isn't allowed).
pub fn rolespec_oid(ctx: &QueryCtx, r: &RoleSpec, missing_ok: bool) -> Result<Oid> {
    match r.roletype {
        RoleSpecType::CString => {
            let n = r.rolename.as_deref().unwrap_or_default();
            match ctx.catalog.authid_by_name(n) {
                Some(a) => Ok(a.oid),
                None if missing_ok => Ok(0),
                None => Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "role \"%s\" does not exist", n
                )),
            }
        }
        RoleSpecType::CurrentRole | RoleSpecType::CurrentUser => Ok(ctx.role),
        RoleSpecType::SessionUser => Ok(session_user_oid(ctx)),
        RoleSpecType::Public => Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "role \"%s\" does not exist", "public"
        )),
    }
}

/// `GetSessionUserId`.
pub fn session_user_oid(ctx: &QueryCtx) -> Oid {
    let name = ctx.guc.guc().str("session_authorization").to_string();
    ctx.catalog.authid_by_name(&name).map_or(0, |a| a.oid)
}

fn privilege_mask(name: &str) -> Result<AclMode> {
    use catalog::*;
    Ok(match name {
        "insert" => ACL_INSERT,
        "select" => ACL_SELECT,
        "update" => ACL_UPDATE,
        "delete" => ACL_DELETE,
        "truncate" => ACL_TRUNCATE,
        "references" => ACL_REFERENCES,
        "trigger" => ACL_TRIGGER,
        "execute" => ACL_EXECUTE,
        "usage" => ACL_USAGE,
        "create" => ACL_CREATE,
        "temporary" | "temp" => ACL_CREATE_TEMP,
        "connect" => ACL_CONNECT,
        "set" => ACL_SET,
        "alter system" => ACL_ALTER_SYSTEM,
        "maintain" => ACL_MAINTAIN,
        _ => {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "unrecognized privilege type \"%s\"", name
            ));
        }
    })
}

/// `privilege_to_string` of a single privilege.
fn privilege_name(p: AclMode) -> &'static str {
    use catalog::*;
    match p {
        ACL_INSERT => "INSERT",
        ACL_SELECT => "SELECT",
        ACL_UPDATE => "UPDATE",
        ACL_DELETE => "DELETE",
        ACL_TRUNCATE => "TRUNCATE",
        ACL_REFERENCES => "REFERENCES",
        ACL_TRIGGER => "TRIGGER",
        ACL_EXECUTE => "EXECUTE",
        ACL_USAGE => "USAGE",
        ACL_CREATE => "CREATE",
        ACL_CREATE_TEMP => "TEMP",
        ACL_CONNECT => "CONNECT",
        ACL_SET => "SET",
        ACL_ALTER_SYSTEM => "ALTER SYSTEM",
        _ => "MAINTAIN",
    }
}

pub(crate) fn rv_relid(cx: &Cx, rv: &parser::ast::RangeVar) -> Result<Oid> {
    match cx.cat.range_var_get_relid(
        cx.sp,
        rv.catalogname.as_deref(),
        rv.schemaname.as_deref(),
        &rv.relname,
        true,
    )? {
        Some(o) => Ok(o),
        None => Err(match &rv.schemaname {
            Some(s) => error!(
                sqlstate::UNDEFINED_TABLE,
                "relation \"%s.%s\" does not exist", s, &rv.relname
            ),
            None => error!(
                sqlstate::UNDEFINED_TABLE,
                "relation \"%s\" does not exist", &rv.relname
            ),
        }),
    }
}

fn node_string(n: &Node) -> &str {
    match n {
        Node::String(s) => s,
        _ => "",
    }
}

fn not_supported(what: &str) -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "GRANT/REVOKE on %s is not supported yet", what
    )
}

/// `objectNamesToOids` / `objectsInSchemaToOids`.
fn target_oids(cx: &Cx, g: &GrantStmt) -> Result<Vec<Oid>> {
    let cat = cx.cat;
    let mut out = Vec::new();
    if g.targtype == GrantTargetType::AllInSchema {
        for n in &g.objects {
            let nsp = cat
                .lookup_explicit_namespace(cx.sp, node_string(n), false)?
                .unwrap();
            match g.objtype {
                ObjectType::Table => out.extend(
                    cat.rows
                        .class
                        .iter()
                        .filter(|c| {
                            c.relnamespace == nsp
                                && matches!(c.relkind, b'r' | b'v' | b'm' | b'f' | b'p')
                        })
                        .map(|c| c.oid),
                ),
                ObjectType::Sequence => out.extend(
                    cat.rows
                        .class
                        .iter()
                        .filter(|c| c.relnamespace == nsp && c.relkind == b'S')
                        .map(|c| c.oid),
                ),
                ObjectType::Function | ObjectType::Procedure | ObjectType::Routine => out.extend(
                    cat.rows
                        .proc
                        .iter()
                        .filter(|p| {
                            p.pronamespace == nsp
                                && match g.objtype {
                                    ObjectType::Function => p.prokind != b'p',
                                    ObjectType::Procedure => p.prokind == b'p',
                                    _ => true,
                                }
                        })
                        .map(|p| p.oid),
                ),
                _ => return Err(not_supported("this object type")),
            }
        }
        return Ok(out);
    }
    for n in &g.objects {
        out.push(match (g.objtype, n) {
            (ObjectType::Table | ObjectType::Sequence, Node::RangeVar(rv)) => rv_relid(cx, rv)?,
            (ObjectType::Schema, n) => {
                let s = node_string(n);
                cat.get_namespace_oid(s, false)?.unwrap()
            }
            (ObjectType::Database, n) => {
                let s = node_string(n);
                match cat.database_by_name(s) {
                    Some(d) => d.oid,
                    None => {
                        return Err(error!(
                            sqlstate::UNDEFINED_DATABASE,
                            "database \"%s\" does not exist", s
                        ));
                    }
                }
            }
            (ObjectType::Language, n) => {
                let s = node_string(n);
                match cat.rows.language.iter().find(|l| l.lanname == s) {
                    Some(l) => l.oid,
                    None => {
                        return Err(error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "language \"%s\" does not exist", s
                        ));
                    }
                }
            }
            (
                ObjectType::Function | ObjectType::Procedure | ObjectType::Routine,
                Node::ObjectWithArgs(o),
            ) => crate::funccmds::lookup_func_with_args(cx, g.objtype, o, false)?.unwrap(),
            (ObjectType::Type | ObjectType::Domain, Node::List(names)) => {
                let v: Vec<&str> = names.iter().map(node_string).collect();
                let t = cat.lookup_type_name(cx.sp, &v, false, true)?;
                match t {
                    Some(t) => {
                        if g.objtype == ObjectType::Domain
                            && cat.typ(t).is_some_and(|t| t.typtype != b'd')
                        {
                            return Err(error!(
                                sqlstate::WRONG_OBJECT_TYPE,
                                "\"%s\" is not a domain",
                                crate::analyze::format_type_be(cat, cx.sp, t)
                            ));
                        }
                        t
                    }
                    None => {
                        return Err(error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "type \"%s\" does not exist",
                            v.join(".")
                        ));
                    }
                }
            }
            (ObjectType::Tablespace, _) => return Err(not_supported("tablespaces")),
            (ObjectType::Fdw, n) => match cat.fdw_by_name(node_string(n)) {
                Some(f) => f.oid,
                None => {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "foreign-data wrapper \"%s\" does not exist",
                        node_string(n)
                    ));
                }
            },
            (ObjectType::ForeignServer, n) => match cat.server_by_name(node_string(n)) {
                Some(f) => f.oid,
                None => {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "server \"%s\" does not exist",
                        node_string(n)
                    ));
                }
            },
            (ObjectType::Largeobject, _) => return Err(not_supported("large objects")),
            _ => return Err(not_supported("this object")),
        });
    }
    Ok(out)
}

struct Grant<'a, 'b> {
    ctx: &'a QueryCtx<'b>,
    is_grant: bool,
    grantor: Option<Oid>,
    grantees: Vec<Oid>,
    grant_option: bool,
    behavior: Behavior,
    all_privs: bool,
    privileges: AclMode,
    /// ACLs written by this statement (`None` = NULL), over the catalog's.
    pending: HashMap<(Oid, Oid, i16), Option<Acl>>,
    /// The owner and ACL of the large object or parameter being granted on.
    lo_acl: Option<(Oid, Acl)>,
    notices: &'a mut Vec<PgError>,
}

impl Grant<'_, '_> {
    fn cat(&self) -> &CatalogSnapshot {
        self.ctx.catalog
    }

    fn stored(&self, classid: Oid, objid: Oid, subid: i16) -> Option<Acl> {
        match self.pending.get(&(classid, objid, subid)) {
            Some(a) => a.clone(),
            None => self.cat().acl(classid, objid, subid).cloned(),
        }
    }

    /// `restrict_and_check_grant`: the privileges `grantor` may really
    /// grant or revoke here.
    #[allow(clippy::too_many_arguments)]
    fn restrict_and_check(
        &mut self,
        avail_goptions: AclMode,
        all_privs: bool,
        privileges: AclMode,
        objid: Oid,
        grantor: Oid,
        kind: AclKind,
        objname: &str,
        att: i16,
        colname: Option<&str>,
    ) -> Result<AclMode> {
        let whole = kind.all_rights();
        if avail_goptions == 0 {
            let cat = self.cat();
            let m = whole | grant_option_for(whole);
            let have = match kind {
                AclKind::Column => {
                    cat.pg_class_aclmask(objid, grantor, m, MaskHow::Any)
                        | cat.pg_attribute_aclmask(objid, att, grantor, m, MaskHow::Any)
                }
                AclKind::Table | AclKind::Sequence => {
                    cat.pg_class_aclmask(objid, grantor, m, MaskHow::Any)
                }
                AclKind::LargeObject | AclKind::Parameter => match &self.lo_acl {
                    Some((owner, acl)) => cat.aclmask(acl, grantor, *owner, m, MaskHow::Any),
                    None => 0,
                },
                _ => {
                    let class = class_of(kind);
                    cat.object_aclmask(class, objid, grantor, m, MaskHow::Any)
                        .unwrap_or(0)
                }
            };
            if have == 0 {
                return Err(match colname {
                    Some(c) => error!(
                        sqlstate::INSUFFICIENT_PRIVILEGE,
                        "permission denied for column \"%s\" of relation \"%s\"", c, objname
                    ),
                    None => aclcheck_error(objtype_of(kind), objname),
                });
            }
        }
        let this = privileges & option_to_privs(avail_goptions);
        let (none, some) = if self.is_grant {
            (
                match colname {
                    Some(c) => report!(
                        Warning,
                        sqlstate::WARNING_PRIVILEGE_NOT_GRANTED,
                        "no privileges were granted for column \"%s\" of relation \"%s\"",
                        c,
                        objname
                    ),
                    None => report!(
                        Warning,
                        sqlstate::WARNING_PRIVILEGE_NOT_GRANTED,
                        "no privileges were granted for \"%s\"",
                        objname
                    ),
                },
                match colname {
                    Some(c) => report!(
                        Warning,
                        sqlstate::WARNING_PRIVILEGE_NOT_GRANTED,
                        "not all privileges were granted for column \"%s\" of relation \"%s\"",
                        c,
                        objname
                    ),
                    None => report!(
                        Warning,
                        sqlstate::WARNING_PRIVILEGE_NOT_GRANTED,
                        "not all privileges were granted for \"%s\"",
                        objname
                    ),
                },
            )
        } else {
            (
                match colname {
                    Some(c) => report!(
                        Warning,
                        sqlstate::WARNING_PRIVILEGE_NOT_REVOKED,
                        "no privileges could be revoked for column \"%s\" of relation \"%s\"",
                        c,
                        objname
                    ),
                    None => report!(
                        Warning,
                        sqlstate::WARNING_PRIVILEGE_NOT_REVOKED,
                        "no privileges could be revoked for \"%s\"",
                        objname
                    ),
                },
                match colname {
                    Some(c) => report!(
                        Warning,
                        sqlstate::WARNING_PRIVILEGE_NOT_REVOKED,
                        "not all privileges could be revoked for column \"%s\" of relation \"%s\"",
                        c,
                        objname
                    ),
                    None => report!(
                        Warning,
                        sqlstate::WARNING_PRIVILEGE_NOT_REVOKED,
                        "not all privileges could be revoked for \"%s\"",
                        objname
                    ),
                },
            )
        };
        if this == 0 {
            self.notices.push(none);
        } else if !all_privs && this != privileges {
            self.notices.push(some);
        }
        Ok(this)
    }

    /// `recordExtensionInitPriv`: inside an extension script (or while
    /// pg_upgrade restores one's, `binary_upgrade_record_init_privs`), the
    /// new ACL is also the object's initial one.
    fn init_priv(&self, classid: Oid, objid: Oid, subid: i16, acl: Option<&Acl>) -> Result<()> {
        let upgrade = (self.ctx.xact.binary_upgrade()).is_some_and(|b| b.record_init_privs.get());
        if self.ctx.session.creating_extension.get() == 0 && !upgrade {
            return Ok(());
        }
        // pg_init_privs keys columns by their table
        let classid = if classid == PG_ATTRIBUTE_RELID {
            PG_CLASS_RELID
        } else {
            classid
        };
        let cat = self.cat();
        cat.record_ext_init_priv(self.ctx.xact, classid, objid, subid.into(), acl)
    }

    fn merge(
        &self,
        old: &[catalog::AclItem],
        privileges: AclMode,
        grantor: Oid,
        owner: Oid,
    ) -> Result<Acl> {
        self.cat().merge_acl_with_grant(
            old,
            self.is_grant,
            self.grant_option,
            self.behavior,
            &self.grantees,
            privileges,
            grantor,
            owner,
        )
    }

    /// `ExecGrant_common` for one object.
    fn common(&mut self, classid: Oid, objid: Oid, default_privs: AclMode) -> Result<()> {
        let cat = self.ctx.catalog;
        let privileges = if self.all_privs && self.privileges == 0 {
            default_privs
        } else {
            self.privileges
        };
        let Some(owner) = cat.object_owner(classid, objid) else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for object %u", objid
            ));
        };
        let kind = cat.acl_kind_of(classid, objid).unwrap();
        // SearchSysCacheLocked1: the row's latest ACL, locked
        let x = self.ctx.xact;
        let Some((tid, stored)) = cat.lock_acl_row(x, classid, objid)? else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for object %u", objid
            ));
        };
        let old = stored.clone().unwrap_or_else(|| acl_default(kind, owner));
        let (grantor, avail) =
            cat.select_best_grantor(self.ctx.role, self.grantor, privileges, &old, owner)?;
        let name = object_name(cat, classid, objid);
        let this = self.restrict_and_check(
            avail,
            self.all_privs,
            privileges,
            objid,
            grantor,
            kind,
            &name,
            0,
            None,
        )?;
        let new = self.merge(&old, this, grantor, owner)?;
        cat.write_acl(x, classid, objid, 0, owner, stored.as_ref(), Some(&new))?;
        cat.unlock_acl_row(x, classid, tid)?;
        self.init_priv(classid, objid, 0, Some(&new))?;
        self.pending.insert((classid, objid, 0), Some(new));
        self.ctx.xact.command_counter_increment()
    }

    /// `ExecGrant_Tablespace`: the owner comes from the `pg_tablespace` row.
    fn tablespace(&mut self, spc: Oid) -> Result<()> {
        let (cat, x) = (self.ctx.catalog, self.ctx.xact);
        let t = cat.tablespace_by_oid(x, spc)?.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for tablespace %u", spc
            )
        })?;
        let privileges = if self.all_privs && self.privileges == 0 {
            catalog::ACL_ALL_RIGHTS_TABLESPACE
        } else {
            self.privileges
        };
        let class = catalog::PG_TABLESPACE_RELID;
        let stored = self.stored(class, spc, 0);
        let old = stored
            .clone()
            .unwrap_or_else(|| acl_default(AclKind::Tablespace, t.spcowner));
        let (grantor, avail) =
            cat.select_best_grantor(self.ctx.role, self.grantor, privileges, &old, t.spcowner)?;
        let this = self.restrict_and_check(
            avail,
            self.all_privs,
            privileges,
            spc,
            grantor,
            AclKind::Tablespace,
            &t.spcname,
            0,
            None,
        )?;
        let new = self.merge(&old, this, grantor, t.spcowner)?;
        cat.write_acl(x, class, spc, 0, t.spcowner, stored.as_ref(), Some(&new))?;
        self.init_priv(class, spc, 0, Some(&new))?;
        self.pending.insert((class, spc, 0), Some(new));
        x.command_counter_increment()
    }

    /// `ExecGrant_Largeobject`: the ACL lives in `pg_largeobject_metadata`,
    /// read from the heap, not the catalog snapshot.
    fn large_object(&mut self, loid: Oid) -> Result<()> {
        let (cat, x) = (self.ctx.catalog, self.ctx.xact);
        let m = cat.lo_meta(x, &x.snapshot(), loid)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "large object %u does not exist", loid
            )
        })?;
        let privileges = if self.all_privs && self.privileges == 0 {
            catalog::ACL_SELECT | catalog::ACL_UPDATE
        } else {
            self.privileges
        };
        let old = (m.acl.clone()).unwrap_or_else(|| acl_default(AclKind::LargeObject, m.owner));
        let (grantor, avail) =
            cat.select_best_grantor(self.ctx.role, self.grantor, privileges, &old, m.owner)?;
        let name = format!("large object {loid}");
        self.lo_acl = Some((m.owner, old.clone()));
        let this = self.restrict_and_check(
            avail,
            self.all_privs,
            privileges,
            loid,
            grantor,
            AclKind::LargeObject,
            &name,
            0,
            None,
        )?;
        let new = self.merge(&old, this, grantor, m.owner)?;
        cat.lo_set_acl(x, loid, m.owner, m.acl.as_ref(), Some(&new))?;
        self.init_priv(2613, loid, 0, Some(&new))?;
        x.command_counter_increment()
    }

    /// `ExecGrant_Parameter`: parameters belong to the bootstrap superuser;
    /// an ACL back to the default drops the row.
    fn parameter(&mut self, id: Oid) -> Result<()> {
        let (cat, x) = (self.ctx.catalog, self.ctx.xact);
        let Some((_, parname, stored)) = (cat.parameter_acls(x)?.into_iter()).find(|r| r.0 == id)
        else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for parameter ACL %u", id
            ));
        };
        let owner = 10; // BOOTSTRAP_SUPERUSERID
        let privileges = if self.all_privs && self.privileges == 0 {
            catalog::ACL_ALL_RIGHTS_PARAMETER
        } else {
            self.privileges
        };
        let default = acl_default(AclKind::Parameter, owner);
        let old = stored.clone().unwrap_or_else(|| default.clone());
        let (grantor, avail) =
            cat.select_best_grantor(self.ctx.role, self.grantor, privileges, &old, owner)?;
        self.lo_acl = Some((owner, old.clone()));
        let this = self.restrict_and_check(
            avail,
            self.all_privs,
            privileges,
            id,
            grantor,
            AclKind::Parameter,
            &parname,
            0,
            None,
        )?;
        let new = self.merge(&old, this, grantor, owner)?;
        let row = (new != default).then(|| new.clone());
        cat.set_parameter_acl(x, id, stored.as_ref(), row.as_ref())?;
        self.init_priv(catalog::PG_PARAMETER_ACL, id, 0, Some(&new))?;
        x.command_counter_increment()
    }

    /// `ExecGrant_Attribute`.
    fn attribute(
        &mut self,
        relid: Oid,
        relname: &str,
        attnum: i16,
        owner: Oid,
        col_privileges: AclMode,
        old_rel_acl: &Acl,
    ) -> Result<()> {
        let cat = self.ctx.catalog;
        let colname = cat
            .attribute(relid, attnum)
            .map(|a| a.attname.clone())
            .unwrap_or_default();
        let stored = self.stored(PG_ATTRIBUTE_RELID, relid, attnum);
        let old = stored
            .clone()
            .unwrap_or_else(|| acl_default(AclKind::Column, owner));
        let mut merged = old_rel_acl.clone();
        merged.extend(old.iter().copied());
        let (grantor, avail) =
            cat.select_best_grantor(self.ctx.role, self.grantor, col_privileges, &merged, owner)?;
        let this = self.restrict_and_check(
            avail,
            col_privileges == ACL_ALL_RIGHTS_COLUMN,
            col_privileges,
            relid,
            grantor,
            AclKind::Column,
            relname,
            attnum,
            Some(&colname),
        )?;
        let new = self.merge(&old, this, grantor, owner)?;
        let new_opt = (!new.is_empty()).then_some(new);
        if new_opt.is_some() || stored.is_some() {
            cat.write_acl(
                self.ctx.xact,
                PG_ATTRIBUTE_RELID,
                relid,
                attnum,
                owner,
                stored.as_ref(),
                new_opt.as_ref(),
            )?;
            self.init_priv(PG_ATTRIBUTE_RELID, relid, attnum, new_opt.as_ref())?;
            self.pending
                .insert((PG_ATTRIBUTE_RELID, relid, attnum), new_opt);
        }
        Ok(())
    }

    /// `ExecGrant_Relation` for one relation.
    fn relation(
        &mut self,
        relid: Oid,
        objtype: ObjectType,
        col_privs: &[AccessPriv],
    ) -> Result<()> {
        let (cat, x) = (self.ctx.catalog, self.ctx.xact);
        // SearchSysCacheLocked1: the row's latest ACL, locked
        let locked = cat.lock_acl_row(x, PG_CLASS_RELID, relid)?;
        let (Some(c), Some((tid, stored))) = (cat.rel(relid), locked) else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for relation %u", relid
            ));
        };
        let relname = c.relname.clone();
        if matches!(c.relkind, b'i' | b'I') {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is an index",
                relname.as_str()
            ));
        }
        if c.relkind == b'c' {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is a composite type",
                relname.as_str()
            ));
        }
        if objtype == ObjectType::Sequence && c.relkind != b'S' {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a sequence",
                relname.as_str()
            ));
        }
        let is_seq = c.relkind == b'S';
        let mut this = if self.all_privs && self.privileges == 0 {
            if is_seq {
                ACL_ALL_RIGHTS_SEQUENCE
            } else {
                ACL_ALL_RIGHTS_RELATION
            }
        } else {
            self.privileges
        };
        if objtype == ObjectType::Table {
            if is_seq {
                if this & !ACL_ALL_RIGHTS_SEQUENCE != 0 {
                    self.notices.push(report!(
                        Warning,
                        sqlstate::INVALID_GRANT_OPERATION,
                        "sequence \"%s\" only supports USAGE, SELECT, and UPDATE privileges",
                        relname.as_str()
                    ));
                    this &= ACL_ALL_RIGHTS_SEQUENCE;
                }
            } else if this & !ACL_ALL_RIGHTS_RELATION != 0 {
                return Err(error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "invalid privilege type %s for table", "USAGE"
                ));
            }
        }
        let mut col_priv: HashMap<i16, AclMode> = HashMap::new();
        let mut have_col = false;
        let expand_all = |this: AclMode, m: &mut HashMap<i16, AclMode>| {
            for a in cat.attributes(relid) {
                if a.attnum == 0 || a.attisdropped || (c.relkind == b'v' && a.attnum < 0) {
                    continue;
                }
                *m.entry(a.attnum).or_default() |= this;
            }
        };
        if !self.is_grant && this & ACL_ALL_RIGHTS_COLUMN != 0 {
            expand_all(this & ACL_ALL_RIGHTS_COLUMN, &mut col_priv);
            have_col = true;
        }
        let owner = c.relowner;
        let kind = if is_seq {
            AclKind::Sequence
        } else {
            AclKind::Table
        };
        let old = stored.clone().unwrap_or_else(|| acl_default(kind, owner));
        let old_rel_acl = old.clone();
        if this != 0 {
            let (grantor, avail) =
                cat.select_best_grantor(self.ctx.role, self.grantor, this, &old, owner)?;
            let t = self.restrict_and_check(
                avail,
                self.all_privs,
                this,
                relid,
                grantor,
                kind,
                &relname,
                0,
                None,
            )?;
            let new = self.merge(&old, t, grantor, owner)?;
            cat.write_acl(
                x,
                PG_CLASS_RELID,
                relid,
                0,
                owner,
                stored.as_ref(),
                Some(&new),
            )?;
            self.init_priv(PG_CLASS_RELID, relid, 0, Some(&new))?;
            self.pending.insert((PG_CLASS_RELID, relid, 0), Some(new));
        }
        cat.unlock_acl_row(x, PG_CLASS_RELID, tid)?;
        for cp in col_privs {
            let mut this = match &cp.priv_name {
                None => ACL_ALL_RIGHTS_COLUMN,
                Some(n) => privilege_mask(n)?,
            };
            if this & !ACL_ALL_RIGHTS_COLUMN != 0 {
                return Err(error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "invalid privilege type %s for column",
                    privilege_name(this)
                ));
            }
            if is_seq && this & !catalog::ACL_SELECT != 0 {
                self.notices.push(report!(
                    Warning,
                    sqlstate::INVALID_GRANT_OPERATION,
                    "sequence \"%s\" only supports SELECT column privileges",
                    relname.as_str()
                ));
                this &= catalog::ACL_SELECT;
            }
            for col in &cp.cols {
                let Some(a) = cat.attribute_by_name(relid, col) else {
                    return Err(error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "column \"%s\" of relation \"%s\" does not exist",
                        col.as_str(),
                        relname.as_str()
                    ));
                };
                *col_priv.entry(a.attnum).or_default() |= this;
            }
            have_col = true;
        }
        if have_col {
            let mut atts: Vec<(i16, AclMode)> = col_priv.into_iter().collect();
            atts.sort();
            for (attnum, p) in atts {
                if p != 0 {
                    self.attribute(relid, &relname, attnum, owner, p, &old_rel_acl)?;
                }
            }
        }
        self.ctx.xact.command_counter_increment()
    }
}

fn class_of(kind: AclKind) -> Oid {
    match kind {
        AclKind::Schema => PG_NAMESPACE_RELID,
        AclKind::Database => PG_DATABASE_RELID,
        AclKind::Tablespace => catalog::PG_TABLESPACE_RELID,
        AclKind::Function => PG_PROC_RELID,
        AclKind::Language => PG_LANGUAGE_RELID,
        AclKind::Type => PG_TYPE_RELID,
        AclKind::Fdw => catalog::PG_FDW_RELID,
        AclKind::ForeignServer => catalog::PG_FOREIGN_SERVER_RELID,
        _ => PG_CLASS_RELID,
    }
}

fn objtype_of(kind: AclKind) -> ObjectType {
    match kind {
        AclKind::Column => ObjectType::Column,
        AclKind::Table => ObjectType::Table,
        AclKind::Sequence => ObjectType::Sequence,
        AclKind::Database => ObjectType::Database,
        AclKind::Function => ObjectType::Function,
        AclKind::Language => ObjectType::Language,
        AclKind::Schema => ObjectType::Schema,
        AclKind::Type => ObjectType::Type,
        AclKind::Tablespace => ObjectType::Tablespace,
        AclKind::Fdw => ObjectType::Fdw,
        AclKind::ForeignServer => ObjectType::ForeignServer,
        AclKind::LargeObject => ObjectType::Largeobject,
        AclKind::Parameter => ObjectType::ParameterAcl,
    }
}

fn object_name(cat: &CatalogSnapshot, classid: Oid, objid: Oid) -> String {
    match classid {
        PG_NAMESPACE_RELID => cat.namespace(objid).map(|n| n.nspname.clone()),
        PG_DATABASE_RELID => cat.database(objid).map(|d| d.datname.clone()),
        PG_PROC_RELID => cat.proc(objid).map(|p| p.proname.clone()),
        PG_TYPE_RELID => cat.typ(objid).map(|t| t.typname.clone()),
        PG_LANGUAGE_RELID => cat
            .rows
            .language
            .iter()
            .find(|l| l.oid == objid)
            .map(|l| l.lanname.clone()),
        catalog::PG_FDW_RELID => cat.fdw_by_oid(objid).map(|f| f.fdwname.clone()),
        catalog::PG_FOREIGN_SERVER_RELID => cat.server_by_oid(objid).map(|f| f.srvname.clone()),
        _ => cat.rel(objid).map(|r| r.relname.clone()),
    }
    .unwrap_or_default()
}

/// `ExecuteGrantStmt`: GRANT and REVOKE on objects.
pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    if let Stmt::AlterDefaultPrivileges(a) = stmt {
        return alter_default_privileges(sql, a, ctx);
    }
    let Stmt::Grant(g) = stmt else { unreachable!() };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            if g.is_grant { "GRANT" } else { "REVOKE" }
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
    let objects = if g.objtype == ObjectType::Tablespace {
        let mut v = Vec::new();
        for n in &g.objects {
            let s = node_string(n);
            let Some(t) = ctx.catalog.tablespace_by_name(ctx.xact, s)? else {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "tablespace \"%s\" does not exist", s
                ));
            };
            v.push(t.oid);
        }
        v
    } else if g.objtype == ObjectType::ParameterAcl {
        // objectNamesToOids: a GRANT makes the missing pg_parameter_acl
        // rows; a REVOKE skips parameters without one
        let mut v = Vec::new();
        for n in &g.objects {
            let parname = guc::name_for_parameter_acl(node_string(n));
            let rows = ctx.catalog.parameter_acls(ctx.xact)?;
            match rows.iter().find(|r| r.1 == parname) {
                Some(r) => v.push(r.0),
                None if g.is_grant => {
                    ctx.guc.guc().check_name_for_parameter_acl(node_string(n))?;
                    v.push(ctx.catalog.create_parameter_acl(ctx.xact, &parname)?);
                }
                None => {}
            }
        }
        v
    } else if g.objtype == ObjectType::Largeobject {
        // objectNamesToOids: each must exist
        let mut v = Vec::new();
        for n in &g.objects {
            v.push(crate::locmds::lookup(ctx, n)?.0);
        }
        v
    } else {
        target_oids(&cx, g)?
    };
    let mut grantees = Vec::new();
    for r in &g.grantees {
        grantees.push(match r.roletype {
            RoleSpecType::Public => ACL_ID_PUBLIC,
            _ => rolespec_oid(ctx, r, false)?,
        });
    }
    let (all_rights, what): (AclMode, &str) = match g.objtype {
        ObjectType::Table => (
            ACL_ALL_RIGHTS_RELATION | ACL_ALL_RIGHTS_SEQUENCE,
            "relation",
        ),
        ObjectType::Sequence => (ACL_ALL_RIGHTS_SEQUENCE, "sequence"),
        ObjectType::Database => (catalog::ACL_ALL_RIGHTS_DATABASE, "database"),
        ObjectType::Tablespace => (catalog::ACL_ALL_RIGHTS_TABLESPACE, "tablespace"),
        ObjectType::Domain => (ACL_ALL_RIGHTS_TYPE, "domain"),
        ObjectType::Function => (ACL_ALL_RIGHTS_FUNCTION, "function"),
        ObjectType::Language => (catalog::ACL_ALL_RIGHTS_LANGUAGE, "language"),
        ObjectType::Schema => (ACL_ALL_RIGHTS_SCHEMA, "schema"),
        ObjectType::Procedure => (ACL_ALL_RIGHTS_FUNCTION, "procedure"),
        ObjectType::Routine => (ACL_ALL_RIGHTS_FUNCTION, "routine"),
        ObjectType::Type => (ACL_ALL_RIGHTS_TYPE, "type"),
        ObjectType::Fdw => (ACL_USAGE, "foreign-data wrapper"),
        ObjectType::ForeignServer => (ACL_USAGE, "foreign server"),
        ObjectType::Largeobject => (catalog::ACL_SELECT | catalog::ACL_UPDATE, "large object"),
        ObjectType::ParameterAcl => (catalog::ACL_ALL_RIGHTS_PARAMETER, "parameter"),
        _ => return Err(not_supported("this object type")),
    };
    let (mut all_privs, mut privileges) = (false, 0);
    let mut col_privs: Vec<AccessPriv> = Vec::new();
    if g.privileges.is_empty() {
        all_privs = true;
    } else {
        for p in &g.privileges {
            if !p.cols.is_empty() {
                if g.objtype != ObjectType::Table {
                    return Err(error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "column privileges are only valid for relations"
                    ));
                }
                col_privs.push(p.clone());
                continue;
            }
            let Some(name) = &p.priv_name else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "AccessPriv node must specify privilege or columns"
                ));
            };
            let m = privilege_mask(name)?;
            if m & !all_rights != 0 {
                let pn = privilege_name(m);
                return Err(match what {
                    "relation" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for relation", pn
                    ),
                    "sequence" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for sequence", pn
                    ),
                    "database" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for database", pn
                    ),
                    "domain" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for domain", pn
                    ),
                    "function" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for function", pn
                    ),
                    "language" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for language", pn
                    ),
                    "schema" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for schema", pn
                    ),
                    "procedure" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for procedure", pn
                    ),
                    "routine" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for routine", pn
                    ),
                    "foreign-data wrapper" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for foreign-data wrapper", pn
                    ),
                    "foreign server" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for foreign server", pn
                    ),
                    "large object" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for large object", pn
                    ),
                    "parameter" => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for parameter", pn
                    ),
                    _ => error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "invalid privilege type %s for type", pn
                    ),
                });
            }
            privileges |= m;
        }
    }
    let mut gr = Grant {
        ctx,
        is_grant: g.is_grant,
        grantor: g
            .grantor
            .as_ref()
            .map(|r| rolespec_oid(ctx, r, false))
            .transpose()?,
        grantees,
        grant_option: g.grant_option,
        behavior: if g.behavior == DropBehavior::Cascade {
            Behavior::Cascade
        } else {
            Behavior::Restrict
        },
        all_privs,
        privileges,
        pending: HashMap::new(),
        lo_acl: None,
        notices: &mut notices,
    };
    for &o in &objects {
        match g.objtype {
            ObjectType::Table | ObjectType::Sequence => gr.relation(o, g.objtype, &col_privs)?,
            ObjectType::Database => {
                gr.common(PG_DATABASE_RELID, o, catalog::ACL_ALL_RIGHTS_DATABASE)?
            }
            ObjectType::Tablespace => gr.tablespace(o)?,
            ObjectType::Domain | ObjectType::Type => {
                let t = ctx.catalog.typ(o).unwrap();
                if t.typelem != 0 && t.typlen == -1 && t.typsubscript == 6179 {
                    return Err(error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "cannot set privileges of array types"
                    )
                    .hint(
                        "Set the privileges of the element type instead.",
                        errors::args![],
                    ));
                }
                if t.typtype == b'm' {
                    return Err(error!(
                        sqlstate::INVALID_GRANT_OPERATION,
                        "cannot set privileges of multirange types"
                    )
                    .hint(
                        "Set the privileges of the range type instead.",
                        errors::args![],
                    ));
                }
                gr.common(PG_TYPE_RELID, o, ACL_ALL_RIGHTS_TYPE)?
            }
            ObjectType::Function | ObjectType::Procedure | ObjectType::Routine => {
                gr.common(PG_PROC_RELID, o, ACL_ALL_RIGHTS_FUNCTION)?
            }
            ObjectType::Language => {
                let l = ctx
                    .catalog
                    .rows
                    .language
                    .iter()
                    .find(|l| l.oid == o)
                    .unwrap();
                if !l.lanpltrusted {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "language \"%s\" is not trusted",
                        l.lanname.as_str()
                    )
                    .detail(
                        "GRANT and REVOKE are not allowed on untrusted languages, because only superusers can use untrusted languages.",
                        errors::args![],
                    ));
                }
                gr.common(PG_LANGUAGE_RELID, o, catalog::ACL_ALL_RIGHTS_LANGUAGE)?
            }
            ObjectType::Schema => gr.common(PG_NAMESPACE_RELID, o, ACL_ALL_RIGHTS_SCHEMA)?,
            ObjectType::Fdw => gr.common(catalog::PG_FDW_RELID, o, ACL_USAGE)?,
            ObjectType::ForeignServer => {
                gr.common(catalog::PG_FOREIGN_SERVER_RELID, o, ACL_USAGE)?
            }
            ObjectType::Largeobject => gr.large_object(o)?,
            ObjectType::ParameterAcl => gr.parameter(o)?,
            _ => unreachable!(),
        }
    }
    let pending: Vec<_> = gr.pending.into_iter().collect();
    let tag = tag(stmt).to_string();
    Ok(UtilityResult {
        tag,
        catalog: Some(ctx.catalog.with_acls(pending)),
        notices,
        rows: None,
    })
}

/// `RemoveRoleFromObjectACL` for each `(classid, objid)`: revoke
/// everything `role` holds (and has granted) on the objects. Returns the
/// catalogs with the new ACLs.
pub(crate) fn revoke_role_from_objects(
    ctx: &QueryCtx,
    role: Oid,
    targets: &[(Oid, Oid)],
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let mut gr = Grant {
        ctx,
        is_grant: false,
        grantor: None,
        grantees: vec![role],
        grant_option: false,
        behavior: Behavior::Cascade,
        all_privs: true,
        privileges: 0,
        pending: HashMap::new(),
        lo_acl: None,
        notices,
    };
    for &(class, obj) in targets {
        match class {
            PG_CLASS_RELID => gr.relation(obj, ObjectType::Table, &[])?,
            PG_DATABASE_RELID => gr.common(class, obj, catalog::ACL_ALL_RIGHTS_DATABASE)?,
            PG_TYPE_RELID => gr.common(class, obj, ACL_ALL_RIGHTS_TYPE)?,
            PG_PROC_RELID => gr.common(class, obj, ACL_ALL_RIGHTS_FUNCTION)?,
            PG_LANGUAGE_RELID => gr.common(class, obj, catalog::ACL_ALL_RIGHTS_LANGUAGE)?,
            PG_NAMESPACE_RELID => gr.common(class, obj, ACL_ALL_RIGHTS_SCHEMA)?,
            catalog::PG_FDW_RELID | catalog::PG_FOREIGN_SERVER_RELID => {
                gr.common(class, obj, ACL_USAGE)?
            }
            catalog::PG_TABLESPACE_RELID => gr.tablespace(obj)?,
            catalog::PG_PARAMETER_ACL => gr.parameter(obj)?,
            _ => {}
        }
    }
    let pending: Vec<_> = gr.pending.into_iter().collect();
    Ok(ctx.catalog.with_acls(pending))
}

/// `ExecAlterDefaultPrivilegesStmt`.
fn alter_default_privileges(
    sql: &str,
    stmt: &parser::ast::AlterDefaultPrivilegesStmt,
    ctx: &QueryCtx,
) -> Result<UtilityResult> {
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", "ALTER DEFAULT PRIVILEGES"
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
    let action = &stmt.action;
    let (mut roles, mut schemas) = (None, None);
    for d in &stmt.options {
        let slot = match d.defname.as_str() {
            "schemas" => &mut schemas,
            "roles" => &mut roles,
            n => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "option \"%s\" not recognized", n
                ));
            }
        };
        if slot.is_some() {
            return Err(cx.pos(
                error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
                d.location,
            ));
        }
        *slot = Some(d);
    }
    let list = |d: Option<&parser::ast::DefElem>| match d.and_then(|d| d.arg.as_ref()) {
        Some(Node::List(l)) => l.clone(),
        _ => Vec::new(),
    };
    let (rolespecs, nspnames) = (list(roles), list(schemas));
    let mut grantees = Vec::new();
    for r in &action.grantees {
        grantees.push(match r.roletype {
            RoleSpecType::Public => ACL_ID_PUBLIC,
            _ => rolespec_oid(ctx, r, false)?,
        });
    }
    let (all_rights, what, kind, objtype) = match action.objtype {
        ObjectType::Table => (ACL_ALL_RIGHTS_RELATION, "relation", AclKind::Table, b'r'),
        ObjectType::Sequence => (ACL_ALL_RIGHTS_SEQUENCE, "sequence", AclKind::Sequence, b'S'),
        ObjectType::Function => (ACL_ALL_RIGHTS_FUNCTION, "function", AclKind::Function, b'f'),
        ObjectType::Type => (ACL_ALL_RIGHTS_TYPE, "type", AclKind::Type, b'T'),
        ObjectType::Schema => (ACL_ALL_RIGHTS_SCHEMA, "schema", AclKind::Schema, b'n'),
        _ => (
            catalog::ACL_SELECT | catalog::ACL_UPDATE,
            "large object",
            AclKind::LargeObject,
            b'L',
        ),
    };
    let all_privs = action.privileges.is_empty();
    let mut privileges: AclMode = 0;
    for p in &action.privileges {
        if !p.cols.is_empty() {
            return Err(error!(
                sqlstate::INVALID_GRANT_OPERATION,
                "default privileges cannot be set for columns"
            ));
        }
        let Some(name) = &p.priv_name else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "AccessPriv node must specify privilege"
            ));
        };
        let m = privilege_mask(name)?;
        if m & !all_rights != 0 {
            let pn = privilege_name(m);
            return Err(match what {
                "relation" => error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "invalid privilege type %s for relation", pn
                ),
                "sequence" => error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "invalid privilege type %s for sequence", pn
                ),
                "function" => error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "invalid privilege type %s for function", pn
                ),
                "type" => error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "invalid privilege type %s for type", pn
                ),
                "schema" => error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "invalid privilege type %s for schema", pn
                ),
                _ => error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "invalid privilege type %s for large object", pn
                ),
            });
        }
        privileges |= m;
    }
    if all_privs {
        privileges = all_rights;
    }
    let behavior = if action.behavior == DropBehavior::Cascade {
        Behavior::Cascade
    } else {
        Behavior::Restrict
    };
    // the role OIDs (checked up front), then each schema
    let mut role_ids = Vec::new();
    if rolespecs.is_empty() {
        role_ids.push(ctx.role);
    }
    for r in &rolespecs {
        let Node::RoleSpec(rs) = r else { continue };
        let id = rolespec_oid(ctx, rs, false)?;
        if !ctx.catalog.has_privs_of_role(ctx.role, id) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to change default privileges"
            ));
        }
        role_ids.push(id);
    }
    let mut cur: Option<CatalogSnapshot> = None;
    let mut notices = Vec::new();
    let x = ctx.xact;
    for role in role_ids {
        let mut nsps = Vec::new();
        if nspnames.is_empty() {
            nsps.push(0);
        }
        for n in &nspnames {
            let s = node_string(n);
            nsps.push(
                cur.as_ref()
                    .unwrap_or(ctx.catalog)
                    .get_namespace_oid(s, false)?
                    .unwrap(),
            );
        }
        for nsp in nsps {
            if nsp != 0 && matches!(action.objtype, ObjectType::Schema | ObjectType::Largeobject) {
                return Err(error!(
                    sqlstate::INVALID_GRANT_OPERATION,
                    "cannot use IN SCHEMA clause when using %s",
                    if action.objtype == ObjectType::Schema {
                        "GRANT/REVOKE ON SCHEMAS"
                    } else {
                        "GRANT/REVOKE ON LARGE OBJECTS"
                    }
                ));
            }
            let c = cur.as_ref().unwrap_or(ctx.catalog);
            let d = DefAcl {
                role,
                nsp,
                objtype,
                kind,
                is_grant: action.is_grant,
                grant_option: action.grant_option,
                behavior,
                grantees: &grantees,
                privileges,
            };
            if let Some(n) = set_default_acl(&cx, ctx, c, &d, &mut notices)? {
                cur = Some(n);
            }
            x.command_counter_increment()?;
        }
    }
    Ok(UtilityResult {
        tag: "ALTER DEFAULT PRIVILEGES".into(),
        catalog: cur,
        notices,
        rows: None,
    })
}

/// `performDeletion` of one pg_default_acl row.
fn delete_default_acl(
    cx: &Cx,
    ctx: &QueryCtx,
    cur: &CatalogSnapshot,
    id: Oid,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let cx2 = Cx {
        cat: cur,
        sp: cx.sp,
        dt: cx.dt,
        sql: cx.sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    crate::typecmds::perform_deletion(
        &cx2,
        ctx,
        &[(catalog::PG_DEFAULT_ACL, id, 0)],
        false,
        notices,
    )
}

/// `getObjectDescription` of a pg_default_acl row.
pub(crate) fn describe_default_acl(cat: &CatalogSnapshot, id: Oid) -> errors::Msg {
    use errors::{Msg, args};
    let Some(d) = cat.rows.default_acl.iter().find(|d| d.oid == id) else {
        return Msg::new("default privileges");
    };
    let role = cat.role_name(d.defaclrole);
    let nsp = (d.defaclnamespace != 0).then(|| {
        cat.namespace(d.defaclnamespace)
            .map_or(String::new(), |n| n.nspname.clone())
    });
    let id = match (d.defaclobjtype, nsp.is_some()) {
        (b'r', true) => "default privileges on new relations belonging to role %s in schema %s",
        (b'r', false) => "default privileges on new relations belonging to role %s",
        (b'S', true) => "default privileges on new sequences belonging to role %s in schema %s",
        (b'S', false) => "default privileges on new sequences belonging to role %s",
        (b'f', true) => "default privileges on new functions belonging to role %s in schema %s",
        (b'f', false) => "default privileges on new functions belonging to role %s",
        (b'T', true) => "default privileges on new types belonging to role %s in schema %s",
        (b'T', false) => "default privileges on new types belonging to role %s",
        (b'n', _) => "default privileges on new schemas belonging to role %s",
        (b'L', _) => "default privileges on new large objects belonging to role %s",
        (_, true) => "default privileges belonging to role %s in schema %s",
        (_, false) => "default privileges belonging to role %s",
    };
    Msg {
        id,
        args: match nsp {
            Some(n) if !matches!(d.defaclobjtype, b'n' | b'L') => args![role, n],
            _ => args![role],
        },
    }
}

/// `InternalDefaultACL`.
struct DefAcl<'a> {
    role: Oid,
    nsp: Oid,
    objtype: u8,
    kind: AclKind,
    is_grant: bool,
    grant_option: bool,
    behavior: Behavior,
    grantees: &'a [Oid],
    privileges: AclMode,
}

/// `SetDefaultACL`: the catalogs with the row changed, `None` if it
/// stays as it was.
fn set_default_acl(
    cx: &Cx,
    ctx: &QueryCtx,
    c: &CatalogSnapshot,
    d: &DefAcl,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    // global entries replace the built-in default, others add to it
    let mut def = if d.nsp == 0 {
        acl_default(d.kind, d.role)
    } else {
        Vec::new()
    };
    let existing = c.default_acl_row(d.role, d.nsp, d.objtype).map(|r| r.oid);
    let old = existing.and_then(|id| c.acl(catalog::PG_DEFAULT_ACL, id, 0).cloned());
    let start = old.clone().unwrap_or_else(|| def.clone());
    let mut new = c.merge_acl_with_grant(
        &start,
        d.is_grant,
        d.grant_option,
        d.behavior,
        d.grantees,
        d.privileges,
        d.role,
        d.role,
    )?;
    catalog::aclitemsort(&mut new);
    catalog::aclitemsort(&mut def);
    let out = if new == def {
        match existing {
            Some(id) => Some(delete_default_acl(cx, ctx, c, id, notices)?),
            None => None,
        }
    } else {
        Some(c.defacl_put(ctx.xact, d.role, d.nsp, d.objtype, &new, old.as_ref())?)
    };
    ctx.xact.command_counter_increment()?;
    Ok(out)
}

/// `RemoveRoleFromObjectACL` for a pg_default_acl row.
pub(crate) fn remove_role_from_default_acl(
    cx: &Cx,
    ctx: &QueryCtx,
    c: &CatalogSnapshot,
    role: Oid,
    id: Oid,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let Some(r) = c.rows.default_acl.iter().find(|r| r.oid == id) else {
        return Ok(None);
    };
    let (kind, all) = match r.defaclobjtype {
        b'r' => (AclKind::Table, ACL_ALL_RIGHTS_RELATION),
        b'S' => (AclKind::Sequence, ACL_ALL_RIGHTS_SEQUENCE),
        b'f' => (AclKind::Function, ACL_ALL_RIGHTS_FUNCTION),
        b'T' => (AclKind::Type, ACL_ALL_RIGHTS_TYPE),
        b'n' => (AclKind::Schema, ACL_ALL_RIGHTS_SCHEMA),
        _ => (AclKind::LargeObject, AclKind::LargeObject.all_rights()),
    };
    let d = DefAcl {
        role: r.defaclrole,
        nsp: r.defaclnamespace,
        objtype: r.defaclobjtype,
        kind,
        is_grant: false,
        grant_option: false,
        behavior: Behavior::Cascade,
        grantees: &[role],
        privileges: all,
    };
    set_default_acl(cx, ctx, c, &d, notices)
}
