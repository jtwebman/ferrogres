//! pg_conversion writes (pg_conversion.c `ConversionCreate`, and the
//! catalog side of ALTER CONVERSION RENAME / OWNER TO / SET SCHEMA and DROP).

use crate::ddl::{PG_DEPEND, PG_NAMESPACE, PG_SHDEPEND, Vals, Writer, boolean, int4, name, oid};
use crate::opcmds::{o_, owner_dep, record_deps, replace};
use crate::{CatalogSnapshot, DropPlan, PgConversion};
use errors::{Result, error, sqlstate};
use storage::{Oid, Transaction};

pub const PG_CONVERSION: Oid = 2607;
const PG_PROC: Oid = 1255;

impl CatalogSnapshot {
    /// `ConversionCreate` (the duplicate checks are the caller's).
    #[allow(clippy::too_many_arguments)]
    pub fn conversion_insert(
        &self,
        x: &Transaction,
        conname: &str,
        namespace: Oid,
        owner: Oid,
        forenc: i32,
        toenc: i32,
        proc: Oid,
        def: bool,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.conversion(i).is_some())?;
        let row: PgConversion = w.insert_row(vec![
            ("oid", oid(id)),
            ("conname", name(conname)),
            ("connamespace", oid(namespace)),
            ("conowner", oid(owner)),
            ("conforencoding", int4(forenc)),
            ("contoencoding", int4(toenc)),
            ("conproc", oid(proc)),
            ("condefault", boolean(def)),
        ])?;
        record_deps(
            &w,
            PG_CONVERSION,
            id,
            vec![(PG_PROC, proc), (PG_NAMESPACE, namespace)],
            b'n',
        )?;
        owner_dep(&w, PG_CONVERSION, id, owner)?;
        let mut rows = self.rows.clone();
        rows.conversion.push(row);
        x.command_counter_increment()?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// RENAME, OWNER TO, SET SCHEMA: set these columns and move the
    /// dependencies that follow.
    pub fn alter_conversion_object(
        &self,
        x: &Transaction,
        objid: Oid,
        vals: &Vals,
    ) -> Result<CatalogSnapshot> {
        let old = self.conversion(objid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for conversion %u", objid
            )
        })?;
        let (old_nsp, old_owner) = (old.connamespace, old.conowner);
        let new: PgConversion = self.update_catalog_row(x, PG_CONVERSION, objid, vals)?;
        let (new_nsp, new_owner) = (new.connamespace, new.conowner);
        let mut rows = self.rows.clone();
        replace(&mut rows.conversion, |c| c.oid == objid, new);
        let w = Writer { snap: self, x };
        if new_nsp != old_nsp {
            self.delete_where(x, PG_DEPEND, 6, |v| {
                o_(v, 0) == PG_CONVERSION
                    && o_(v, 1) == objid
                    && o_(v, 3) == PG_NAMESPACE
                    && o_(v, 4) == old_nsp
            })?;
            w.depend((PG_CONVERSION, objid, 0), (PG_NAMESPACE, new_nsp, 0), b'n')?;
        }
        if new_owner != old_owner {
            self.delete_where(x, PG_SHDEPEND, 7, |v| {
                o_(v, 0) == self.db.oid
                    && o_(v, 1) == PG_CONVERSION
                    && o_(v, 2) == objid
                    && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
            })?;
            owner_dep(&w, PG_CONVERSION, objid, new_owner)?;
        }
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The conversion part of `performDeletion`.
    pub(crate) fn drop_conversion_objects(
        &self,
        x: &Transaction,
        plan: &DropPlan,
    ) -> Result<CatalogSnapshot> {
        let ids: Vec<Oid> = plan
            .objects
            .iter()
            .filter(|p| p.0.0 == PG_CONVERSION && p.0.2 == 0)
            .map(|p| p.0.1)
            .collect();
        if ids.is_empty() {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        self.delete_where(x, PG_CONVERSION, 1, |v| ids.contains(&o_(v, 0)))?;
        let mut rows = self.rows.clone();
        rows.conversion.retain(|c| !ids.contains(&c.oid));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
