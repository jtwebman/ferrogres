//! pg_default_acl rows (src/backend/catalog/aclchk.c `SetDefaultACL`,
//! `get_user_default_acl`, `recordDependencyOnNewAcl`). The checks and the
//! ACL arithmetic of ALTER DEFAULT PRIVILEGES are the query crate's.

use crate::acl::{Acl, AclItem, AclKind, ModeChg, acl_default, acl_to_datum};
use crate::ddl::*;
use crate::opcmds::owner_dep;
use crate::{Behavior, CatalogSnapshot, DropPlan, PgDefaultAcl};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

/// `DefaultAclRelationId`.
pub const PG_DEFAULT_ACL: Oid = 826;
const PG_NAMESPACE: Oid = 2615;

fn o(v: &[Option<Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}

/// `aclitemsort`.
pub fn aclitemsort(acl: &mut [AclItem]) {
    acl.sort_by_key(|a| (a.grantee, a.grantor, a.privs));
}

impl CatalogSnapshot {
    /// DEFACLROLENSPOBJ.
    pub fn default_acl_row(&self, role: Oid, nsp: Oid, objtype: u8) -> Option<&PgDefaultAcl> {
        (self.rows.default_acl.iter()).find(|d| {
            d.defaclrole == role && d.defaclnamespace == nsp && d.defaclobjtype == objtype
        })
    }

    /// `aclmerge`.
    fn aclmerge(&self, left: &[AclItem], right: &[AclItem], owner: Oid) -> Result<Acl> {
        let mut res = left.to_vec();
        for r in right {
            res = self.aclupdate(&res, r, ModeChg::Add, owner, Behavior::Restrict)?;
        }
        Ok(res)
    }

    /// `get_user_default_acl`: the ACL a new object of `kind` (`objtype`
    /// is its pg_default_acl letter) gets, or `None` for the built-in one.
    pub fn user_default_acl(
        &self,
        kind: AclKind,
        objtype: u8,
        owner: Oid,
        nsp: Oid,
    ) -> Option<Acl> {
        if self.rows.default_acl.is_empty() {
            return None;
        }
        let get = |nsp: Oid| {
            let d = self.default_acl_row(owner, nsp, objtype)?;
            self.acl(PG_DEFAULT_ACL, d.oid, 0).cloned()
        };
        let (glob, schema) = (get(0), get(nsp));
        if glob.is_none() && schema.is_none() {
            return None;
        }
        let mut def = acl_default(kind, owner);
        let mut res = self
            .aclmerge(
                &glob.unwrap_or_else(|| def.clone()),
                &schema.unwrap_or_default(),
                owner,
            )
            .ok()?;
        aclitemsort(&mut res);
        aclitemsort(&mut def);
        (res != def).then_some(res)
    }

    /// The `*acl` column value of a new object, and the ACL itself.
    pub(crate) fn new_object_acl(
        &self,
        kind: AclKind,
        objtype: u8,
        owner: Oid,
        nsp: Oid,
    ) -> (Option<Datum>, Option<Acl>) {
        let a = self.user_default_acl(kind, objtype, owner, nsp);
        (a.as_ref().map(|a| acl_to_datum(a)), a)
    }

    /// `recordDependencyOnNewAcl` for an object inserted with `acl`, and
    /// the ACL in the snapshot's `rows`.
    pub(crate) fn record_new_acl(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        classid: Oid,
        objid: Oid,
        owner: Oid,
        acl: &Option<Acl>,
    ) -> Result<()> {
        let Some(acl) = acl else { return Ok(()) };
        let members = CatalogSnapshot::aclmembers(acl);
        self.update_acl_dependencies(x, classid, objid, 0, owner, &[], &members)?;
        rows.acls.insert((classid, objid, 0), acl.clone());
        Ok(())
    }

    /// `SetDefaultACL`'s insert or update of the row for `(role, nsp,
    /// objtype)`; `old` is the ACL the row had.
    pub fn defacl_put(
        &self,
        x: &Transaction,
        role: Oid,
        nsp: Oid,
        objtype: u8,
        new: &Acl,
        old: Option<&Acl>,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let id = match self.default_acl_row(role, nsp, objtype) {
            Some(d) => {
                let id = d.oid;
                self.update_cols(
                    x,
                    PG_DEFAULT_ACL,
                    &[("oid", id as i64)],
                    &[("defaclacl", Some(acl_to_datum(new)))],
                )?;
                id
            }
            None => {
                let id = self.new_oid(x, |i| self.rows.default_acl.iter().any(|d| d.oid == i))?;
                let w = Writer { snap: self, x };
                let row: PgDefaultAcl = w.insert_row(vec![
                    ("oid", oid(id)),
                    ("defaclrole", oid(role)),
                    ("defaclnamespace", oid(nsp)),
                    ("defaclobjtype", ch(objtype)),
                    ("defaclacl", Some(acl_to_datum(new))),
                ])?;
                rows.default_acl.push(row);
                owner_dep(&w, PG_DEFAULT_ACL, id, role)?;
                if nsp != 0 {
                    w.depend((PG_DEFAULT_ACL, id, 0), (PG_NAMESPACE, nsp, 0), b'a')?;
                }
                id
            }
        };
        let oldm = old.map_or(Vec::new(), |a| CatalogSnapshot::aclmembers(a));
        let newm = CatalogSnapshot::aclmembers(new);
        self.update_acl_dependencies(x, PG_DEFAULT_ACL, id, 0, role, &oldm, &newm)?;
        rows.acls.insert((PG_DEFAULT_ACL, id, 0), new.clone());
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The pg_default_acl rows of the objects in `plan`; their
    /// dependency rows go with the other dropped objects.
    pub(crate) fn drop_default_acl_objects(
        &self,
        x: &Transaction,
        plan: &DropPlan,
    ) -> Result<CatalogSnapshot> {
        let ids: Vec<Oid> = (plan.objects.iter())
            .filter(|p| p.0.0 == PG_DEFAULT_ACL && p.0.2 == 0)
            .map(|p| p.0.1)
            .collect();
        if ids.is_empty() {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        self.delete_where(x, PG_DEFAULT_ACL, 1, |v| ids.contains(&o(v, 0)))?;
        let mut rows = self.rows.clone();
        rows.default_acl.retain(|r| !ids.contains(&r.oid));
        for i in &ids {
            rows.acls.remove(&(PG_DEFAULT_ACL, *i, 0));
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
