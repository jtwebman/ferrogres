//! Partitioning catalog rows: pg_partitioned_table (heap.c
//! `StorePartitionKey`, `RemovePartitionKeyByRelId`), a partition's
//! `relpartbound` and `relispartition` (`StorePartitionBound`), the
//! default partition (partition.c `update_default_partition_oid`), and
//! ATTACH/DETACH's pg_inherits and pg_depend rows (tablecmds.c
//! `CreateInheritance`/`RemoveInheritance` for partitions).
//!
//! The query crate resolves the key and checks the bounds; these write rows.

use crate::ddl::*;
use crate::rows::make_array;
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, PgInherits, PgPartitionedTable};
use errors::{Result, error, sqlstate};
use storage::{Oid, Transaction};
use types::Datum;

/// A resolved PARTITION BY.
#[derive(Clone, Debug, PartialEq)]
pub struct PartitionKeyDef {
    /// `h`, `l` or `r`.
    pub strategy: u8,
    /// Per key column: the column, 0 for the next expression.
    pub attrs: Vec<i16>,
    pub opclass: Vec<Oid>,
    pub collation: Vec<Oid>,
    /// `nodeToString` of the expression list.
    pub exprs: Option<String>,
    /// What the expressions use (`(classid, objid, objsubid)`), the
    /// table's own columns included.
    pub expr_deps: Vec<(Oid, Oid, i32)>,
}

impl CatalogSnapshot {
    /// `StorePartitionKey`: the pg_partitioned_table row and its
    /// dependencies (opclasses and collations normal; the key columns,
    /// also those the expressions read, internal on the table).
    pub fn store_partition_key(
        &self,
        x: &Transaction,
        relid: Oid,
        k: &PartitionKeyDef,
    ) -> Result<CatalogSnapshot> {
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let int2v = |v: &[i16]| {
            let d: Vec<Datum> = v.iter().map(|&a| Datum::from_i16(a)).collect();
            Some(make_array(21, 0, &d, 2, b's'))
        };
        let oidv = |v: &[Oid]| {
            let d: Vec<Datum> = v.iter().map(|&a| Datum::from_oid(a)).collect();
            Some(make_array(26, 0, &d, 4, b'i'))
        };
        rows.partitioned_table
            .push(w.insert_row::<PgPartitionedTable>(vec![
                ("partrelid", oid(relid)),
                ("partstrat", ch(k.strategy)),
                ("partnatts", int2(k.attrs.len() as i16)),
                ("partdefid", oid(0)),
                ("partattrs", int2v(&k.attrs)),
                ("partclass", oidv(&k.opclass)),
                ("partcollation", oidv(&k.collation)),
                ("partexprs", k.exprs.as_deref().and_then(text)),
            ])?);
        let me = (PG_CLASS, relid, 0);
        let mut normal: Vec<(Oid, Oid, i32)> = Vec::new();
        for (i, &opc) in k.opclass.iter().enumerate() {
            normal.push((crate::index::PG_OPCLASS, opc, 0));
            let c = k.collation[i];
            if c != 0 && c != DEFAULT_COLLATION_OID {
                normal.push((PG_COLLATION, c, 0));
            }
        }
        crate::index::sort_deps(&mut normal);
        for d in normal {
            w.depend(me, d, b'n')?;
        }
        for &a in k.attrs.iter().filter(|&&a| a != 0) {
            w.depend((PG_CLASS, relid, a as i32), me, b'i')?;
        }
        // recordDependencyOnSingleRelExpr(reverse_self): the table's
        // columns become internally dependent on the table.
        let (mut own, mut other): (Vec<_>, Vec<_>) = k
            .expr_deps
            .iter()
            .copied()
            .partition(|d| d.0 == PG_CLASS && d.1 == relid);
        crate::index::sort_deps(&mut own);
        crate::index::sort_deps(&mut other);
        for d in own {
            w.depend(d, me, b'i')?;
        }
        for d in other {
            w.depend(me, d, b'n')?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `StorePartitionBound`: `relpartbound` (`nodeToString` of the bound)
    /// and `relispartition`; a default partition is also recorded as its
    /// parent's `partdefid`.
    pub fn store_partition_bound(
        &self,
        x: &Transaction,
        relid: Oid,
        parent: Oid,
        bound: &str,
        is_default: bool,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, relid, |c, e| {
            e.set("relpartbound", text(bound));
            e.set("relispartition", boolean(true));
            if c.relkind == b'r' && c.relhassubclass {
                e.set("relhassubclass", boolean(false));
            }
        })?;
        if is_default {
            self.set_default_partition(x, &mut rows, parent, relid)?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `update_default_partition_oid`.
    pub(crate) fn set_default_partition(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        parent: Oid,
        def: Oid,
    ) -> Result<()> {
        let new = self.update::<PgPartitionedTable>(
            x,
            |p| p.partrelid == parent,
            |_, e| e.set("partdefid", oid(def)),
        )?;
        swap_in(&mut rows.partitioned_table, new, |p| p.partrelid);
        Ok(())
    }

    /// ATTACH PARTITION's catalog part (`CreateInheritance` +
    /// `StorePartitionBound`): the child's columns and NOT NULL
    /// constraints count the parent, the pg_inherits row, the automatic
    /// dependency, `relhassubclass`, then the bound.
    pub fn attach_partition(
        &self,
        x: &Transaction,
        child: Oid,
        parent: Oid,
        bound: &str,
        is_default: bool,
    ) -> Result<CatalogSnapshot> {
        let snap = self.add_inheritance_as(x, child, parent, b'a')?;
        x.command_counter_increment()?;
        snap.store_partition_bound(x, child, parent, bound, is_default)
    }

    /// DETACH PARTITION's catalog part (`RemoveInheritance` and
    /// `DetachPartitionFinalize`): the pg_inherits row and dependency go,
    /// `relpartbound` is cleared, and a default partition is no longer
    /// its parent's.
    /// `expect_pending`: the second part of a concurrent detach or
    /// FINALIZE (pg_inherits.c DeleteInheritsTuple's
    /// `expect_detach_pending`).
    pub fn detach_partition(
        &self,
        x: &Transaction,
        child: Oid,
        parent: Oid,
        expect_pending: bool,
    ) -> Result<CatalogSnapshot> {
        let name = self.rel(child).map_or("", |r| r.relname.as_str());
        let pending = self.pending_detach(child).is_some();
        if pending && !expect_pending {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot detach partition \"%s\"", name
            )
            .detail(
                "The partition is being detached concurrently or has an unfinished detach.",
                vec![],
            )
            .hint(FINALIZE_HINT, vec![]));
        }
        if !pending && expect_pending {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "cannot complete detaching partition \"%s\"", name
            )
            .detail("There's no pending concurrent detach.", vec![]));
        }
        let snap = self
            .remove_inheritance_as(x, child, parent, b'a')?
            .unwrap_or_else(|| CatalogSnapshot::new(self.db, self.rows.clone()));
        x.command_counter_increment()?;
        let mut rows = snap.rows.clone();
        snap.update_class(x, &mut rows, child, |_, e| {
            e.set("relpartbound", None);
            e.set("relispartition", boolean(false));
        })?;
        if snap
            .partitioned_table(parent)
            .is_some_and(|p| p.partdefid == child)
        {
            snap.set_default_partition(x, &mut rows, parent, 0)?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// DETACH ... CONCURRENTLY's first transaction (tablecmds.c
    /// `MarkInheritDetached`): `child`'s pg_inherits row under `parent`
    /// is marked detach pending; no other partition of `parent` may be.
    pub fn mark_inherit_detached(
        &self,
        x: &Transaction,
        child: Oid,
        parent: Oid,
    ) -> Result<CatalogSnapshot> {
        let rel = |o: Oid| self.rel(o).map_or("", |r| r.relname.as_str());
        for i in self.rows.inherits.iter().filter(|i| i.inhparent == parent) {
            if i.inhdetachpending {
                let nsp = (self.rel(parent))
                    .and_then(|r| self.namespace(r.relnamespace))
                    .map_or("", |n| n.nspname.as_str());
                return Err(error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "partition \"%s\" already pending detach in partitioned table \"%s.%s\"",
                    rel(i.inhrelid),
                    nsp,
                    rel(parent)
                )
                .hint(FINALIZE_HINT, vec![]));
            }
        }
        let mut new = self.update::<PgInherits>(
            x,
            |i| i.inhrelid == child && i.inhparent == parent,
            |_, e| e.set("inhdetachpending", boolean(true)),
        )?;
        if new.is_empty() {
            return Err(error!(
                sqlstate::UNDEFINED_TABLE,
                "relation \"%s\" is not a partition of relation \"%s\"",
                rel(child),
                rel(parent)
            ));
        }
        let xid = x.xid()?;
        for i in &mut new {
            i.xmin = xid;
        }
        let mut rows = self.rows.clone();
        swap_in(&mut rows.inherits, new, |i| (i.inhrelid, i.inhparent));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}

const FINALIZE_HINT: &str =
    "Use ALTER TABLE ... DETACH PARTITION ... FINALIZE to complete the pending detach operation.";
