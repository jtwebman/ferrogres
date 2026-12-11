//! Privilege checks on catalog objects (aclchk.c `pg_class_aclmask`,
//! `pg_attribute_aclmask`, `object_aclmask`, `object_ownercheck`).

use crate::CatalogSnapshot;
use crate::acl::*;
use storage::Oid;

pub const PG_CLASS_RELID: Oid = 1259;
pub const PG_ATTRIBUTE_RELID: Oid = 1249;
pub const PG_PROC_RELID: Oid = 1255;
pub const PG_TYPE_RELID: Oid = 1247;
pub const PG_LANGUAGE_RELID: Oid = 2612;
pub const PG_FDW_RELID: Oid = 2328;
pub const PG_FOREIGN_SERVER_RELID: Oid = 1417;
pub const PG_NAMESPACE_RELID: Oid = 2615;
pub const PG_DATABASE_RELID: Oid = 1262;
pub const PG_TABLESPACE_RELID: Oid = 1213;
pub const ROLE_PG_READ_ALL_DATA: Oid = 6181;
pub const ROLE_PG_WRITE_ALL_DATA: Oid = 6182;
pub const ROLE_PG_MAINTAIN: Oid = 6337;
pub const ROLE_PG_READ_ALL_SETTINGS: Oid = 3374;
pub const ROLE_PG_WRITE_SERVER_FILES: Oid = 4570;
/// `F_ARRAY_SUBSCRIPT_HANDLER`: what makes an array type a "true" one.
const ARRAY_SUBSCRIPT_HANDLER: Oid = 6179;

impl CatalogSnapshot {
    /// The owner of an object of a class with an ACL (not tablespaces).
    pub fn object_owner(&self, classid: Oid, objid: Oid) -> Option<Oid> {
        Some(match classid {
            PG_CLASS_RELID => self.rel(objid)?.relowner,
            PG_NAMESPACE_RELID => self.namespace(objid)?.nspowner,
            PG_PROC_RELID => self.proc(objid)?.proowner,
            PG_TYPE_RELID => self.typ(objid)?.typowner,
            PG_LANGUAGE_RELID => self.rows.language.iter().find(|l| l.oid == objid)?.lanowner,
            PG_DATABASE_RELID => self.database(objid)?.datdba,
            PG_FDW_RELID => self.fdw_by_oid(objid)?.fdwowner,
            PG_FOREIGN_SERVER_RELID => self.server_by_oid(objid)?.srvowner,
            _ => return None,
        })
    }

    /// `object_ownercheck`: `role` has the privileges of the owner.
    pub fn object_ownercheck(&self, classid: Oid, objid: Oid, role: Oid) -> bool {
        self.object_owner(classid, objid)
            .is_some_and(|o| self.has_privs_of_role(role, o))
    }

    /// The kind of ACL the object has.
    pub fn acl_kind_of(&self, classid: Oid, objid: Oid) -> Option<AclKind> {
        Some(match classid {
            PG_CLASS_RELID if self.rel(objid)?.relkind == b'S' => AclKind::Sequence,
            PG_CLASS_RELID => AclKind::Table,
            PG_NAMESPACE_RELID => AclKind::Schema,
            PG_PROC_RELID => AclKind::Function,
            PG_TYPE_RELID => AclKind::Type,
            PG_LANGUAGE_RELID => AclKind::Language,
            PG_DATABASE_RELID => AclKind::Database,
            PG_FDW_RELID => AclKind::Fdw,
            PG_FOREIGN_SERVER_RELID => AclKind::ForeignServer,
            crate::PG_LARGEOBJECT => AclKind::LargeObject,
            _ => return None,
        })
    }

    /// The object's ACL, stored or default, with its owner.
    pub fn acl_and_owner(&self, classid: Oid, objid: Oid) -> Option<(Acl, Oid)> {
        let owner = self.object_owner(classid, objid)?;
        let kind = self.acl_kind_of(classid, objid)?;
        let acl = self
            .acl(classid, objid, 0)
            .cloned()
            .unwrap_or_else(|| acl_default(kind, owner));
        Some((acl, owner))
    }

    /// `object_aclmask` for namespaces, types, functions, languages and
    /// databases; `None` if the object doesn't exist.
    pub fn object_aclmask(
        &self,
        classid: Oid,
        objid: Oid,
        role: Oid,
        mask: AclMode,
        how: MaskHow,
    ) -> Option<AclMode> {
        match classid {
            PG_NAMESPACE_RELID => {
                if self.is_superuser(role) {
                    return Some(mask);
                }
                // A temp namespace gives its owner the standard rights if
                // the database allows temp tables.
                let n = self.namespace(objid)?;
                if n.nspname.starts_with("pg_temp_") {
                    return Some(
                        if self.object_aclcheck(
                            PG_DATABASE_RELID,
                            self.db.oid,
                            role,
                            ACL_CREATE_TEMP,
                        ) {
                            mask & ACL_ALL_RIGHTS_SCHEMA
                        } else {
                            mask & ACL_USAGE
                        },
                    );
                }
            }
            PG_TYPE_RELID => {
                let t = self.typ(objid)?;
                // "True" array types have no permissions of their own.
                if t.typelem != 0 && t.typlen == -1 && t.typsubscript == ARRAY_SUBSCRIPT_HANDLER {
                    return self.object_aclmask(classid, t.typelem, role, mask, how);
                }
                // multiranges consult their range type
                if t.typtype == b'm'
                    && let Some(r) = self.rows.range.iter().find(|r| r.rngmultitypid == objid)
                {
                    return self.object_aclmask(classid, r.rngtypid, role, mask, how);
                }
                if self.is_superuser(role) {
                    return Some(mask);
                }
            }
            _ => {
                if self.is_superuser(role) {
                    return Some(mask);
                }
            }
        }
        let (acl, owner) = self.acl_and_owner(classid, objid)?;
        let mut result = self.aclmask(&acl, role, owner, mask, how);
        // pg_read_all_data and pg_write_all_data see every schema.
        if classid == PG_NAMESPACE_RELID
            && mask & ACL_USAGE != 0
            && result & ACL_USAGE == 0
            && (self.has_privs_of_role(role, ROLE_PG_READ_ALL_DATA)
                || self.has_privs_of_role(role, ROLE_PG_WRITE_ALL_DATA))
        {
            result |= ACL_USAGE;
        }
        Some(result)
    }

    /// `object_aclcheck`; a missing object has no privileges.
    pub fn object_aclcheck(&self, classid: Oid, objid: Oid, role: Oid, mode: AclMode) -> bool {
        self.object_aclmask(classid, objid, role, mode, MaskHow::Any)
            .is_some_and(|m| m != 0)
    }

    /// `pg_class_aclmask`.
    pub fn pg_class_aclmask(
        &self,
        relid: Oid,
        role: Oid,
        mut mask: AclMode,
        how: MaskHow,
    ) -> AclMode {
        let Some(c) = self.rel(relid) else { return 0 };
        let modify = ACL_INSERT | ACL_UPDATE | ACL_DELETE | ACL_TRUNCATE | ACL_USAGE;
        let is_system = relid < 12000 || c.relnamespace == 99;
        if mask & modify != 0 && is_system && c.relkind != b'v' && !self.is_superuser(role) {
            mask &= !modify;
        }
        if self.is_superuser(role) {
            return mask;
        }
        let Some((acl, owner)) = self.acl_and_owner(PG_CLASS_RELID, relid) else {
            return 0;
        };
        let mut result = self.aclmask(&acl, role, owner, mask, how);
        if mask & ACL_SELECT != 0
            && result & ACL_SELECT == 0
            && self.has_privs_of_role(role, ROLE_PG_READ_ALL_DATA)
        {
            result |= ACL_SELECT;
        }
        let w = ACL_INSERT | ACL_UPDATE | ACL_DELETE;
        if mask & w != 0 && result & w == 0 && self.has_privs_of_role(role, ROLE_PG_WRITE_ALL_DATA)
        {
            result |= mask & w;
        }
        if mask & ACL_MAINTAIN != 0
            && result & ACL_MAINTAIN == 0
            && self.has_privs_of_role(role, ROLE_PG_MAINTAIN)
        {
            result |= ACL_MAINTAIN;
        }
        result
    }

    /// `pg_attribute_aclmask`: column-level privileges only.
    pub fn pg_attribute_aclmask(
        &self,
        relid: Oid,
        attnum: i16,
        role: Oid,
        mask: AclMode,
        how: MaskHow,
    ) -> AclMode {
        let Some(c) = self.rel(relid) else { return 0 };
        match self.attribute(relid, attnum) {
            Some(a) if !a.attisdropped => {}
            _ => return 0,
        }
        match self.acl(PG_ATTRIBUTE_RELID, relid, attnum) {
            Some(acl) => self.aclmask(acl, role, c.relowner, mask, how),
            None => 0,
        }
    }

    /// `pg_attribute_aclcheck`: table-level or column-level.
    pub fn pg_attribute_aclcheck(&self, relid: Oid, attnum: i16, role: Oid, mode: AclMode) -> bool {
        self.pg_class_aclmask(relid, role, mode, MaskHow::Any) != 0
            || self.pg_attribute_aclmask(relid, attnum, role, mode, MaskHow::Any) != 0
    }

    /// `pg_attribute_aclcheck_all`: every (`All`) or any (`Any`) live
    /// live column has `mode` through a column ACL (the table-level check is
    /// the caller's).
    pub fn pg_attribute_aclcheck_all(
        &self,
        relid: Oid,
        role: Oid,
        mode: AclMode,
        how: MaskHow,
    ) -> bool {
        if self.rel(relid).is_none() {
            return false;
        }
        let mut seen = false;
        for a in self.attributes(relid) {
            if a.attnum <= 0 || a.attisdropped {
                continue;
            }
            let ok = self.pg_attribute_aclmask(relid, a.attnum, role, mode, MaskHow::Any) != 0;
            match how {
                MaskHow::Any if ok => return true,
                MaskHow::All if !ok => return false,
                _ => {}
            }
            seen = true;
        }
        how == MaskHow::All && seen
    }

    /// `has_createrole_privilege`.
    pub fn has_createrole_privilege(&self, role: Oid) -> bool {
        self.is_superuser(role) || self.authid(role).is_some_and(|a| a.rolcreaterole)
    }
}
