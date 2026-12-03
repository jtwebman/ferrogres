//! pg_statistic rows, as the planner reads them (the `STATRELATTINH`
//! syscache) and as ANALYZE and the statistics restore functions write
//! them (analyze.c `update_attstats`).

use crate::{CatalogSnapshot, PG_STATISTIC_RELID, Tuple};
use errors::Result;
use std::collections::HashMap;
use std::sync::Arc;
use storage::{Cluster, Oid, Transaction};

/// pg_statistic rows by `(starelid, staattnum, stainherit)`. Equal only
/// to a copy of itself, so that a snapshot whose rows were written
/// rereads them at a merge (see `fill`).
#[derive(Clone, Debug, Default)]
pub struct Statistics(pub Arc<HashMap<(Oid, i16, bool), Arc<Tuple>>>);

impl PartialEq for Statistics {
    fn eq(&self, o: &Statistics) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

fn key(t: &[Option<types::Datum>]) -> (Oid, i16, bool) {
    let g = |i: usize| t[i].as_ref();
    (
        g(0).map_or(0, |d| d.as_oid()),
        g(1).map_or(0, |d| d.as_i16()),
        g(2).is_some_and(|d| d.as_bool()),
    )
}

/// Every committed pg_statistic row.
pub(crate) fn read_statistics(c: &Cluster, s: &CatalogSnapshot) -> Result<Statistics> {
    let desc = s.tuple_desc(PG_STATISTIC_RELID);
    let mut m = HashMap::new();
    for t in c.scan(s.locator(c, PG_STATISTIC_RELID)?)? {
        let v = t?.deform(c, &desc)?;
        m.insert(key(&v), Arc::new(v));
    }
    Ok(Statistics(Arc::new(m)))
}

impl CatalogSnapshot {
    /// The pg_statistic row of a column (`SearchSysCache3(STATRELATTINH)`).
    pub fn statistic(&self, relid: Oid, attnum: i16, inh: bool) -> Option<&Tuple> {
        self.rows
            .statistic
            .0
            .get(&(relid, attnum, inh))
            .map(|t| &**t)
    }

    /// Insert or replace these pg_statistic rows (`update_attstats`); the
    /// snapshot that sees them.
    pub fn put_statistics(&self, x: &Transaction, rows: Vec<Tuple>) -> Result<CatalogSnapshot> {
        let mut m = (*self.rows.statistic.0).clone();
        for t in rows {
            let k = key(&t);
            self.catalog_upsert(x, PG_STATISTIC_RELID, |v| key(v) == k, &t)?;
            m.insert(k, Arc::new(t));
        }
        x.command_counter_increment()?;
        let mut rows = self.rows.clone();
        rows.statistic = Statistics(Arc::new(m));
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// Delete a column's pg_statistic row; the snapshot without it.
    pub fn clear_statistic(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        inh: bool,
    ) -> Result<CatalogSnapshot> {
        let k = (relid, attnum, inh);
        self.catalog_delete(x, PG_STATISTIC_RELID, 3, |v| key(v) == k)?;
        x.command_counter_increment()?;
        let mut m = (*self.rows.statistic.0).clone();
        m.remove(&k);
        let mut rows = self.rows.clone();
        rows.statistic = Statistics(Arc::new(m));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
