//! pg_statistic rows, as the planner reads them (the `STATRELATTINH`
//! syscache) and as ANALYZE and the statistics restore functions write
//! them (analyze.c `update_attstats`).

use crate::{CatalogSnapshot, PG_STATISTIC_RELID, Tuple};
use errors::Result;
use std::collections::HashMap;
use std::sync::Arc;
use storage::{Cluster, HeapScan, Oid, Transaction};

/// pg_statistic rows by `(starelid, staattnum, stainherit)`. Equal only
/// to a copy of itself, so that a snapshot whose rows were written
/// rereads them at a merge (see `fill`).
#[derive(Clone, Debug, Default)]
pub struct Statistics(pub Arc<StatMap>);

/// (`starelid`, `staattnum`, `stainherit`) to the row.
pub type StatMap = HashMap<(Oid, i16, bool), Arc<Tuple>, crate::FastHash>;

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
    scan_statistics(c, s, c.scan(s.locator(c, PG_STATISTIC_RELID)?)?)
}

/// The pg_statistic rows `scan` returns.
pub(crate) fn scan_statistics(
    c: &Cluster,
    s: &CatalogSnapshot,
    scan: HeapScan,
) -> Result<Statistics> {
    let desc = s.tuple_desc(PG_STATISTIC_RELID);
    let mut m = HashMap::default();
    for t in scan {
        let v = t?.deform(c, s, &desc)?;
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

/// pg_statistic_ext_data rows by `(stxoid, stxdinherit)` (the
/// `STATEXTDATASTXOID` syscache); equal like [`Statistics`].
#[derive(Clone, Debug, Default)]
pub struct StatExtData(pub Arc<HashMap<(Oid, bool), Arc<Tuple>>>);

impl PartialEq for StatExtData {
    fn eq(&self, o: &StatExtData) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

fn ext_key(t: &[Option<types::Datum>]) -> (Oid, bool) {
    (
        t[0].as_ref().map_or(0, |d| d.as_oid()),
        t[1].as_ref().is_some_and(|d| d.as_bool()),
    )
}

/// Every committed pg_statistic_ext_data row.
pub(crate) fn read_statext_data(c: &Cluster, s: &CatalogSnapshot) -> Result<StatExtData> {
    scan_statext_data(c, s, c.scan(s.locator(c, crate::PG_STATISTIC_EXT_DATA)?)?)
}

/// The pg_statistic_ext_data rows `scan` returns.
pub(crate) fn scan_statext_data(
    c: &Cluster,
    s: &CatalogSnapshot,
    scan: HeapScan,
) -> Result<StatExtData> {
    let desc = s.tuple_desc(crate::PG_STATISTIC_EXT_DATA);
    let mut m = HashMap::new();
    for t in scan {
        let v = t?.deform(c, s, &desc)?;
        m.insert(ext_key(&v), Arc::new(v));
    }
    Ok(StatExtData(Arc::new(m)))
}

impl CatalogSnapshot {
    /// An extended statistics object's data row (`STATEXTDATASTXOID`).
    pub fn statext_data(&self, stxoid: Oid, inh: bool) -> Option<&Tuple> {
        self.rows.statext_data.0.get(&(stxoid, inh)).map(|t| &**t)
    }

    /// Insert or replace a pg_statistic_ext_data row (`statext_store`);
    /// the snapshot that sees it.
    pub fn put_statext_data(&self, x: &Transaction, t: Tuple) -> Result<CatalogSnapshot> {
        let k = ext_key(&t);
        self.catalog_upsert(x, crate::PG_STATISTIC_EXT_DATA, |v| ext_key(v) == k, &t)?;
        x.command_counter_increment()?;
        let mut m = (*self.rows.statext_data.0).clone();
        m.insert(k, Arc::new(t));
        let mut rows = self.rows.clone();
        rows.statext_data = StatExtData(Arc::new(m));
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// Delete the data rows `del(stxoid, inh)` picks; the snapshot
    /// without them.
    pub fn clear_statext_data(
        &self,
        x: &Transaction,
        del: impl Fn(Oid, bool) -> bool,
    ) -> Result<CatalogSnapshot> {
        self.catalog_delete(x, crate::PG_STATISTIC_EXT_DATA, 2, |v| {
            let k = ext_key(v);
            del(k.0, k.1)
        })?;
        x.command_counter_increment()?;
        let mut m = (*self.rows.statext_data.0).clone();
        m.retain(|k, _| !del(k.0, k.1));
        let mut rows = self.rows.clone();
        rows.statext_data = StatExtData(Arc::new(m));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
