//! `pg_xact` (commit log): 2 status bits per xid, 4 xids per byte,
//! `BLCKSZ` bytes per page, 32 pages per segment file named `%04X`.
//! Matches src/backend/access/transam/clog.c and slru.c `SlruFileName`.
//!
//! [`Clog`] is the shared SLRU buffer pool: pages are read on first use and
//! kept; pages we change are written back by [`Clog::flush`] (at checkpoint).
//! ponytail: one lock, no eviction (8 KB per 32K xids, so small).
//!
//! Asynchronous commits (`synchronous_commit = off`) leave their commit
//! LSN per group of [`XACTS_PER_LSN_GROUP`] xids (clog.c `group_lsn`):
//! a page goes to disk only after WAL is flushed past its groups' LSNs, and
//! a hint bit waits for that flush ([`Clog::commit_lsn`]).

use crate::{BLCKSZ, Smgr, TransactionId, smgr::file_error};
use errors::{Result, args, error, sqlstate};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

pub const SLRU_PAGES_PER_SEGMENT: u32 = 32;
const XACTS_PER_BYTE: u32 = 4;
pub const XACTS_PER_PAGE: u32 = BLCKSZ as u32 * XACTS_PER_BYTE;
/// `CLOG_XACTS_PER_LSN_GROUP`.
const XACTS_PER_LSN_GROUP: u32 = 32;

/// Special xids (src/include/access/transam.h).
pub const INVALID_XID: TransactionId = 0;
pub const BOOTSTRAP_XID: TransactionId = 1;
pub const FROZEN_XID: TransactionId = 2;
pub const FIRST_NORMAL_XID: TransactionId = 3;

/// `XidStatus` (src/include/access/clog.h).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XidStatus {
    InProgress,
    Committed,
    Aborted,
    SubCommitted,
}

fn page_no(xid: TransactionId) -> u32 {
    xid / XACTS_PER_PAGE
}

/// A page's segment file and offset in it.
fn page_file(pageno: u32) -> (String, u64) {
    let segno = pageno / SLRU_PAGES_PER_SEGMENT;
    let off = (pageno % SLRU_PAGES_PER_SEGMENT) as u64 * BLCKSZ as u64;
    (format!("pg_xact/{segno:04X}"), off)
}

/// Byte index and bit shift of an xid within its page.
fn bits(xid: TransactionId) -> (usize, u32) {
    (
        ((xid % XACTS_PER_PAGE) / XACTS_PER_BYTE) as usize,
        (xid % XACTS_PER_BYTE) * 2,
    )
}

#[derive(Default)]
struct Pages {
    pages: HashMap<u32, Box<[u8; BLCKSZ]>>,
    dirty: HashSet<u32>,
    /// The latest async commit LSN of each xid group (xid / 32) whose WAL
    /// may not be flushed yet; groups whose LSN is flushed are dropped.
    lsns: HashMap<u32, u64>,
}

impl Pages {
    /// The page holding `xid`, read on first use (`SimpleLruReadPage`).
    fn page(&mut self, smgr: &Smgr, xid: TransactionId) -> Result<&mut [u8; BLCKSZ]> {
        use std::collections::hash_map::Entry;
        Ok(match self.pages.entry(page_no(xid)) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(read_page(smgr, page_no(xid), xid)?),
        })
    }
}

#[derive(Default)]
pub struct Clog {
    inner: Mutex<Pages>,
}

impl std::fmt::Debug for Clog {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Clog").finish_non_exhaustive()
    }
}

fn read_page(smgr: &Smgr, pageno: u32, xid: TransactionId) -> Result<Box<[u8; BLCKSZ]>> {
    let (path, off) = page_file(pageno);
    let detail = |e: errors::PgError| {
        e.detail(
            "Could not access commit status of transaction %u.",
            args![xid],
        )
    };
    let mut page = Box::new([0u8; BLCKSZ]);
    let n = smgr.read_at(&path, off, &mut page[..]).map_err(|e| {
        let (code, m) = file_error(&e);
        use std::io::ErrorKind::{NotFound, PermissionDenied};
        detail(if matches!(e.kind(), NotFound | PermissionDenied) {
            error!(code, "could not open file \"%s\": %m", &path, m)
        } else {
            error!(
                code,
                "could not read from file \"%s\" at offset %d: %m", &path, off, m
            )
        })
    })?;
    if n != BLCKSZ {
        return Err(detail(error!(
            sqlstate::INTERNAL_ERROR,
            "could not read from file \"%s\" at offset %d: read too few bytes", path, off
        )));
    }
    Ok(page)
}

/// slru.c `SimpleLruTruncate` + `SlruScanDirCbDeleteCutoff`: remove the
/// segment files of `dir` (`long`: 15-digit names) whose pages all precede
/// `cutoff`'s segment, by `precedes` (`PagePrecedes`). Nothing goes if the
/// cutoff passes `latest`, the newest page (`Err` with the LOG message).
/// Returns the segment numbers removed.
pub(crate) fn slru_truncate(
    smgr: &Smgr,
    dir: &str,
    long: bool,
    cutoff: u64,
    latest: u64,
    precedes: &dyn Fn(u64, u64) -> bool,
) -> std::result::Result<Vec<u64>, errors::PgError> {
    let per = SLRU_PAGES_PER_SEGMENT as u64;
    let cutoff = cutoff - cutoff % per;
    if precedes(latest, cutoff) {
        return Err(errors::report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "could not truncate directory \"%s\": apparent wraparound",
            dir
        ));
    }
    let gone = deletable_segments(smgr, dir, long, cutoff, precedes);
    for (name, _) in &gone {
        // SlruInternalDeleteSegment: an unlink failure is ignored
        let _ = smgr.remove_file(&format!("{dir}/{name}"));
    }
    Ok(gone.into_iter().map(|g| g.1).collect())
}

/// The segment files of `dir` whose pages all precede `cutoff`
/// (`SlruMayDeleteSegment`), as (file name, segment number).
fn deletable_segments(
    smgr: &Smgr,
    dir: &str,
    long: bool,
    cutoff: u64,
    precedes: &dyn Fn(u64, u64) -> bool,
) -> Vec<(String, u64)> {
    let per = SLRU_PAGES_PER_SEGMENT as u64;
    let mut out = Vec::new();
    for (name, _) in smgr.list_dir(dir).unwrap_or_default() {
        // SlruCorrectSegmentFilenameLength
        let len_ok = if long {
            name.len() == 15
        } else {
            (4..=6).contains(&name.len())
        };
        if !len_ok || !name.bytes().all(|c| c.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(segno) = u64::from_str_radix(&name, 16) else {
            continue;
        };
        let first = segno * per;
        if precedes(first, cutoff) && precedes(first + per - 1, cutoff) {
            out.push((name, segno));
        }
    }
    out
}

impl crate::Cluster {
    /// clog.c `TruncateCLOG`: if a `pg_xact` segment before `oldest`'s
    /// (the oldest `datfrozenxid`, of database `db`) can go,
    /// `CLOG_TRUNCATE` (flushed) and then the segments go.
    pub(crate) fn truncate_clog(&self, oldest: TransactionId, db: u32) -> Result<()> {
        let cutoff = page_no(oldest) as u64;
        // SlruScanDirCbReportPresence
        let cut = cutoff - cutoff % SLRU_PAGES_PER_SEGMENT as u64;
        if deletable_segments(&self.smgr, "pg_xact", false, cut, &page_precedes).is_empty() {
            return Ok(());
        }
        // WriteTruncateXlogRec: xl_clog_truncate {pageno int64,
        // oldestXact, oldestXactDb}
        let mut r = crate::xlog::Record::new(crate::xlog::RM_CLOG_ID, 0x10, 0);
        {
            use crate::xlog::Put;
            r.main.u64(cutoff).u32(oldest).u32(db);
        }
        self.log(&r, true)?;
        let latest = page_no(self.next_full_xid() as u32) as u64;
        // (SimpleLruTruncate's LOG for an apparent wraparound: nothing goes)
        let _ = self.clog.truncate(&self.smgr, cutoff, latest);
        Ok(())
    }
}

/// clog.c `CLOGPagePrecedes`.
pub(crate) fn page_precedes(p1: u64, p2: u64) -> bool {
    xid_page_precedes(p1, p2, XACTS_PER_PAGE)
}

/// `CLOGPagePrecedes` / `SubTransPagePrecedes` for an SLRU of
/// `per_page` xids a page.
pub(crate) fn xid_page_precedes(p1: u64, p2: u64, per_page: u32) -> bool {
    let x = |p: u64| {
        (p as u32)
            .wrapping_mul(per_page)
            .wrapping_add(FIRST_NORMAL_XID + 1)
    };
    let (x1, x2) = (x(p1), x(p2));
    crate::xact::xid_precedes(x1, x2)
        && crate::xact::xid_precedes(x1, x2.wrapping_add(per_page - 1))
}

impl Clog {
    /// `TruncateCLOG`'s removal, for redo of `CLOG_TRUNCATE`: segments
    /// before `cutoff`'s go, and their cached pages with them. `latest`:
    /// the newest page.
    pub(crate) fn truncate(
        &self,
        smgr: &Smgr,
        cutoff: u64,
        latest: u64,
    ) -> std::result::Result<(), errors::PgError> {
        let gone = slru_truncate(smgr, "pg_xact", false, cutoff, latest, &page_precedes)?;
        let mut p = self.lock();
        let per = SLRU_PAGES_PER_SEGMENT;
        p.pages.retain(|pg, _| !gone.contains(&((pg / per) as u64)));
        p.dirty.retain(|pg| !gone.contains(&((pg / per) as u64)));
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Pages> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `TransactionIdGetStatus` for a normal xid.
    pub fn status(&self, smgr: &Smgr, xid: TransactionId) -> Result<XidStatus> {
        let mut p = self.lock();
        let page = p.page(smgr, xid)?;
        let (byte, shift) = bits(xid);
        Ok(match (page[byte] >> shift) & 3 {
            0 => XidStatus::InProgress,
            1 => XidStatus::Committed,
            2 => XidStatus::Aborted,
            _ => XidStatus::SubCommitted,
        })
    }

    /// `TransactionIdSetTreeStatus` for a top-level xid without subxacts.
    pub fn set(&self, smgr: &Smgr, xid: TransactionId, status: XidStatus) -> Result<()> {
        self.set_tree(smgr, &[xid], status)
    }

    /// `TransactionIdSetTreeStatus`: a transaction and its subtransactions
    /// (`xids`, top first) all at once. Stock goes through `SUB_COMMITTED`
    /// when they span pages so readers never see half a commit; holding
    /// the one lock for all of them does the same here.
    pub fn set_tree(&self, smgr: &Smgr, xids: &[TransactionId], status: XidStatus) -> Result<()> {
        self.set_tree_lsn(smgr, xids, status, 0)
    }

    /// [`Self::set_tree`] for an asynchronous commit whose record ends at
    /// `lsn` (`TransactionIdAsyncCommitTree`; 0: flushed already).
    pub fn set_tree_lsn(
        &self,
        smgr: &Smgr,
        xids: &[TransactionId],
        status: XidStatus,
        lsn: u64,
    ) -> Result<()> {
        let mut p = self.lock();
        let v = match status {
            XidStatus::InProgress => 0,
            XidStatus::Committed => 1,
            XidStatus::Aborted => 2,
            XidStatus::SubCommitted => 3,
        };
        for &xid in xids {
            p.page(smgr, xid)?;
        }
        for &xid in xids {
            let pageno = page_no(xid);
            let (byte, shift) = bits(xid);
            let b = &mut p.pages.get_mut(&pageno).unwrap()[byte];
            *b = (*b & !(3 << shift)) | (v << shift);
            p.dirty.insert(pageno);
            // matches clog.c TransactionIdSetStatusBit (group_lsn)
            if lsn != 0 {
                let g = p.lsns.entry(xid / XACTS_PER_LSN_GROUP).or_default();
                *g = (*g).max(lsn);
            }
        }
        Ok(())
    }

    /// `TransactionIdGetCommitLSN`: the WAL that must be flushed before a
    /// hint bit may say `xid` committed (0: nothing to wait for).
    pub fn commit_lsn(&self, xid: TransactionId) -> u64 {
        let p = self.lock();
        if p.lsns.is_empty() {
            return 0;
        }
        p.lsns
            .get(&(xid / XACTS_PER_LSN_GROUP))
            .copied()
            .unwrap_or(0)
    }

    /// `ExtendCLOG`: zero the page of a newly assigned xid if it is the
    /// first xid on that page.
    pub fn extend(&self, xid: TransactionId) {
        if !xid.is_multiple_of(XACTS_PER_PAGE) && xid != FIRST_NORMAL_XID {
            return;
        }
        let mut p = self.lock();
        p.pages.insert(page_no(xid), Box::new([0; BLCKSZ]));
        p.dirty.insert(page_no(xid));
    }

    /// Write and fsync the changed pages (`CheckPointCLOG`), during
    /// recovery (no asynchronous commits to wait for).
    pub fn flush(&self, smgr: &Smgr) -> Result<()> {
        self.flush_after_wal(smgr, |_| Ok(()))
    }

    /// Write and fsync the changed pages (`CheckPointCLOG`), each after
    /// `wal_flush` made WAL durable up to its async commits' LSN
    /// (slru.c `SlruPhysicalWritePage`'s `XLogFlush(max_lsn)`).
    pub fn flush_after_wal(
        &self,
        smgr: &Smgr,
        wal_flush: impl FnOnce(u64) -> Result<()>,
    ) -> Result<()> {
        // copies of the dirty pages, written outside the lock: a commit
        // after the copy makes its page dirty again
        let (mut dirty, pages, max_lsn) = {
            let mut p = self.lock();
            let mut dirty: Vec<u32> = p.dirty.drain().collect();
            dirty.sort();
            let pages: Vec<Box<[u8; BLCKSZ]>> = dirty.iter().map(|n| p.pages[n].clone()).collect();
            let per = XACTS_PER_PAGE / XACTS_PER_LSN_GROUP;
            let max_lsn = (p.lsns.iter())
                .filter(|(g, _)| dirty.binary_search(&(**g / per)).is_ok())
                .fold(0, |m, (_, &l)| m.max(l));
            (dirty, pages, max_lsn)
        };
        let unwritten = |k: usize| self.lock().dirty.extend(&dirty[k..]);
        if max_lsn != 0 {
            if let Err(e) = wal_flush(max_lsn) {
                unwritten(0);
                return Err(e);
            }
            // flushed: those hints may be set now
            self.lock().lsns.retain(|_, l| *l > max_lsn);
        }
        for (k, (&pageno, page)) in dirty.iter().zip(&pages).enumerate() {
            let (path, off) = page_file(pageno);
            if let Err(e) = smgr.write_at(&path, off, &page[..]) {
                // still dirty: the next checkpoint writes them
                unwritten(k);
                return Err(e);
            }
        }
        dirty.dedup_by_key(|n| *n / SLRU_PAGES_PER_SEGMENT);
        for &pageno in &dirty {
            smgr.sync(&page_file(pageno).0)?;
        }
        Ok(())
    }
}

/// `TransactionIdGetStatus` straight from disk, no cache.
pub fn status(smgr: &Smgr, xid: TransactionId) -> Result<XidStatus> {
    Clog::default().status(smgr, xid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_removes_whole_old_segments() {
        let dir = std::env::temp_dir().join(format!("slru-trunc-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("pg_xact")).unwrap();
        for f in ["0000", "0001", "0002", "0003", "junk"] {
            std::fs::write(dir.join("pg_xact").join(f), b"x").unwrap();
        }
        let smgr = Smgr::new(&dir);
        // the cutoff page 70 is in segment 2: segments 0 and 1 go
        let gone = slru_truncate(&smgr, "pg_xact", false, 70, 100, &page_precedes).unwrap();
        let mut left: Vec<String> = (smgr.list_dir("pg_xact").unwrap().into_iter())
            .map(|e| e.0)
            .collect();
        left.sort();
        assert_eq!(
            (gone.len(), left),
            (2, vec!["0002".into(), "0003".into(), "junk".into()])
        );
        // a cutoff past the newest page: apparent wraparound, nothing goes
        assert!(slru_truncate(&smgr, "pg_xact", false, 200, 100, &page_precedes).is_err());
        assert!(page_precedes(0, 32) && !page_precedes(32, 32) && !page_precedes(40, 32));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn page_math() {
        assert_eq!(
            (page_file(page_no(3)), bits(3)),
            (("pg_xact/0000".into(), 0), (0, 6))
        );
        assert_eq!(page_file(page_no(32768)), ("pg_xact/0000".into(), 8192));
        // xid 1048576 = page 32 = first page of segment 1.
        let x = 1048576 + 9;
        assert_eq!(
            (page_file(page_no(x)), bits(x)),
            (("pg_xact/0001".into(), 0), (2, 2))
        );
        assert_eq!(page_file(page_no(u32::MAX)).0, "pg_xact/0FFF");
    }

    #[test]
    fn set_and_flush() {
        let dir = std::env::temp_dir().join(format!("clog-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("pg_xact")).unwrap();
        let smgr = Smgr::new(&dir);
        let c = Clog::default();
        c.extend(XACTS_PER_PAGE * 33); // page 1 of segment 1
        c.set(&smgr, XACTS_PER_PAGE * 33 + 5, XidStatus::Committed)
            .unwrap();
        c.set(&smgr, XACTS_PER_PAGE * 33 + 6, XidStatus::Aborted)
            .unwrap();
        c.flush(&smgr).unwrap();
        assert_eq!(
            status(&smgr, XACTS_PER_PAGE * 33 + 5).unwrap(),
            XidStatus::Committed
        );
        assert_eq!(
            status(&smgr, XACTS_PER_PAGE * 33 + 6).unwrap(),
            XidStatus::Aborted
        );
        assert_eq!(
            status(&smgr, XACTS_PER_PAGE * 33 + 7).unwrap(),
            XidStatus::InProgress
        );
        assert_eq!(
            std::fs::metadata(dir.join("pg_xact/0001")).unwrap().len(),
            2 * BLCKSZ as u64
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
