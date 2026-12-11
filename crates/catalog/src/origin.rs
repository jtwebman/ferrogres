//! pg_replication_origin rows (replication/logical/origin.c
//! `replorigin_create`, `replorigin_drop_by_name`, `replorigin_by_name`).
//! A shared catalog read straight from its heap: the progress itself is
//! storage's (`storage::origin`).

use crate::CatalogSnapshot;
use crate::ddl::*;
use errors::Result;
use storage::{Oid, Transaction};

pub const PG_REPLICATION_ORIGIN: Oid = 6000;

impl CatalogSnapshot {
    /// Every origin `(roident, roname)` the transaction sees now.
    pub fn replication_origins(&self, x: &Transaction) -> Result<Vec<(Oid, String)>> {
        let loc = self.write_locator(x, PG_REPLICATION_ORIGIN)?;
        let desc = self.tuple_desc(PG_REPLICATION_ORIGIN);
        let snap = x.snapshot();
        let mut out = Vec::new();
        for t in x.scan(loc, &snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            let id = v[0].as_ref().map_or(0, |d| d.as_oid());
            let name = v[1].as_ref().map_or(String::new(), |d| {
                String::from_utf8_lossy(d.as_bytes()).into_owned()
            });
            out.push((id, name));
        }
        Ok(out)
    }

    /// The origin's row.
    pub fn replication_origin_insert(&self, x: &Transaction, id: Oid, name: &str) -> Result<()> {
        let w = Writer { snap: self, x };
        w.insert(
            PG_REPLICATION_ORIGIN,
            vec![("roident", oid(id)), ("roname", text(name))],
        )
        .map(drop)
    }

    /// Remove origin `id`'s row.
    pub fn replication_origin_delete(&self, x: &Transaction, id: Oid) -> Result<()> {
        self.delete_where(x, PG_REPLICATION_ORIGIN, 1, |v| {
            v[0].as_ref().is_some_and(|d| d.as_oid() == id)
        })
        .map(drop)
    }
}
