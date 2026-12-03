//! CREATE TABLESPACE / DROP TABLESPACE rows and directories
//! (src/backend/commands/tablespace.c `CreateTableSpace`,
//! `DropTableSpace`, `get_tablespace_oid`) and the `pg_class` statistics
//! update of VACUUM/ANALYZE (vacuum.c `vac_update_relstats`).
//!
//! The caller (the query crate) checks permissions, the location and the
//! option names. Like `database.rs`, lookups are MVCC scans of the shared
//! catalog, so other sessions' tablespaces are seen.
//!

use crate::ddl::{Writer, ch, int4, name, oid};
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, PgTablespace};
use errors::{Result, error, sqlstate};
use storage::{Oid, Transaction};
use types::Datum;

const PG_TABLESPACE: Oid = 1213;
const PG_AUTHID: Oid = 1260;
const PG_SHDEPEND: Oid = 1214;
const BOOTSTRAP_SUPERUSERID: Oid = 10;

impl CatalogSnapshot {
    /// `get_tablespace_oid` / TABLESPACEOID lookups by name.
    pub fn tablespace_by_name(&self, x: &Transaction, spc: &str) -> Result<Option<PgTablespace>> {
        Ok(self
            .scan_rows::<PgTablespace>(x)?
            .into_iter()
            .map(|r| r.1)
            .find(|t| t.spcname == spc))
    }

    /// `get_tablespace_name`.
    pub fn tablespace_name(&self, x: &Transaction, spc: Oid) -> Result<Option<String>> {
        Ok((self.scan_rows::<PgTablespace>(x)?.into_iter())
            .find(|t| t.1.oid == spc)
            .map(|t| t.1.spcname))
    }

    /// CREATE TABLESPACE after the caller's checks: the `pg_tablespace`
    /// row, the owner dependency and the directories. `options` makes the
    /// validated `name=value` items, once the OID is taken (as stock).
    pub fn create_tablespace(
        &self,
        x: &Transaction,
        spcname: &str,
        owner: Oid,
        location: &str,
        options: impl FnOnce() -> Result<Vec<String>>,
    ) -> Result<Oid> {
        if self.tablespace_by_name(x, spcname)?.is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "tablespace \"%s\" already exists", spcname
            ));
        }
        let used: Vec<Oid> = (self.scan_rows::<PgTablespace>(x)?)
            .into_iter()
            .map(|r| r.1.oid)
            .collect();
        let spcoid = self.new_oid(x, |o| used.contains(&o))?;
        let options = options()?;
        let w = Writer { snap: self, x };
        w.insert(
            PG_TABLESPACE,
            vec![
                ("oid", oid(spcoid)),
                ("spcname", name(spcname)),
                ("spcowner", oid(owner)),
                ("spcacl", None),
                ("spcoptions", crate::ddl::text_array(&options)),
            ],
        )?;
        // recordDependencyOnOwner (the bootstrap superuser is pinned).
        if owner != BOOTSTRAP_SUPERUSERID {
            w.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(0)),
                    ("classid", oid(PG_TABLESPACE)),
                    ("objid", oid(spcoid)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(owner)),
                    ("deptype", ch(b'o')),
                ],
            )?;
        }
        x.cluster().smgr.create_tablespace_dirs(spcoid, location)?;
        Ok(spcoid)
    }

    /// DROP TABLESPACE after the caller's existence and owner checks.
    pub fn drop_tablespace(&self, x: &Transaction, spc: &PgTablespace) -> Result<()> {
        self.delete_where(x, PG_TABLESPACE, 1, |v| {
            v[0].as_ref().map(|d| d.as_oid()) == Some(spc.oid)
        })?;
        // deleteSharedDependencyRecordsFor
        self.delete_where(x, PG_SHDEPEND, 4, |v| {
            v[1].as_ref().map(|d| d.as_oid()) == Some(PG_TABLESPACE)
                && v[2].as_ref().map(|d| d.as_oid()) == Some(spc.oid)
        })?;
        if !x.cluster().smgr.destroy_tablespace_dirs(spc.oid)? {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "tablespace \"%s\" is not empty", &spc.spcname
            ));
        }
        Ok(())
    }

    /// `vac_update_relstats` for the numbers VACUUM/ANALYZE know:
    /// `pg_class.relpages`, `reltuples` and, if given, `relallvisible` and
    /// `relallfrozen`, written only if one changed. Returns the new
    /// snapshot, or `None` if nothing changed. The caller increments the
    /// command counter before the next call for the same relation.
    pub fn set_rel_stats(
        &self,
        x: &Transaction,
        relid: Oid,
        pages: i32,
        tuples: f32,
        visible: Option<(i32, i32)>,
    ) -> Result<Option<CatalogSnapshot>> {
        let r = self.rel_row(relid)?;
        let (av, af) = visible.unwrap_or((r.relallvisible, r.relallfrozen));
        if (r.relpages, r.reltuples, r.relallvisible, r.relallfrozen) == (pages, tuples, av, af) {
            return Ok(None);
        }
        let mut rows = self.rows.clone();
        let new = self.update::<crate::PgClass>(
            x,
            |r| r.oid == relid,
            |_, e| {
                e.set("relpages", int4(pages));
                e.set("reltuples", Some(Datum::from_f32(tuples)));
                e.set("relallvisible", int4(av));
                e.set("relallfrozen", int4(af));
            },
        )?;
        swap_in(&mut rows.class, new, |r| r.oid);
        Ok(Some(CatalogSnapshot::new(self.db, rows)))
    }
}
