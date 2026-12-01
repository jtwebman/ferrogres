//! `pg_subtrans`: the parent xid of each subtransaction xid, 4 bytes per
//! xid (`BLCKSZ / 4` per page), 32 pages per segment file named `%04X`.
//! Matches src/backend/access/transam/subtrans.c.
//!
//! Like stock after `StartupSUBTRANS`, every page starts zeroed: nothing
//! from before our start is ever asked about, since all those xids are
//! finished. Pages we touch are written by [`Subtrans::flush`] (at
//! checkpoint, `CheckPointSUBTRANS`). ponytail: one lock, no eviction or
//! `TruncateSUBTRANS` (8 KB per 2K xids).

use crate::clog::{FIRST_NORMAL_XID, INVALID_XID, SLRU_PAGES_PER_SEGMENT};
use crate::{BLCKSZ, Smgr, TransactionId};
use errors::{Result, error, sqlstate};
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

const XACTS_PER_PAGE: u32 = BLCKSZ as u32 / 4;

#[derive(Default)]
struct Pages {
    pages: HashMap<u32, Box<[u8; BLCKSZ]>>,
    dirty: BTreeSet<u32>,
}

#[derive(Default)]
pub struct Subtrans {
    inner: Mutex<Pages>,
}

impl std::fmt::Debug for Subtrans {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Subtrans").finish_non_exhaustive()
    }
}

impl Subtrans {
    fn lock(&self) -> std::sync::MutexGuard<'_, Pages> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `ExtendSUBTRANS`: the page of a newly assigned xid exists (zeroed).
    pub fn extend(&self, xid: TransactionId) {
        let mut p = self.lock();
        let pageno = xid / XACTS_PER_PAGE;
        p.pages
            .entry(pageno)
            .or_insert_with(|| Box::new([0; BLCKSZ]));
        p.dirty.insert(pageno);
    }

    /// `SubTransSetParent`.
    pub fn set_parent(&self, xid: TransactionId, parent: TransactionId) {
        let mut p = self.lock();
        let pageno = xid / XACTS_PER_PAGE;
        let page = p
            .pages
            .entry(pageno)
            .or_insert_with(|| Box::new([0; BLCKSZ]));
        let off = (xid % XACTS_PER_PAGE) as usize * 4;
        page[off..off + 4].copy_from_slice(&parent.to_le_bytes());
        p.dirty.insert(pageno);
    }

    /// `SubTransGetParent` (0 for a top-level xid or one from before us).
    pub fn parent(&self, xid: TransactionId) -> TransactionId {
        if xid < FIRST_NORMAL_XID {
            return INVALID_XID;
        }
        let p = self.lock();
        let off = (xid % XACTS_PER_PAGE) as usize * 4;
        p.pages
            .get(&(xid / XACTS_PER_PAGE))
            .map_or(INVALID_XID, |pg| {
                u32::from_le_bytes(pg[off..off + 4].try_into().unwrap())
            })
    }

    /// `SubTransGetTopmostTransaction`.
    pub fn topmost(&self, xid: TransactionId) -> Result<TransactionId> {
        let mut cur = xid;
        loop {
            let parent = self.parent(cur);
            if parent == INVALID_XID {
                return Ok(cur);
            }
            if !crate::xact::xid_precedes(parent, cur) {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "pg_subtrans contains invalid entry: xid %u points to parent xid %u",
                    cur,
                    parent
                ));
            }
            cur = parent;
        }
    }

    /// Write and fsync the changed pages (`CheckPointSUBTRANS`).
    pub fn flush(&self, smgr: &Smgr) -> Result<()> {
        let mut p = self.lock();
        let dirty = std::mem::take(&mut p.dirty);
        let file = |pageno: u32| format!("pg_subtrans/{:04X}", pageno / SLRU_PAGES_PER_SEGMENT);
        for &pageno in &dirty {
            let off = (pageno % SLRU_PAGES_PER_SEGMENT) as u64 * BLCKSZ as u64;
            smgr.write_at(&file(pageno), off, &p.pages[&pageno][..])?;
        }
        let mut segs: Vec<String> = dirty.iter().map(|&n| file(n)).collect();
        segs.dedup();
        for s in &segs {
            smgr.sync(s)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parents_and_pages() {
        let s = Subtrans::default();
        s.set_parent(5000, 4000);
        s.set_parent(4000, 3);
        assert_eq!(s.parent(5000), 4000);
        assert_eq!(s.parent(4001), 0);
        assert_eq!(s.topmost(5000).unwrap(), 3);
        assert_eq!(s.topmost(9).unwrap(), 9);
        let dir = std::env::temp_dir().join(format!("subtrans-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("pg_subtrans")).unwrap();
        let smgr = Smgr::new(&dir);
        s.flush(&smgr).unwrap();
        // xid 5000 is on page 2: entry 904 at offset 2*8192 + 904*4.
        let b = std::fs::read(dir.join("pg_subtrans/0000")).unwrap();
        assert_eq!(b.len(), 3 * BLCKSZ);
        let at = 2 * BLCKSZ + 904 * 4;
        assert_eq!(&b[at..at + 4], &4000u32.to_le_bytes());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
