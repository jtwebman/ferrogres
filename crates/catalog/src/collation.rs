//! pg_collation writes (pg_collation.c `CollationCreate`, and the catalog
//! side of ALTER COLLATION, RENAME, OWNER TO, SET SCHEMA and DROP).

use crate::ddl::{
    PG_DEPEND, PG_NAMESPACE, PG_SHDEPEND, Vals, Writer, boolean, ch, int4, name, oid, text,
};
use crate::opcmds::{o_, owner_dep, record_deps, replace};
use crate::{CatalogSnapshot, DropPlan, PgCollation};
use errors::{Result, error, sqlstate};
use storage::{Oid, Transaction};

pub const PG_COLLATION: Oid = 3456;

/// The columns of a new collation.
pub struct NewCollation<'a> {
    pub name: &'a str,
    pub namespace: Oid,
    pub owner: Oid,
    pub provider: u8,
    pub deterministic: bool,
    pub encoding: i32,
    pub collate: Option<&'a str>,
    pub ctype: Option<&'a str>,
    pub locale: Option<&'a str>,
    pub icurules: Option<&'a str>,
    pub version: Option<&'a str>,
}

impl CatalogSnapshot {
    /// The insert, dependencies and owner of `CollationCreate`.
    pub fn collation_insert(
        &self,
        x: &Transaction,
        c: &NewCollation,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.collation(i).is_some())?;
        let row: PgCollation = w.insert_row(vec![
            ("oid", oid(id)),
            ("collname", name(c.name)),
            ("collnamespace", oid(c.namespace)),
            ("collowner", oid(c.owner)),
            ("collprovider", ch(c.provider)),
            ("collisdeterministic", boolean(c.deterministic)),
            ("collencoding", int4(c.encoding)),
            ("collcollate", c.collate.and_then(text)),
            ("collctype", c.ctype.and_then(text)),
            ("colllocale", c.locale.and_then(text)),
            ("collicurules", c.icurules.and_then(text)),
            ("collversion", c.version.and_then(text)),
        ])?;
        owner_dep(&w, PG_COLLATION, id, c.owner)?;
        record_deps(
            &w,
            PG_COLLATION,
            id,
            vec![(PG_NAMESPACE, c.namespace)],
            b'n',
        )?;
        let mut rows = self.rows.clone();
        rows.collation.push(row);
        x.command_counter_increment()?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// ALTER COLLATION ... REFRESH VERSION, RENAME, OWNER TO, SET SCHEMA:
    /// set these columns and move the dependencies that follow.
    pub fn alter_collation_object(
        &self,
        x: &Transaction,
        objid: Oid,
        vals: &Vals,
    ) -> Result<CatalogSnapshot> {
        let old = self.collation(objid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for collation %u", objid
            )
        })?;
        let (old_nsp, old_owner) = (old.collnamespace, old.collowner);
        let new: PgCollation = self.update_catalog_row(x, PG_COLLATION, objid, vals)?;
        let (new_nsp, new_owner) = (new.collnamespace, new.collowner);
        let mut rows = self.rows.clone();
        replace(&mut rows.collation, |c| c.oid == objid, new);
        let w = Writer { snap: self, x };
        if new_nsp != old_nsp {
            self.delete_where(x, PG_DEPEND, 6, |v| {
                o_(v, 0) == PG_COLLATION
                    && o_(v, 1) == objid
                    && o_(v, 3) == PG_NAMESPACE
                    && o_(v, 4) == old_nsp
            })?;
            w.depend((PG_COLLATION, objid, 0), (PG_NAMESPACE, new_nsp, 0), b'n')?;
        }
        if new_owner != old_owner {
            self.delete_where(x, PG_SHDEPEND, 7, |v| {
                o_(v, 0) == self.db.oid
                    && o_(v, 1) == PG_COLLATION
                    && o_(v, 2) == objid
                    && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
            })?;
            owner_dep(&w, PG_COLLATION, objid, new_owner)?;
        }
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The collation part of `performDeletion`.
    pub(crate) fn drop_collation_objects(
        &self,
        x: &Transaction,
        plan: &DropPlan,
    ) -> Result<CatalogSnapshot> {
        let ids: Vec<Oid> = plan
            .objects
            .iter()
            .filter(|p| p.0.0 == PG_COLLATION && p.0.2 == 0)
            .map(|p| p.0.1)
            .collect();
        if ids.is_empty() {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        self.delete_where(x, PG_COLLATION, 1, |v| ids.contains(&o_(v, 0)))?;
        let mut rows = self.rows.clone();
        rows.collation.retain(|c| !ids.contains(&c.oid));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
