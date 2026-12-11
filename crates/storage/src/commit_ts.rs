//! `pg_commit_ts` (`track_commit_timestamp`): each xid's commit time
//! (timestamptz) and replication origin (u16), 10 bytes an xid, 819 a page,
//! 32 pages per segment file named `%04X`. Matches
//! src/backend/access/transam/commit_ts.c.
//!
//! Like [`crate::clog`]: pages read on first use and kept, the changed ones
//! written at checkpoint ([`CommitTs::flush`]). ponytail: one lock, no
//! eviction (8 KB per 819 xids touched since start).

use crate::clog::{FIRST_NORMAL_XID, INVALID_XID, SLRU_PAGES_PER_SEGMENT};
use crate::xact::xid_precedes;
use crate::{BLCKSZ, Smgr, TransactionId};
use errors::{Result, error, sqlstate};
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

/// `SizeOfCommitTimestampEntry`, `COMMIT_TS_XACTS_PER_PAGE`.
const ENTRY: usize = 10;
pub const XACTS_PER_PAGE: u32 = (BLCKSZ / ENTRY) as u32;
const DIR: &str = "pg_commit_ts";

/// commit_ts.h `COMMIT_TS_ZEROPAGE`, `COMMIT_TS_TRUNCATE`.
pub const ZEROPAGE: u8 = 0x00;
pub const TRUNCATE: u8 = 0x10;

fn page_no(xid: TransactionId) -> u32 {
    xid / XACTS_PER_PAGE
}

fn page_file(pageno: u32) -> (String, u64) {
    let segno = pageno / SLRU_PAGES_PER_SEGMENT;
    let off = (pageno % SLRU_PAGES_PER_SEGMENT) as u64 * BLCKSZ as u64;
    (format!("{DIR}/{segno:04X}"), off)
}

/// `CommitTsPagePrecedes`.
fn page_precedes(p1: u64, p2: u64) -> bool {
    crate::clog::xid_page_precedes(p1, p2, XACTS_PER_PAGE)
}

/// `xidLastCommit` with its time and origin.
pub type LastCommit = (TransactionId, i64, u16);

#[derive(Default)]
struct State {
    pages: HashMap<u32, Box<[u8; BLCKSZ]>>,
    dirty: BTreeSet<u32>,
    /// `commitTsShared->commitTsActive`.
    active: bool,
    /// `TransamVariables->oldestCommitTsXid` / `newestCommitTsXid`.
    oldest: TransactionId,
    newest: TransactionId,
    /// `xidLastCommit`, `dataLastCommit`.
    last: LastCommit,
}

impl State {
    /// The page, read on first use (zeros where the file has none).
    fn page(&mut self, smgr: &Smgr, pageno: u32) -> &mut [u8; BLCKSZ] {
        self.pages.entry(pageno).or_insert_with(|| {
            let (path, off) = page_file(pageno);
            let mut p = Box::new([0u8; BLCKSZ]);
            let _ = smgr.read_at(&path, off, &mut p[..]);
            p
        })
    }
}

#[derive(Default)]
pub struct CommitTs {
    inner: Mutex<State>,
}

impl std::fmt::Debug for CommitTs {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("CommitTs").finish_non_exhaustive()
    }
}

/// `error_commit_ts_disabled`.
fn disabled() -> errors::PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "could not get commit timestamp data"
    )
    .hint(
        "Make sure the configuration parameter \"%s\" is set.",
        errors::args!["track_commit_timestamp"],
    )
}

impl CommitTs {
    /// Inactive, with the checkpoint's limits (`SetCommitTsLimit`).
    pub fn new(oldest: TransactionId, newest: TransactionId) -> CommitTs {
        let c = CommitTs::default();
        let mut s = c.lock();
        (s.oldest, s.newest) = (oldest, newest);
        drop(s);
        c
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `(oldestCommitTsXid, newestCommitTsXid)` for the checkpoint record.
    pub fn limits(&self) -> (TransactionId, TransactionId) {
        let s = self.lock();
        (s.oldest, s.newest)
    }

    pub fn active(&self) -> bool {
        self.lock().active
    }

    /// `ActivateCommitTs`: from `next_xid` on, if not active already; its
    /// page exists on disk.
    pub fn activate(&self, smgr: &Smgr, next_xid: TransactionId) -> Result<()> {
        let mut s = self.lock();
        if s.active {
            return Ok(());
        }
        if s.oldest == INVALID_XID {
            (s.oldest, s.newest) = (next_xid, next_xid);
        }
        let pageno = page_no(next_xid);
        let (path, off) = page_file(pageno);
        if smgr.stat_len(&path).is_none_or(|n| n <= off) {
            s.pages.insert(pageno, Box::new([0; BLCKSZ]));
            write_page(smgr, &s, pageno)?;
        }
        s.active = true;
        Ok(())
    }

    /// `DeactivateCommitTs`: forget everything, files included.
    pub fn deactivate(&self, smgr: &Smgr) {
        let mut s = self.lock();
        *s = State::default();
        for (name, _) in smgr.list_dir(DIR).unwrap_or_default() {
            if (4..=6).contains(&name.len()) && name.bytes().all(|c| c.is_ascii_hexdigit()) {
                let _ = smgr.remove_file(&format!("{DIR}/{name}"));
            }
        }
    }

    /// `ExtendCommitTs`: zero the page of a newly assigned xid if it is
    /// the first on it. `true`: the caller logs `COMMIT_TS_ZEROPAGE`.
    pub fn extend(&self, xid: TransactionId) -> bool {
        let mut s = self.lock();
        if !s.active || (!xid.is_multiple_of(XACTS_PER_PAGE) && xid != FIRST_NORMAL_XID) {
            return false;
        }
        s.pages.insert(page_no(xid), Box::new([0; BLCKSZ]));
        s.dirty.insert(page_no(xid));
        true
    }

    /// Redo of `COMMIT_TS_ZEROPAGE` (`SimpleLruZeroAndWritePage`).
    pub fn redo_zero_page(&self, smgr: &Smgr, pageno: u32) -> Result<()> {
        let mut s = self.lock();
        s.pages.insert(pageno, Box::new([0; BLCKSZ]));
        s.dirty.remove(&pageno);
        write_page(smgr, &s, pageno)
    }

    /// `TransactionTreeSetCommitTsData`: `xids` (top first) committed at
    /// `ts` from origin `node`. Nothing when not active.
    pub fn set_tree(&self, smgr: &Smgr, xids: &[TransactionId], ts: i64, node: u16) {
        let mut s = self.lock();
        if !s.active || xids.is_empty() {
            return;
        }
        let mut entry = [0u8; ENTRY];
        entry[..8].copy_from_slice(&ts.to_le_bytes());
        entry[8..].copy_from_slice(&node.to_le_bytes());
        for &x in xids {
            let at = (x % XACTS_PER_PAGE) as usize * ENTRY;
            s.page(smgr, page_no(x))[at..at + ENTRY].copy_from_slice(&entry);
            s.dirty.insert(page_no(x));
        }
        s.last = (xids[0], ts, node);
        let newest =
            (xids.iter().copied()).fold(xids[0], |m, x| if xid_precedes(m, x) { x } else { m });
        if xid_precedes(s.newest, newest) {
            s.newest = newest;
        }
    }

    /// `TransactionIdGetCommitTsData`: commit time and origin, `None` if
    /// unknown.
    pub fn get(&self, smgr: &Smgr, xid: TransactionId) -> Result<Option<(i64, u16)>> {
        if xid == INVALID_XID {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot retrieve commit timestamp for transaction %u", xid
            ));
        }
        if xid < FIRST_NORMAL_XID {
            return Ok(None);
        }
        let mut s = self.lock();
        if !s.active {
            return Err(disabled());
        }
        if s.last.0 == xid {
            return Ok((s.last.1 != 0).then_some((s.last.1, s.last.2)));
        }
        if s.oldest == INVALID_XID || xid_precedes(xid, s.oldest) || xid_precedes(s.newest, xid) {
            return Ok(None);
        }
        let at = (xid % XACTS_PER_PAGE) as usize * ENTRY;
        let e = &s.page(smgr, page_no(xid))[at..at + ENTRY];
        let ts = i64::from_le_bytes(e[..8].try_into().unwrap());
        let node = u16::from_le_bytes(e[8..].try_into().unwrap());
        Ok((ts != 0).then_some((ts, node)))
    }

    /// `xidLastCommit` and its data, whether active or not.
    pub fn last(&self) -> LastCommit {
        self.lock().last
    }

    pub fn set_last(&self, last: LastCommit) {
        self.lock().last = last;
    }

    /// `GetLatestCommitTsData`: the last commit's xid, time and origin.
    pub fn latest(&self) -> Result<LastCommit> {
        let s = self.lock();
        if !s.active {
            return Err(disabled());
        }
        Ok(s.last)
    }

    /// `CheckPointCommitTs`: write and fsync the changed pages.
    pub fn flush(&self, smgr: &Smgr) -> Result<()> {
        let mut s = self.lock();
        let dirty = std::mem::take(&mut s.dirty);
        for (k, &pageno) in dirty.iter().enumerate() {
            if let Err(e) = write_page(smgr, &s, pageno) {
                s.dirty.extend(dirty.iter().skip(k));
                return Err(e);
            }
        }
        let mut segs: Vec<u32> = dirty.iter().map(|p| p / SLRU_PAGES_PER_SEGMENT).collect();
        segs.dedup();
        for seg in segs {
            smgr.sync(&page_file(seg * SLRU_PAGES_PER_SEGMENT).0)?;
        }
        Ok(())
    }

    /// `AdvanceOldestCommitTsXid`.
    pub fn advance_oldest(&self, xid: TransactionId) {
        let mut s = self.lock();
        if s.oldest != INVALID_XID && xid_precedes(s.oldest, xid) {
            s.oldest = xid;
        }
    }

    /// `TruncateCommitTs`'s check: would `oldest`'s cutoff remove a segment?
    pub fn truncatable(smgr: &Smgr, oldest: TransactionId) -> Option<u64> {
        let cutoff = page_no(oldest) as u64;
        let cut = cutoff - cutoff % SLRU_PAGES_PER_SEGMENT as u64;
        let any = (smgr.list_dir(DIR).unwrap_or_default().iter()).any(|(n, _)| {
            (4..=6).contains(&n.len())
                && u64::from_str_radix(n, 16).is_ok_and(|seg| {
                    let first = seg * SLRU_PAGES_PER_SEGMENT as u64;
                    page_precedes(first, cut)
                        && page_precedes(first + SLRU_PAGES_PER_SEGMENT as u64 - 1, cut)
                })
        });
        any.then_some(cutoff)
    }

    /// `SimpleLruTruncate` of `pg_commit_ts` before page `cutoff`
    /// (`latest`: the newest page), dropping cached pages of removed segments.
    pub fn truncate(&self, smgr: &Smgr, cutoff: u64, latest: u64) -> Result<()> {
        let gone = crate::clog::slru_truncate(smgr, DIR, false, cutoff, latest, &page_precedes)?;
        let mut s = self.lock();
        let per = SLRU_PAGES_PER_SEGMENT;
        s.pages.retain(|p, _| !gone.contains(&((p / per) as u64)));
        s.dirty.retain(|p| !gone.contains(&((p / per) as u64)));
        Ok(())
    }
}

impl crate::Cluster {
    /// `track_commit_timestamp` as the server starts with it (xlog.c
    /// `CompleteCommitTsInitialization`): on activates `pg_commit_ts`, off
    /// removes it. [`Cluster::report_parameters`] records the change.
    pub fn set_track_commit_timestamp(&self, on: bool) -> Result<()> {
        if on {
            self.commit_ts
                .activate(&self.smgr, self.next_full_xid() as u32)?;
        } else {
            self.commit_ts.deactivate(&self.smgr);
        }
        Ok(())
    }

    /// xlog.c `XLogReportParameters` at startup: `[wal_level (0 minimal,
    /// 1 replica, 2 logical), wal_log_hints, max_connections,
    /// max_worker_processes, max_wal_senders, max_prepared_transactions,
    /// max_locks_per_transaction, track_commit_timestamp]`.
    pub fn report_parameters(&self, p: [u32; 8]) -> Result<()> {
        self.slots.set_wal_level_logical(p[0] >= 2);
        self.buffers
            .with_wal(true, |w, smgr| w.report_parameters(smgr, p))
    }

    /// commit_ts.c `TruncateCommitTs` after `AdvanceOldestCommitTsXid`
    /// (vacuum's oldest `datfrozenxid`): `COMMIT_TS_TRUNCATE`, then the
    /// segments before it go.
    pub(crate) fn truncate_commit_ts(&self, oldest: TransactionId) -> Result<()> {
        self.commit_ts.advance_oldest(oldest);
        let Some(cutoff) = CommitTs::truncatable(&self.smgr, oldest) else {
            return Ok(());
        };
        // xl_commit_ts_truncate {pageno int64, oldestXid}
        let mut r = crate::xlog::Record::new(crate::xlog::RM_COMMIT_TS_ID, TRUNCATE, 0);
        {
            use crate::xlog::Put;
            r.main.u64(cutoff).u32(oldest);
        }
        self.log(&r, false)?;
        let latest = page_no(self.next_full_xid() as u32) as u64;
        // (an apparent wraparound only LOGs in stock: nothing goes)
        let _ = self.commit_ts.truncate(&self.smgr, cutoff, latest);
        Ok(())
    }
}

fn write_page(smgr: &Smgr, s: &State, pageno: u32) -> Result<()> {
    let (path, off) = page_file(pageno);
    smgr.write_at(&path, off, &s.pages[&pageno][..])?;
    smgr.sync(&path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_get_flush() {
        let dir = std::env::temp_dir().join(format!("commit-ts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(DIR)).unwrap();
        let smgr = Smgr::new(&dir);
        let c = CommitTs::new(0, 0);
        assert!(c.get(&smgr, 900).is_err()); // not active
        c.activate(&smgr, 900).unwrap();
        assert!(dir.join("pg_commit_ts/0000").exists());
        assert!(!c.extend(901));
        assert!(c.extend(2 * XACTS_PER_PAGE));
        c.set_tree(&smgr, &[900, 902], 1234, 0);
        c.set_tree(&smgr, &[901], 5678, 0);
        assert_eq!(c.get(&smgr, 900).unwrap(), Some((1234, 0)));
        assert_eq!(c.get(&smgr, 902).unwrap(), Some((1234, 0)));
        assert_eq!(c.get(&smgr, 899).unwrap(), None); // before oldest
        assert_eq!(c.get(&smgr, 903).unwrap(), None); // after newest
        assert_eq!(c.get(&smgr, 2).unwrap(), None);
        assert!(c.get(&smgr, 0).is_err());
        assert_eq!(c.latest().unwrap(), (901, 5678, 0));
        c.flush(&smgr).unwrap();
        // a fresh cache reads it back
        let d = CommitTs::new(900, 902);
        d.activate(&smgr, 1000).unwrap();
        assert_eq!(d.get(&smgr, 901).unwrap(), Some((5678, 0)));
        d.deactivate(&smgr);
        assert!(!dir.join("pg_commit_ts/0000").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
