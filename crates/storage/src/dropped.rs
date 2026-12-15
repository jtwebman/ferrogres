//! Relation files removed by ended transactions, for catalog snapshots
//! older than the removal ([`crate::Cluster::locator`]), kept exactly as
//! long as such a snapshot may live (P1-375b).

use crate::{Cluster, Oid, RelFileLocator, TransactionId};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};

/// Removed files (`backend` cleared) by database, each with the next full
/// xid at its removal. One is kept while a reader may still name it: a
/// live catalog snapshot whose `pg_class` rows were read before the
/// removal ([`CatalogPin`]), or a transaction's or slot's snapshot (the
/// xid horizon). Stock needs none of this: its relcache entries are
/// rebuilt by invalidation messages.
#[derive(Default, Debug)]
pub(crate) struct DroppedFiles {
    files: HashMap<Oid, HashMap<RelFileLocator, u64>>,
    /// Live catalog snapshots' horizons by database: horizon -> count.
    pins: HashMap<Oid, BTreeMap<u64, usize>>,
    /// The bound each database's files were last pruned at.
    pruned: HashMap<Oid, u64>,
}

pub(crate) type Registry = Arc<Reg>;

/// [`DroppedFiles`] and a bit filter of its files, read without the lock:
/// every relation open asks ([`Cluster::locator`]), and the answer is
/// almost always no.
#[derive(Default, Debug)]
pub(crate) struct Reg {
    m: Mutex<DroppedFiles>,
    filter: [AtomicU64; 32],
}

impl Reg {
    fn bit(l: &RelFileLocator) -> (usize, u64) {
        let h = (l.rel ^ l.db.wrapping_mul(0x9E37_79B1) ^ l.spc.wrapping_mul(0x85EB_CA6B))
            .wrapping_mul(0x2545_F491);
        ((h >> 27) as usize, 1 << ((h >> 20) & 63))
    }

    /// The filter after a change of `d` (under its lock). Each word is
    /// stored whole, so a file still in `d` never reads as absent.
    fn refresh(&self, d: &DroppedFiles) {
        let mut words = [0u64; 32];
        for l in d.files.values().flat_map(|f| f.keys()) {
            let (w, b) = Reg::bit(l);
            words[w] |= b;
        }
        for (f, w) in self.filter.iter().zip(words) {
            f.store(w, SeqCst);
        }
    }

    fn may_contain(&self, l: &RelFileLocator) -> bool {
        let (w, b) = Reg::bit(l);
        self.filter[w].load(SeqCst) & b != 0
    }
}

fn lock(r: &Registry) -> MutexGuard<'_, DroppedFiles> {
    r.m.lock().unwrap_or_else(|e| e.into_inner())
}

impl DroppedFiles {
    /// `l` removed when the next full xid was `at`; `global`: the oldest
    /// (full) xid a transaction or slot may still read with. Prunes the
    /// files of `l`'s database nobody can name any more.
    // ponytail: a database's files are pruned at its next removal only
    // (or all at DROP DATABASE).
    fn insert(&mut self, l: RelFileLocator, at: u64, global: u64) {
        let oldest = self.pins.get(&l.db).and_then(|p| p.keys().next());
        let bound = oldest.map_or(global, |&h| h.min(global));
        let f = self.files.entry(l.db).or_default();
        f.insert(l, at);
        if self.pruned.insert(l.db, bound) != Some(bound) {
            f.retain(|_, at| *at >= bound);
        }
    }

    fn contains(&self, l: &RelFileLocator) -> bool {
        self.files.get(&l.db).is_some_and(|f| f.contains_key(l))
    }

    fn len(&self) -> usize {
        self.files.values().map(|f| f.len()).sum()
    }

    fn add_pin(&mut self, db: Oid, h: u64) {
        *self.pins.entry(db).or_default().entry(h).or_default() += 1;
    }

    fn remove_pin(&mut self, db: Oid, h: u64) {
        let Some(p) = self.pins.get_mut(&db) else {
            return;
        };
        if let Some(n) = p.get_mut(&h) {
            *n -= 1;
            if *n == 0 {
                p.remove(&h);
            }
        }
        if p.is_empty() {
            self.pins.remove(&db);
        }
    }

    /// A pin of `db`'s catalog rows read at horizon `h` (a full xid).
    fn pin(reg: &Registry, db: Oid, h: u64) -> CatalogPin {
        lock(reg).add_pin(db, h);
        CatalogPin(Some(PinInner {
            reg: reg.clone(),
            db,
            h: AtomicU64::new(h),
        }))
    }
}

/// A catalog snapshot's hold on the removed files its `pg_class` rows may
/// name: those removed by transactions that hadn't ended when the rows
/// were read (their xids are at or after the pin's horizon). Goes with
/// the rows (cloned with them); `Default` holds nothing (rows nobody
/// opens files by).
#[derive(Debug, Default)]
pub struct CatalogPin(Option<PinInner>);

#[derive(Debug)]
struct PinInner {
    reg: Registry,
    db: Oid,
    /// Changed only under `reg`'s lock.
    h: AtomicU64,
}

impl Clone for CatalogPin {
    fn clone(&self) -> Self {
        let Some(p) = &self.0 else {
            return CatalogPin(None);
        };
        let mut reg = lock(&p.reg);
        let h = p.h.load(Relaxed);
        reg.add_pin(p.db, h);
        CatalogPin(Some(PinInner {
            reg: p.reg.clone(),
            db: p.db,
            h: AtomicU64::new(h),
        }))
    }
}

impl Drop for CatalogPin {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            lock(&p.reg).remove_pin(p.db, p.h.load(Relaxed));
        }
    }
}

impl CatalogPin {
    /// The rows are the latest committed ones now (just published by a
    /// commit that changed the catalogs, under the publisher's lock):
    /// files removed by transactions that ended before now don't matter.
    pub fn advance(&self, c: &Cluster) {
        let Some(p) = &self.0 else { return };
        let h = c.full_xid(c.oldest_considered_running());
        let mut reg = lock(&p.reg);
        reg.remove_pin(p.db, p.h.swap(h, Relaxed));
        reg.add_pin(p.db, h);
    }
}

impl Cluster {
    /// `xid` (a recent one) as a full xid, by the next one's epoch.
    pub(crate) fn full_xid(&self, xid: TransactionId) -> u64 {
        let next = self.next_full_xid();
        next.saturating_sub(u64::from((next as u32).wrapping_sub(xid)))
    }

    /// A pin for `pg_class` rows of database `db` about to be read: as
    /// committed now (`xmin = None`), or with a snapshot of that xmin.
    /// Take it before reading.
    pub fn catalog_pin(&self, db: Oid, xmin: Option<TransactionId>) -> CatalogPin {
        let h = self.full_xid(xmin.unwrap_or_else(|| self.oldest_considered_running()));
        DroppedFiles::pin(&self.dropped_files, db, h)
    }

    /// `rel`'s files were removed (by an ended transaction).
    pub(crate) fn note_dropped(&self, rel: RelFileLocator) {
        let global = self.full_xid(self.oldest_considered_running());
        let at = self.next_full_xid();
        let rel = RelFileLocator {
            backend: None,
            ..rel
        };
        let mut d = lock(&self.dropped_files);
        d.insert(rel, at, global);
        self.dropped_files.refresh(&d);
    }

    /// Database `db` is gone: so are its removed files' entries.
    pub(crate) fn forget_dropped_db(&self, db: Oid) {
        let mut d = lock(&self.dropped_files);
        d.files.remove(&db);
        d.pruned.remove(&db);
        self.dropped_files.refresh(&d);
    }

    /// Whether an ended transaction removed `rel`'s files.
    pub(crate) fn file_dropped(&self, rel: RelFileLocator) -> bool {
        let rel = RelFileLocator {
            backend: None,
            ..rel
        };
        // (a removal racing this read is the same race as under the lock)
        self.dropped_files.may_contain(&rel) && lock(&self.dropped_files).contains(&rel)
    }

    /// How many removed files are remembered (tests, soak checks).
    pub fn dropped_files_len(&self) -> usize {
        lock(&self.dropped_files).len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(rel: u32) -> RelFileLocator {
        RelFileLocator {
            spc: 1663,
            db: 5,
            rel,
            backend: None,
        }
    }

    /// A catalog snapshot read before a removal keeps it however many
    /// removals follow (the FIFO before this kept the newest 65536); once
    /// it is gone, the next removal prunes everything older.
    #[test]
    fn kept_while_an_older_catalog_snapshot_lives() {
        let reg: Registry = Default::default();
        let pin = DroppedFiles::pin(&reg, 5, 100);
        let copy = pin.clone();
        drop(pin);
        lock(&reg).insert(file(1), 100, 100);
        for i in 0..70_000 {
            lock(&reg).insert(file(1000 + i), 101 + u64::from(i), 101 + u64::from(i));
        }
        assert!(lock(&reg).contains(&file(1)));
        // another database's pins don't hold this one's files
        let other = DroppedFiles::pin(&reg, 6, 1);
        drop(copy);
        lock(&reg).insert(file(2), 70_200, 70_051);
        let d = lock(&reg);
        assert!(!d.contains(&file(1)));
        assert!(d.contains(&file(2)) && d.contains(&file(1000 + 69_999)));
        assert_eq!(d.len(), 51);
        // the lock-free filter: every file in, nearly nothing else
        reg.refresh(&d);
        assert!((1000 + 69_950..1000 + 70_000).all(|r| reg.may_contain(&file(r))));
        assert!(reg.may_contain(&file(2)));
        assert!((1..100).filter(|&r| reg.may_contain(&file(r))).count() < 10);
        drop(d);
        drop(other);
        assert!(lock(&reg).pins.is_empty());
    }
}
