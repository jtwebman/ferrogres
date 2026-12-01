//! CREATE TABLESPACE / DROP TABLESPACE rows and directories
//! (src/backend/commands/tablespace.c `CreateTableSpace`,
//! `DropTableSpace`, `get_tablespace_oid`) and the `pg_class` statistics
//! update of VACUUM/ANALYZE (vacuum.c `vac_update_relstats`).
//!
//! The caller (the query crate) checks permissions, the location and the
//! option names. Like `database.rs`, lookups are MVCC scans of the shared
//! catalog, so other sessions' tablespaces are seen.
//!
//! ponytail: no `pg_shdepend` 'tablespace' rows for relations placed in a
//! tablespace; DROP TABLESPACE looks at this database's `pg_class` only
//! (other databases' relations show up as "is not empty" via their
//! directories). Add with the shared-dependency code.

use crate::ddl::{Writer, ch, int4, name, oid};
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, PgTablespace};
use errors::{Result, args, error, sqlstate};
use storage::{Oid, Transaction};
use types::Datum;

const PG_TABLESPACE: Oid = 1213;
const PG_AUTHID: Oid = 1260;
const PG_SHDEPEND: Oid = 1214;
const BOOTSTRAP_SUPERUSERID: Oid = 10;
/// `MAX_REPORTED_DEPS` (pg_shdepend.c).
const MAX_REPORTED_DEPS: usize = 100;

impl CatalogSnapshot {
    /// `get_tablespace_oid` / TABLESPACEOID lookups by name.
    pub fn tablespace_by_name(&self, x: &Transaction, spc: &str) -> Result<Option<PgTablespace>> {
        Ok(self
            .scan_rows::<PgTablespace>(x)?
            .into_iter()
            .map(|r| r.1)
            .find(|t| t.spcname == spc))
    }

    /// CREATE TABLESPACE after the caller's checks: the `pg_tablespace`
    /// row, the owner dependency and the directories. `options` are
    /// validated `name=value` items.
    pub fn create_tablespace(
        &self,
        x: &Transaction,
        spcname: &str,
        owner: Oid,
        location: &str,
        options: &[String],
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
        let w = Writer { snap: self, x };
        w.insert(
            PG_TABLESPACE,
            vec![
                ("oid", oid(spcoid)),
                ("spcname", name(spcname)),
                ("spcowner", oid(owner)),
                ("spcacl", None),
                ("spcoptions", crate::ddl::text_array(options)),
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
        // checkSharedDependencies, this database only.
        let mut deps: Vec<String> = self
            .rows
            .class
            .iter()
            .filter(|r| r.reltablespace == spc.oid)
            .map(|r| {
                let kind = match r.relkind {
                    b'i' | b'I' => "index",
                    b'S' => "sequence",
                    b'v' => "view",
                    b'm' => "materialized view",
                    b'f' => "foreign table",
                    b'c' => "composite type",
                    _ => "table",
                };
                format!("tablespace for {kind} {}", r.relname)
            })
            .collect();
        if !deps.is_empty() {
            let n = deps.len();
            deps.truncate(MAX_REPORTED_DEPS);
            let mut detail = deps.join("\n");
            if n > MAX_REPORTED_DEPS {
                detail.push_str(&format!("\nand {} other objects", n - MAX_REPORTED_DEPS));
            }
            return Err(error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "tablespace \"%s\" cannot be dropped because some objects depend on it",
                &spc.spcname
            )
            .detail("%s", args![detail.as_str()]));
        }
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
