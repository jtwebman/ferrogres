//! Catalog rows of the less common ALTER TABLE subcommands (tablecmds.c
//! `ATExecSetStatistics`/`SetStorage`/`SetCompression`,
//! `relation_mark_replica_identity`, `mark_index_clustered`,
//! `AlterConstrUpdateConstraintEntry`, `AlterConstrTriggerDeferrability`,
//! `ATExecAddOf`/`DropOf`). Callers check names, permissions and kinds.

use crate::ddl::*;
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, PgIndex, PgTrigger};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

/// What ALTER CONSTRAINT changes in a pg_constraint row.
#[derive(Default, Clone, Copy)]
pub struct ConstraintChange {
    /// ENFORCED / NOT ENFORCED (`convalidated` follows it).
    pub enforced: Option<bool>,
    /// `(condeferrable, condeferred)`.
    pub deferrable: Option<(bool, bool)>,
    pub noinherit: Option<bool>,
}

impl CatalogSnapshot {
    /// SET STATISTICS (`Some(target)`, `None` = default), SET STORAGE and
    /// SET COMPRESSION of one column.
    pub fn set_attribute_options(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        statistics: Option<Option<i16>>,
        storage: Option<u8>,
        compression: Option<u8>,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.update_atts(
            x,
            &mut rows,
            |a| a.attrelid == relid && a.attnum == attnum,
            |_, e| {
                if let Some(s) = statistics {
                    e.set("attstattarget", s.and_then(int2));
                }
                if let Some(s) = storage {
                    e.set("attstorage", ch(s));
                }
                if let Some(c) = compression {
                    e.set("attcompression", ch(c));
                }
            },
        )?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `relation_mark_replica_identity`: `relreplident` and the
    /// `indisreplident` flags (`index`: the one that has it).
    pub fn set_replica_identity(
        &self,
        x: &Transaction,
        relid: Oid,
        ident: u8,
        index: Oid,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        if self.rel_row(relid)?.relreplident != ident {
            self.update_class(x, &mut rows, relid, |_, e| e.set("relreplident", ch(ident)))?;
        }
        let new = self.update::<PgIndex>(
            x,
            |i| i.indrelid == relid && i.indisreplident != (i.indexrelid == index),
            |i, e| e.set("indisreplident", boolean(i.indexrelid == index)),
        )?;
        swap_in(&mut rows.index, new, |r| r.indexrelid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `mark_index_clustered`: `indisclustered` is set for `index` only
    /// (`0`: none).
    pub fn set_index_clustered(
        &self,
        x: &Transaction,
        relid: Oid,
        index: Oid,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let new = self.update::<PgIndex>(
            x,
            |i| i.indrelid == relid && i.indisclustered != (i.indexrelid == index),
            |i, e| e.set("indisclustered", boolean(i.indexrelid == index)),
        )?;
        swap_in(&mut rows.index, new, |r| r.indexrelid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `AlterConstrUpdateConstraintEntry`.
    pub fn alter_constraint_entry(
        &self,
        x: &Transaction,
        con: Oid,
        ch: ConstraintChange,
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<crate::PgConstraint>(
            x,
            |c| c.oid == con,
            |_, e| {
                if let Some(v) = ch.enforced {
                    e.set("conenforced", boolean(v));
                    e.set("convalidated", boolean(v));
                }
                if let Some((d, i)) = ch.deferrable {
                    e.set("condeferrable", boolean(d));
                    e.set("condeferred", boolean(i));
                }
                if let Some(n) = ch.noinherit {
                    e.set("connoinherit", boolean(n));
                }
            },
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.constraint, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `AlterConstrTriggerDeferrability`: the triggers of foreign key
    /// `con` that follow its deferrability (the NO ACTION and check ones).
    pub fn set_fk_triggers_deferrable(
        &self,
        x: &Transaction,
        con: Oid,
        funcs: &[&str],
        deferrable: bool,
        initdeferred: bool,
    ) -> Result<CatalogSnapshot> {
        let funcs: Vec<Oid> = funcs.iter().map(|f| self.proc_named(f)).collect();
        let new = self.update::<PgTrigger>(
            x,
            |t| t.tgconstraint == con && funcs.contains(&t.tgfoid),
            |_, e| {
                e.set("tgdeferrable", boolean(deferrable));
                e.set("tginitdeferred", boolean(initdeferred));
            },
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.trigger, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The triggers of constraint `con` (internal RI ones), for dropping.
    pub fn drop_constraint_triggers(&self, x: &Transaction, con: Oid) -> Result<CatalogSnapshot> {
        let trigs: Vec<Oid> = (self.rows.trigger.iter())
            .filter(|t| t.tgconstraint == con)
            .map(|t| t.oid)
            .collect();
        let mut rows = self.rows.clone();
        self.delete_triggers(x, &mut rows, &trigs, &[])?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `relam` and the dependency on the access method
    /// (ATExecSetAccessMethodNoStorage; swap_relation_files for a rewrite).
    pub fn set_relam(&self, x: &Transaction, relid: Oid, am: Oid) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, relid, |_, e| e.set("relam", oid(am)))?;
        self.delete_where(x, PG_DEPEND, 7, |v| {
            let o = |i: usize| v[i].as_ref().map_or(0, |d: &Datum| d.as_oid());
            o(0) == PG_CLASS && o(1) == relid && o(3) == crate::opcmds::PG_AM
        })?;
        if am != 0 {
            let w = Writer { snap: self, x };
            w.depend((PG_CLASS, relid, 0), (crate::opcmds::PG_AM, am, 0), b'n')?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `reloftype` of a table (OF type / NOT OF): the dependency on the
    /// composite type comes or goes with it.
    pub fn set_reloftype(&self, x: &Transaction, relid: Oid, typ: Oid) -> Result<CatalogSnapshot> {
        let old = self.rel_row(relid)?.reloftype;
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, relid, |_, e| e.set("reloftype", oid(typ)))?;
        if old != 0 {
            self.delete_where(x, PG_DEPEND, 7, |v| {
                let o = |i: usize| v[i].as_ref().map_or(0, |d: &Datum| d.as_oid());
                o(0) == PG_CLASS
                    && o(1) == relid
                    && o(3) == PG_TYPE
                    && o(4) == old
                    && v[6].as_ref().is_some_and(|d| d.as_char() == b'n')
            })?;
        }
        if typ != 0 {
            let w = Writer { snap: self, x };
            w.depend((PG_CLASS, relid, 0), (PG_TYPE, typ, 0), b'n')?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}

impl CatalogSnapshot {
    /// `ATExecSetTableSpace` for one relation with storage and (as stock
    /// does) its TOAST table and the TOAST index: new files in `spc`
    /// (0: the database's default), the blocks copied, the old files
    /// removed at commit.
    pub fn set_tablespace(&self, x: &Transaction, relid: Oid, spc: Oid) -> Result<CatalogSnapshot> {
        let rel = self.rel_row(relid)?.clone();
        if rel.reltablespace == spc {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        if matches!(rel.relkind, b'p' | b'I') {
            // ATExecSetTableSpaceNoStorage
            let mut rows = self.rows.clone();
            self.update_class(x, &mut rows, relid, |_, e| {
                e.set("reltablespace", oid(spc));
            })?;
            self.change_tablespace_dep(x, relid, spc)?;
            return Ok(CatalogSnapshot::new(self.db, rows));
        }
        let c = x.cluster();
        let old = self.locator(c, relid)?;
        let phys = if spc == 0 { self.db.tablespace } else { spc };
        let new = loop {
            let o = self.new_oid(x, |o| self.rel(o).is_some())?;
            let l = storage::RelFileLocator {
                spc: phys,
                rel: o,
                ..old
            };
            if !c.smgr.exists(&l, storage::Fork::Main) {
                break l;
            }
        };
        x.create_storage(new)?;
        x.copy_storage(old, new)?;
        storage::predicate::transfer_to_heap(c, &old, &new);
        x.drop_storage(old);
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, relid, |_, e| {
            e.set("reltablespace", oid(spc));
            e.set("relfilenode", oid(new.rel));
        })?;
        let mut snap = CatalogSnapshot::new(self.db, rows);
        if rel.reltoastrelid != 0 {
            x.command_counter_increment()?;
            snap = snap.set_tablespace(x, rel.reltoastrelid, spc)?;
            let idx: Vec<Oid> = (self.indexes_of(rel.reltoastrelid))
                .map(|i| i.indexrelid)
                .collect();
            for i in idx {
                x.command_counter_increment()?;
                snap = snap.set_tablespace(x, i, spc)?;
            }
        }
        Ok(snap)
    }

    /// `relpersistence` of a table's pg_class row and its indexes' (SET
    /// LOGGED / SET UNLOGGED; the files are made new by the rewrite).
    pub fn set_persistence(
        &self,
        x: &Transaction,
        relid: Oid,
        persistence: u8,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let mut rels = vec![relid];
        rels.extend(self.indexes_of(relid).map(|i| i.indexrelid));
        let new = self.update::<crate::PgClass>(
            x,
            |r| rels.contains(&r.oid),
            |_, e| e.set("relpersistence", ch(persistence)),
        )?;
        swap_in(&mut rows.class, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
