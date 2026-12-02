//! pg_policy rows (commands/policy.c `CreatePolicy`, `AlterPolicy`,
//! `rename_policy`, `RemovePolicyById`) and ALTER TABLE ... ROW LEVEL
//! SECURITY's pg_class flags (tablecmds.c `ATExecSetRowSecurity`,
//! `ATExecForceNoForceRowSecurity`).
//!
//! The query crate resolves names, checks the statement and cooks the
//! expressions; these write the rows.

use crate::ddl::*;
use crate::rows::make_array;
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, PgPolicy};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

/// `pg_policy`'s OID (`PolicyRelationId`).
pub const PG_POLICY: Oid = 3256;

/// A policy's row contents (CREATE POLICY, or the result of ALTER POLICY).
#[derive(Clone, Debug, Default)]
pub struct NewPolicy {
    pub relid: Oid,
    pub name: String,
    /// `'*'`, `'r'`, `'a'`, `'w'` or `'d'`.
    pub cmd: u8,
    pub permissive: bool,
    /// 0 is PUBLIC.
    pub roles: Vec<Oid>,
    /// `nodeToString` of the USING and WITH CHECK expressions.
    pub qual: Option<String>,
    pub with_check: Option<String>,
    /// What each expression uses (`recordDependencyOnExpr`), in order.
    pub refs: Vec<(Oid, Oid, i32)>,
}

impl CatalogSnapshot {
    /// `CreatePolicy` (`replace`: `AlterPolicy` of that policy): the row,
    /// the dependencies on the table, on what the expressions use, and the
    /// shared ones on the roles.
    pub fn store_policy(
        &self,
        x: &Transaction,
        p: &NewPolicy,
        replace: Option<Oid>,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let roles: Vec<Datum> = p.roles.iter().map(|&r| Datum::from_oid(r)).collect();
        let roles = Some(make_array(26, 1, &roles, 4, b'i'));
        let pol = match replace {
            Some(pol) => {
                let new = self.update::<PgPolicy>(
                    x,
                    |r| r.oid == pol,
                    |_, e| {
                        e.set("polroles", roles.clone());
                        e.set("polqual", p.qual.as_deref().and_then(text));
                        e.set("polwithcheck", p.with_check.as_deref().and_then(text));
                    },
                )?;
                swap_in(&mut rows.policy, new, |r| r.oid);
                // deleteDependencyRecordsFor, deleteSharedDependencyRecordsFor
                self.delete_where(x, PG_DEPEND, 2, |v| o(v, 0) == PG_POLICY && o(v, 1) == pol)?;
                self.delete_where(x, PG_SHDEPEND, 3, |v| {
                    o(v, 0) == self.db.oid && o(v, 1) == PG_POLICY && o(v, 2) == pol
                })?;
                pol
            }
            None => {
                let pol = self.new_oid(x, |o| self.rows.policy.iter().any(|p| p.oid == o))?;
                rows.policy.push(w.insert_row::<PgPolicy>(vec![
                    ("oid", oid(pol)),
                    ("polname", name(&p.name)),
                    ("polrelid", oid(p.relid)),
                    ("polcmd", ch(p.cmd)),
                    ("polpermissive", boolean(p.permissive)),
                    ("polroles", roles),
                    ("polqual", p.qual.as_deref().and_then(text)),
                    ("polwithcheck", p.with_check.as_deref().and_then(text)),
                ])?);
                pol
            }
        };
        let me = (PG_POLICY, pol, 0);
        w.depend(me, (PG_CLASS, p.relid, 0), b'a')?;
        for &r in &p.refs {
            w.depend(me, r, b'n')?;
        }
        for &r in p.roles.iter().filter(|&&r| r != 0) {
            if is_pinned(PG_AUTHID, r) {
                continue;
            }
            w.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(self.db.oid)),
                    ("classid", oid(PG_POLICY)),
                    ("objid", oid(pol)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(r)),
                    ("deptype", ch(b'r')),
                ],
            )?;
        }
        Ok((pol, CatalogSnapshot::new(self.db, rows)))
    }

    /// `RemoveRoleFromObjectPolicy`'s update: `polroles` without `role`
    /// (not empty), and the shared dependencies on what remains.
    pub fn remove_policy_role(
        &self,
        x: &Transaction,
        pol: Oid,
        roles: &[Oid],
    ) -> Result<CatalogSnapshot> {
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let arr: Vec<Datum> = roles.iter().map(|&r| Datum::from_oid(r)).collect();
        let arr = Some(make_array(26, 1, &arr, 4, b'i'));
        let new =
            self.update::<PgPolicy>(x, |r| r.oid == pol, |_, e| e.set("polroles", arr.clone()))?;
        swap_in(&mut rows.policy, new, |r| r.oid);
        self.delete_where(x, PG_SHDEPEND, 3, |v| {
            o(v, 0) == self.db.oid && o(v, 1) == PG_POLICY && o(v, 2) == pol
        })?;
        for &r in roles
            .iter()
            .filter(|&&r| r != 0 && !is_pinned(PG_AUTHID, r))
        {
            w.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(self.db.oid)),
                    ("classid", oid(PG_POLICY)),
                    ("objid", oid(pol)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(r)),
                    ("deptype", ch(b'r')),
                ],
            )?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `rename_policy`.
    pub fn rename_policy(
        &self,
        x: &Transaction,
        pol: Oid,
        newname: &str,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let new =
            self.update::<PgPolicy>(x, |r| r.oid == pol, |_, e| e.set("polname", name(newname)))?;
        swap_in(&mut rows.policy, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `RemovePolicyById` of `pols`, with their pg_depend, pg_shdepend and
    /// pg_description rows.
    pub fn drop_policies(&self, x: &Transaction, pols: &[Oid]) -> Result<CatalogSnapshot> {
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_POLICY, 1, |v| pols.contains(&o(v, 0)))?;
        self.delete_where(x, PG_DEPEND, 5, |v| {
            (o(v, 0) == PG_POLICY && pols.contains(&o(v, 1)))
                || (o(v, 3) == PG_POLICY && pols.contains(&o(v, 4)))
        })?;
        self.delete_where(x, PG_SHDEPEND, 3, |v| {
            o(v, 0) == self.db.oid && o(v, 1) == PG_POLICY && pols.contains(&o(v, 2))
        })?;
        self.delete_where(x, PG_DESCRIPTION, 2, |v| {
            o(v, 1) == PG_POLICY && pols.contains(&o(v, 0))
        })?;
        let mut rows = self.rows.clone();
        rows.policy.retain(|p| !pols.contains(&p.oid));
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// ALTER TABLE ENABLE/DISABLE ROW LEVEL SECURITY (`force`: FORCE/NO
    /// FORCE): `relrowsecurity` (`relforcerowsecurity`).
    pub fn set_row_security(
        &self,
        x: &Transaction,
        relid: Oid,
        force: bool,
        on: bool,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let col = if force {
            "relforcerowsecurity"
        } else {
            "relrowsecurity"
        };
        self.update_class(x, &mut rows, relid, |_, e| e.set(col, boolean(on)))?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
