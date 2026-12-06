//! Catalog row writes that keep the catalog's own indexes
//! (src/backend/catalog/indexing.c `CatalogTupleInsert`,
//! `CatalogTupleUpdate`, `CatalogIndexInsert`). Every catalog heap insert
//! and update goes through here, so stock's syscache index scans find our
//! rows. Our heap updates are never HOT, so each new version gets an entry
//! in every index. Deletes leave the entries for VACUUM, as stock's do.

use crate::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use storage::{Attr, Oid, RelFileLocator, Tid, TmFailure, Transaction, heapam, nbtree};
use types::Datum;

impl CatalogSnapshot {
    /// `CatalogTupleInsert` into catalog `relid` stored at `loc`.
    pub(crate) fn tuple_insert(
        &self,
        x: &Transaction,
        relid: Oid,
        loc: RelFileLocator,
        desc: &[Attr],
        values: &[Option<Datum>],
    ) -> Result<Tid> {
        let tid = heapam::insert(x, loc, desc, values)?;
        x.count_catalog_write(relid, 0);
        self.index_insert(x, relid, loc, values, tid)?;
        Ok(tid)
    }

    /// `CatalogTupleUpdate`: waits for a transaction changing or locking
    /// the row (`simple_heap_update`); its failure is left to the caller.
    pub(crate) fn tuple_update(
        &self,
        x: &Transaction,
        relid: Oid,
        loc: RelFileLocator,
        tid: Tid,
        desc: &[Attr],
        values: &[Option<Datum>],
    ) -> Result<Result<Tid, TmFailure>> {
        let relname = self.rel(relid).map_or("", |r| r.relname.as_str());
        let r = heapam::update_waiting(x, loc, relname, tid, desc, values)?;
        if let Ok(new) = r {
            x.count_catalog_write(relid, 1);
            self.index_insert(x, relid, loc, values, new)?;
        }
        Ok(r)
    }

    /// `CatalogIndexInsert`: catalog indexes are plain btrees on columns
    /// (no expressions, predicates or exclusion), unique ones checked.
    fn index_insert(
        &self,
        x: &Transaction,
        relid: Oid,
        heap: RelFileLocator,
        values: &[Option<Datum>],
        tid: Tid,
    ) -> Result<()> {
        for ind in self.indexes_of(relid) {
            if !ind.indisready || self.rows.pending_reindex.contains(&ind.indexrelid) {
                continue;
            }
            let bt = self.btree(x.cluster(), ind.indexrelid)?;
            let vals: Vec<Option<Datum>> = (ind.indkey.iter())
                .map(|&k| values[k as usize - 1].clone())
                .collect();
            let dup = || {
                let mut e = error!(
                    sqlstate::UNIQUE_VIOLATION,
                    "duplicate key value violates unique constraint \"%s\"", &bt.name
                );
                e.schema = Some("pg_catalog".into());
                e.table = Some(bt.heap_name.clone());
                e.constraint = Some(bt.name.clone());
                e
            };
            nbtree::insert::insert(x, &bt, heap, &vals, tid, bt.unique, &dup)?;
        }
        Ok(())
    }
}
