//! Whole-tuple access to catalogs the snapshot doesn't cache (pg_statistic,
//! pg_statistic_ext_data): read one row's values, upsert one, delete some.
//! Values are in the catalog's column order.

use crate::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use storage::{Oid, Transaction};
use types::Datum;

/// A catalog row's values by column.
pub type Tuple = Vec<Option<Datum>>;

impl CatalogSnapshot {
    /// The first visible row of `relid` that `key` accepts.
    pub fn catalog_tuple(
        &self,
        x: &Transaction,
        relid: Oid,
        key: impl Fn(&[Option<Datum>]) -> bool,
    ) -> Result<Option<Tuple>> {
        let loc = self.locator(x.cluster(), relid)?;
        let desc = self.tuple_desc(relid);
        let snap = x.snapshot();
        for t in x.scan(loc, &snap)? {
            let vals = t?.deform(x.cluster(), self, &desc)?;
            if key(&vals) {
                return Ok(Some(vals));
            }
        }
        Ok(None)
    }

    /// Replace the row `key` accepts with `vals`, or insert `vals`.
    pub fn catalog_upsert(
        &self,
        x: &Transaction,
        relid: Oid,
        key: impl Fn(&[Option<Datum>]) -> bool,
        vals: &Tuple,
    ) -> Result<()> {
        let loc = self.write_locator(x, relid)?;
        let desc = self.tuple_desc(relid);
        let snap = x.snapshot();
        for t in x.scan(loc, &snap)? {
            let t = t?;
            if key(&t.deform(x.cluster(), self, &desc)?) {
                self.tuple_update(x, relid, loc, t.tid, &desc, vals)?
                    .map_err(|f| match f {
                        storage::TmFailure::SelfModified { .. } => {
                            error!(sqlstate::INTERNAL_ERROR, "tuple already updated by self")
                        }
                        _ => error!(sqlstate::INTERNAL_ERROR, "tuple concurrently updated"),
                    })?;
                return Ok(());
            }
        }
        self.tuple_insert(x, relid, loc, &desc, vals)?;
        Ok(())
    }

    /// Delete the rows `key` accepts (looking at the first `ncols`
    /// columns); whether there were any.
    pub fn catalog_delete(
        &self,
        x: &Transaction,
        relid: Oid,
        ncols: usize,
        key: impl Fn(&[Option<Datum>]) -> bool,
    ) -> Result<bool> {
        Ok(!self.delete_where(x, relid, ncols, key)?.is_empty())
    }
}
