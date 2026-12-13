//! pg_parameter_acl rows (catalog/pg_parameter_acl.c `ParameterAclLookup`,
//! `ParameterAclCreate`; the row update of aclchk.c `ExecGrant_Parameter`).
//!
//! Shared catalog, read with MVCC scans like `pg_tablespace`. The caller
//! canonicalizes and checks the parameter name.

use crate::ddl::{Writer, oid, text};
use crate::{Acl, CatalogSnapshot, acl_from_datum, acl_to_datum};
use errors::Result;
use storage::{Oid, Transaction};

/// `ParameterAclRelationId`.
pub const PG_PARAMETER_ACL: Oid = 6243;
const BOOTSTRAP_SUPERUSERID: Oid = 10;

impl CatalogSnapshot {
    /// `pg_parameter_aclcheck` (not the superuser shortcut: the caller
    /// tests `is_superuser`): does `role` hold any of `mode` on the
    /// parameter `parname` (canonical spelling)? No row or a NULL ACL
    /// grants nothing.
    pub fn parameter_aclcheck(&self, role: Oid, parname: &str, mode: crate::AclMode) -> bool {
        (self.rows.parameter_acl.iter())
            .find(|r| r.parname == parname)
            .and_then(|r| self.acl(PG_PARAMETER_ACL, r.oid, 0))
            .is_some_and(|a| {
                self.aclmask(a, role, BOOTSTRAP_SUPERUSERID, mode, crate::MaskHow::Any) != 0
            })
    }

    /// Every `pg_parameter_acl` row: `(oid, parname, paracl)`.
    pub fn parameter_acls(&self, x: &Transaction) -> Result<Vec<(Oid, String, Option<Acl>)>> {
        Ok((self.scan_raw(x, PG_PARAMETER_ACL, 3)?.into_iter())
            .map(|v| {
                let oid = v[0].as_ref().map_or(0, |d| d.as_oid());
                let name = v[1].as_ref().map_or(String::new(), |d| {
                    String::from_utf8_lossy(d.as_bytes()).into_owned()
                });
                (oid, name, v[2].as_ref().and_then(acl_from_datum))
            })
            .collect())
    }

    /// `ParameterAclCreate`: a new row with a NULL ACL for the canonical
    /// name `parname`.
    pub fn create_parameter_acl(&self, x: &Transaction, parname: &str) -> Result<Oid> {
        let used: Vec<Oid> = (self.parameter_acls(x)?.into_iter()).map(|r| r.0).collect();
        let id = self.new_oid(x, |o| used.contains(&o))?;
        Writer { snap: self, x }.insert(
            PG_PARAMETER_ACL,
            vec![
                ("oid", oid(id)),
                ("parname", text(parname)),
                ("paracl", None),
            ],
        )?;
        x.command_counter_increment()?;
        Ok(id)
    }

    /// `ExecGrant_Parameter`'s write: the new ACL (`None`: the default, so
    /// the row goes) and the shared dependencies on the roles in it.
    pub fn set_parameter_acl(
        &self,
        x: &Transaction,
        id: Oid,
        old: Option<&Acl>,
        new: Option<&Acl>,
    ) -> Result<()> {
        match new {
            None => {
                self.delete_where(x, PG_PARAMETER_ACL, 1, |v| {
                    v[0].as_ref().map_or(0, |d| d.as_oid()) == id
                })?;
            }
            Some(a) => {
                self.update_cols(
                    x,
                    PG_PARAMETER_ACL,
                    &[("oid", id as i64)],
                    &[("paracl", Some(acl_to_datum(a)))],
                )?;
            }
        }
        let members = |a: Option<&Acl>| a.map_or(Vec::new(), |a| CatalogSnapshot::aclmembers(a));
        self.update_acl_dependencies(
            x,
            PG_PARAMETER_ACL,
            id,
            0,
            BOOTSTRAP_SUPERUSERID,
            &members(old),
            &members(new),
        )
    }
}
