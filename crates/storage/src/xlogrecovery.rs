//! Crash recovery (src/backend/access/transam/xlogrecovery.c
//! `InitWalRecovery`/`PerformWalRecovery`, xlog.c `StartupXLOG`): replay
//! the WAL from the last checkpoint's redo point to its end, then write an
//! end-of-recovery checkpoint (a shutdown checkpoint, as stock's
//! `CHECKPOINT_END_OF_RECOVERY`), so the folder opens as cleanly shut down.
//!
//! Redo goes through a buffer pool of `shared_buffers` frames ([`Redo`],
//! the replay side of xlogutils.c `XLogReadBufferForRedo`): full-page
//! images are restored first, a page whose LSN is at least the record's
//! end is skipped, the pages of the record being replayed stay pinned, and
//! a victim is written out at once (its records are on disk already, so
//! there is no WAL to flush). What is still dirty is written and fsynced
//! at the end. The resource managers
//! replayed: XLOG, Transaction (two-phase too: [`crate::twophase`]), Storage, CLOG, Database (file copy, drop), RelMap,
//! MultiXact ([`crate::multixact`]), Sequence ([`crate::sequence`]),
//! Standby (nothing to do outside hot standby), Heap ([`crate::heapam_xlog`]),
//! Btree ([`crate::nbtree::xlog`]), Hash, GIN, GiST, SP-GiST and BRIN: what
//! we write, and what stock's plain DML writes. Anything else is an error naming the record.
//!
//! A page missing for a record is skipped. Stock's crash recovery does the
//! same: xlogutils.c `log_invalid_page` only remembers it, and
//! `XLogCheckInvalidPages` runs when archive recovery reaches consistency,
//! which crash recovery never does (xlogrecovery.c `reachedConsistency`).
//!
//! ponytail: crash recovery only (no archive recovery, so no invalid-page
//! table); one timeline.

use crate::bufmgr::{Pool, Tag};
use crate::clog::{Clog, FIRST_NORMAL_XID, XACTS_PER_PAGE, XidStatus};
use crate::xlog::{self, Lsn, RM_XLOG_ID};
use crate::xlogreader::{Block, Reader, Rec};
use crate::{BLCKSZ, ControlFile, Fork, RelFileLocator, Smgr, page, u32_at, u64_at};
use errors::{PgError, Result, error, report, sqlstate};

/// `XLOG_TBLSPC_CREATE`, `XLOG_TBLSPC_DROP`.
pub(crate) const XLOG_TBLSPC_CREATE: u8 = 0x00;
pub(crate) const XLOG_TBLSPC_DROP: u8 = 0x10;

fn hi(l: Lsn) -> u32 {
    (l >> 32) as u32
}
fn lo(l: Lsn) -> u32 {
    l as u32
}

/// Pages being replayed, and the counters replay moves.
pub struct Redo<'a> {
    pub smgr: &'a Smgr,
    pub(crate) pool: Pool,
    pub clog: &'a Clog,
    commit_ts: &'a crate::commit_ts::CommitTs,
    /// `TransamVariables->nextXid` (full) and `nextOid`.
    pub next_xid: u64,
    pub next_oid: u32,
    mxact: &'a crate::multixact::MultiXact,
    /// `oldestXid`, `oldestXidDB` (from checkpoint records).
    pub(crate) oldest_xid: (u32, u32),
    /// Blocks of the current record restored from their image, and the
    /// pages handed out for it (their LSN is set after the record).
    restored: Vec<u8>,
    handed: Vec<Tag>,
    /// Prepared transactions: `(fxid, state, has its file)`.
    pub(crate) twophase: Vec<(u64, Vec<u8>, bool)>,
    /// What replay has to say, for the log.
    pub(crate) warnings: Vec<PgError>,
    /// The last `XLOG_PARAMETER_CHANGE`'s settings, in `pg_control`'s
    /// order: wal_level, wal_log_hints, MaxConnections,
    /// max_worker_processes, max_wal_senders, max_prepared_xacts,
    /// max_locks_per_xact, track_commit_timestamp.
    pub(crate) params: Option<[u32; 8]>,
    /// `XLogHintBitIsNeeded()`: data checksums or `wal_log_hints`.
    hints_logged: bool,
    /// The transaction the last record ended (commit or abort): its
    /// xids, end time and whether it committed, for hot standby.
    pub(crate) ended: Option<(Vec<u32>, i64, bool)>,
    /// Hot standby: xids that changed system catalogs, and whether a
    /// record since asked for every cache to go (relation map, database,
    /// a commit's invalidation messages).
    pub(crate) catalog_xids: std::collections::HashSet<u32>,
    pub(crate) invals: bool,
    /// `reachedConsistency` (archive recovery) and
    /// `allow_in_place_tablespaces`: a missing tablespace directory is
    /// then made with a WARNING, not a PANIC.
    pub(crate) consistent: bool,
    pub(crate) in_place_tablespaces: bool,
    /// Replication origins replay advances (`replorigin_redo`, commits).
    pub(crate) origins: Option<&'a crate::origin::Origins>,
    /// The last `XLOG_LOGICAL_DECODING_STATUS_CHANGE` replayed.
    pub(crate) logical_status: Option<bool>,
}

impl<'a> Redo<'a> {
    /// Replay through `pool` into `pg_xact`, `pg_commit_ts` and
    /// `pg_multixact` as `clog`, `commit_ts` and `mxact` cache them.
    pub(crate) fn new(
        smgr: &'a Smgr,
        control: &ControlFile,
        pool: Pool,
        (clog, commit_ts, mxact): (
            &'a Clog,
            &'a crate::commit_ts::CommitTs,
            &'a crate::multixact::MultiXact,
        ),
    ) -> Redo<'a> {
        Redo {
            smgr,
            pool,
            clog,
            commit_ts,
            next_xid: control.next_xid,
            next_oid: control.next_oid,
            mxact,
            oldest_xid: (control.oldest_xid, control.oldest_xid_db),
            restored: Vec::new(),
            handed: Vec::new(),
            twophase: Vec::new(),
            warnings: Vec::new(),
            params: None,
            hints_logged: control.data_checksum_version > 0 || control.raw[184] != 0,
            ended: None,
            catalog_xids: Default::default(),
            invals: false,
            consistent: false,
            in_place_tablespaces: false,
            origins: None,
            logical_status: None,
        }
    }

    /// `smgrcreate(..., isRedo = true)`: the fork exists (directory too).
    fn create(&mut self, rel: RelFileLocator, fork: Fork) -> Result<()> {
        if !self.smgr.exists(&rel, fork) {
            self.smgr.create_dir_for(&rel)?;
            self.smgr.create(&rel, fork)?;
        }
        Ok(())
    }

    /// `XLogReadBufferExtended`: the page (pinned until the record is
    /// replayed), read or (`zero`) zeroed, the fork extended to it if
    /// needed; `None` in normal mode for a block that doesn't exist or is
    /// all zeros. `extend` (`RBM_ZERO_ON_ERROR`): a missing block is
    /// added, zeroed. Not marked dirty unless zeroed or added.
    fn buffer(
        &mut self,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        zero: bool,
        extend: bool,
    ) -> Result<Option<&mut [u8; BLCKSZ]>> {
        self.create(rel, fork)?;
        if !(self.pool).redo_buffer(self.smgr, rel, fork, blk, zero, extend)? {
            return Ok(None);
        }
        let p = self.pool.redo_frame(&(rel, fork, blk), false);
        if !zero && !extend && page::is_new(&p[..]) {
            return Ok(None);
        }
        Ok(Some(p))
    }

    /// `RestoreBlockImage` into the block's page.
    fn restore(&mut self, r: &Rec, b: &Block) -> Result<()> {
        let img = b.image.as_ref().unwrap();
        let bytes = img.page().ok_or_else(|| {
            error!(
                sqlstate::DATA_CORRUPTED,
                "could not decompress image at %X/%08X, block %d",
                hi(r.lsn),
                lo(r.lsn),
                b.id as i32
            )
        })?;
        let end = r.end;
        let p = self.buffer(b.rel, b.fork, b.blk, true, false)?.unwrap();
        p.copy_from_slice(&bytes);
        if !page::is_new(&p[..]) {
            xlog::set_page_lsn(&mut p[..], end);
        }
        Ok(())
    }

    /// `XLogReadBufferForRedo` (or `XLogInitBufferForRedo` for a block
    /// marked `WILL_INIT`: a zeroed page): the page if it needs this
    /// record replayed, `None` if it was restored from its image, is
    /// already newer (`BLK_DONE`) or doesn't exist.
    pub fn page(&mut self, r: &Rec, id: u8) -> Result<Option<&mut [u8; BLCKSZ]>> {
        self.page_ext(r, id, false)
    }

    /// Whether block `id` of the record being replayed was restored from
    /// its image (`BLK_RESTORED`).
    pub fn restored(&self, id: u8) -> bool {
        self.restored.contains(&id)
    }

    /// [`Redo::page`] for a caller that changes the page when it was
    /// restored from its image too (`BLK_NEEDS_REDO || BLK_RESTORED`).
    pub fn page_or_restored(&mut self, r: &Rec, id: u8) -> Result<Option<&mut [u8; BLCKSZ]>> {
        match r.block(id) {
            Some(b) if self.restored(id) => self.buffer(b.rel, b.fork, b.blk, false, false),
            _ => self.page(r, id),
        }
    }

    /// Block `id`'s page whatever the record did to it (a valid buffer
    /// from `XLogReadBufferForRedo`: restored, already done or replayed);
    /// `None` if it doesn't exist.
    pub fn page_any(&mut self, r: &Rec, id: u8) -> Result<Option<&mut [u8; BLCKSZ]>> {
        match r.block(id) {
            Some(b) => self.buffer(b.rel, b.fork, b.blk, false, false),
            None => Ok(None),
        }
    }

    /// freespace.c `XLogRecordPageWithFreeSpace`: heap block `heap_blk`
    /// of `rel` has `avail` bytes free. A hint: with checksums or
    /// `wal_log_hints` stock's `MarkBufferDirtyHint` doesn't dirty the page
    /// during recovery, so the change only lasts if something else (a
    /// restored `FPI_FOR_HINT` image) dirtied it.
    pub fn record_free_space(
        &mut self,
        rel: RelFileLocator,
        heap_blk: u32,
        avail: usize,
    ) -> Result<()> {
        let blk = crate::freespace::redo_block(heap_blk);
        let Some(p) = self.buffer(rel, Fork::Fsm, blk, false, true)? else {
            return Ok(());
        };
        if crate::freespace::redo_set(&mut p[..], heap_blk, avail) && !self.hints_logged {
            self.pool.redo_frame(&(rel, Fork::Fsm, blk), true);
        }
        Ok(())
    }

    /// [`Redo::page`]; `extend`: `RBM_ZERO_ON_ERROR` (a missing or all-zero
    /// block comes back zeroed).
    pub fn page_ext(&mut self, r: &Rec, id: u8, extend: bool) -> Result<Option<&mut [u8; BLCKSZ]>> {
        if self.restored.contains(&id) {
            return Ok(None);
        }
        let Some(b) = r.block(id) else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "failed to locate backup block with ID %d in WAL record", id as i32
            ));
        };
        let (tag, end) = ((b.rel, b.fork, b.blk), r.end);
        self.handed.push(tag);
        let Some(p) = self.buffer(b.rel, b.fork, b.blk, b.will_init, extend)? else {
            return Ok(None);
        };
        if end <= xlog::page_lsn(&p[..]) {
            return Ok(None);
        }
        Ok(Some(p))
    }

    /// Write and fsync everything replayed (the end-of-recovery
    /// checkpoint's `CheckPointBuffers`).
    fn finish(&mut self) -> Result<()> {
        self.pool.write_dirty(self.smgr, &mut |_| ())?;
        self.mxact.flush(self.smgr)?;
        self.commit_ts.flush(self.smgr)?;
        self.clog.flush(self.smgr)
    }

    /// `DropRelationBuffers` for every fork, then the files go.
    fn drop_rel(&mut self, rel: RelFileLocator) -> Result<()> {
        self.pool.forget(self.smgr, rel);
        self.smgr.unlink(&rel)
    }

    /// `smgrtruncate` of one fork to `n` blocks.
    fn truncate(&mut self, rel: RelFileLocator, fork: Fork, n: u32) -> Result<()> {
        self.pool.truncate_to(self.smgr, rel, fork, n)
    }

    fn advance_xid(&mut self, xid: u32) {
        advance_xid(&mut self.next_xid, xid);
    }

    /// Replay one record.
    pub(crate) fn apply(&mut self, r: &Rec) -> Result<()> {
        self.advance_xid(r.xid);
        // catalog relations keep their initdb file numbers (ponytail: a
        // rewritten catalog's new file isn't noticed)
        if r.xid != 0 && (r.blocks.iter()).any(|b| b.rel.rel < crate::xact::FIRST_NORMAL_OBJECT_ID)
        {
            self.catalog_xids.insert(r.xid);
        }
        if matches!(r.rmid, xlog::RM_RELMAP_ID | xlog::RM_DBASE_ID) {
            self.invals = true;
        }
        self.restored.clear();
        self.handed.clear();
        for b in &r.blocks {
            if b.image.as_ref().is_some_and(|i| i.apply()) {
                self.restore(r, b)?;
                self.restored.push(b.id);
            }
        }
        let done = match r.rmid {
            RM_XLOG_ID => self.xlog_redo(r)?,
            xlog::RM_XACT_ID => self.xact_redo(r)?,
            xlog::RM_SMGR_ID => self.smgr_redo(r)?,
            xlog::RM_CLOG_ID => self.clog_redo(r),
            xlog::RM_COMMIT_TS_ID => self.commit_ts_redo(r)?,
            xlog::RM_DBASE_ID => self.dbase_redo(r)?,
            xlog::RM_TBLSPC_ID => self.tblspc_redo(r)?,
            xlog::RM_MULTIXACT_ID => {
                let next_xid = &mut self.next_xid;
                let warnings = &mut self.warnings;
                let mut g = self.mxact.lock();
                let (pages, counters) = &mut *g;
                crate::multixact::redo(
                    self.smgr,
                    pages,
                    counters,
                    r,
                    &mut |x| advance_xid(next_xid, x),
                    &mut |e| warnings.push(e),
                )?
            }
            xlog::RM_RELMAP_ID => self.relmap_redo(r)?,
            // standby_redo: only hot standby needs its records.
            xlog::RM_STANDBY_ID => r.op() <= 0x20,
            xlog::RM_HEAP_ID => crate::heapam_xlog::heap_redo(self, r)?,
            xlog::RM_HEAP2_ID => crate::heapam_xlog::heap2_redo(self, r)?,
            xlog::RM_BTREE_ID => crate::nbtree::xlog::btree_redo(self, r)?,
            xlog::RM_HASH_ID => crate::hash::xlog::hash_redo(self, r)?,
            xlog::RM_GIN_ID => crate::gin::xlog::gin_redo(self, r)?,
            xlog::RM_GIST_ID => crate::gist::xlog::gist_redo(self, r)?,
            xlog::RM_SEQ_ID => crate::sequence::seq_redo(self, r)?,
            xlog::RM_SPGIST_ID => crate::spgist::xlog::spg_redo(self, r)?,
            xlog::RM_BRIN_ID => crate::brin::xlog::brin_redo(self, r)?,
            crate::generic_xlog::RM_GENERIC_ID => crate::generic_xlog::generic_redo(self, r)?,
            // logicalmsg_redo: logical decoding only
            crate::logical::RM_LOGICALMSG_ID => r.op() == 0,
            crate::origin::RM_REPLORIGIN_ID => self.origins.is_none_or(|o| o.redo(r)),
            _ => false,
        };
        if !done {
            let name =
                (xlog::RMGR_NAMES.get(r.rmid as usize)).map_or("custom".into(), |n| n.to_string());
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot replay WAL record of resource manager \"%s\" with info %02X at %X/%08X",
                name,
                r.info as u32,
                hi(r.lsn),
                lo(r.lsn)
            ));
        }
        // PageSetLSN + MarkBufferDirty for the pages it changed, then
        // UnlockReleaseBuffer.
        for t in std::mem::take(&mut self.handed) {
            if !self.pool.redo_pinned(&t) {
                continue;
            }
            let p = self.pool.redo_frame(&t, false);
            if !page::is_new(&p[..]) && xlog::page_lsn(&p[..]) < r.end {
                xlog::set_page_lsn(&mut p[..], r.end);
                self.pool.redo_frame(&t, true);
            }
        }
        self.pool.redo_unpin(self.smgr)
    }

    /// xlog.c `xlog_redo`.
    fn xlog_redo(&mut self, r: &Rec) -> Result<bool> {
        match r.op() {
            xlog::XLOG_NEXTOID => self.next_oid = u32_at(&r.main, 0),
            xlog::XLOG_CHECKPOINT_SHUTDOWN => {
                let m = &r.main;
                self.next_xid = u64_at(m, 32);
                self.next_oid = u32_at(m, 40);
                // SetTransactionIdLimit(checkPoint.oldestXid, ...)
                self.oldest_xid = (u32_at(m, 56), u32_at(m, 60));
                self.mxact.lock().1 = crate::multixact::Counters {
                    next: u32_at(m, 44),
                    next_offset: u64_at(m, 48),
                    oldest: u32_at(m, 64),
                    oldest_db: u32_at(m, 68),
                };
            }
            xlog::XLOG_CHECKPOINT_ONLINE => {
                // The XID counter is a minimum here; OIDs follow NEXTOID.
                let m = &r.main;
                let x = u64_at(m, 32);
                if x > self.next_xid {
                    self.next_xid = x;
                }
                let mut g = self.mxact.lock();
                g.1.advance(u32_at(m, 44), u64_at(m, 48));
                if crate::xact::xid_precedes(self.oldest_xid.0, u32_at(m, 56)) {
                    self.oldest_xid = (u32_at(m, 56), u32_at(m, 60));
                }
                // MultiXactAdvanceOldest
                let oldest = u32_at(m, 64);
                if (g.1.oldest.wrapping_sub(oldest) as i32) < 0 {
                    (g.1.oldest, g.1.oldest_db) = (oldest, u32_at(m, 68));
                }
            }
            xlog::XLOG_FPI | XLOG_FPI_FOR_HINT => {
                for b in &r.blocks {
                    let apply = b.image.as_ref().map(|i| i.apply());
                    if apply == Some(false) && r.op() == XLOG_FPI_FOR_HINT {
                        continue;
                    }
                    if !self.restored.contains(&b.id) {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "unexpected XLogReadBufferForRedo result when restoring backup block"
                        ));
                    }
                }
            }
            XLOG_PARAMETER_CHANGE => {
                // xl_parameter_change {MaxConnections, max_worker_processes,
                // max_wal_senders, max_prepared_xacts, max_locks_per_xact,
                // wal_level, wal_log_hints, track_commit_timestamp}
                let m = &r.main;
                let i = |at| u32_at(m, at);
                self.params = Some([
                    i(20),
                    m[24] as u32,
                    i(0),
                    i(4),
                    i(8),
                    i(12),
                    i(16),
                    m[25] as u32,
                ]);
                // CommitTsParameterChange
                if m[25] != 0 {
                    self.commit_ts.activate(self.smgr, self.next_xid as u32)?;
                } else if self.commit_ts.active() {
                    self.commit_ts.deactivate(self.smgr);
                }
            }
            xlog::XLOG_LOGICAL_DECODING_STATUS_CHANGE => {
                self.logical_status = Some(r.main.first().is_some_and(|&b| b != 0));
            }
            // NOOP, SWITCH, BACKUP_END, RESTORE_POINT,
            // FPW_CHANGE, END_OF_RECOVERY, ASSIGN_LSN, OVERWRITE_CONTRECORD,
            // CHECKPOINT_REDO.
            _ => {}
        }
        Ok(true)
    }

    /// xact.c `xact_redo`: commit and abort (`xact_redo_commit`,
    /// `xact_redo_abort`), prepared or not, and PREPARE; the rest only
    /// matters to hot standby.
    fn xact_redo(&mut self, r: &Rec) -> Result<bool> {
        let op = r.op() & 0x70;
        match op {
            0x00 | 0x20 | 0x30 | 0x40 => {}
            0x10 => return self.prepare_redo(r).map(|()| true),
            0x50 => {
                // XLOG_XACT_ASSIGNMENT: xtop, nsubxacts, xsub[]
                let n = u32_at(&r.main, 4) as usize;
                for i in 0..n {
                    self.advance_xid(u32_at(&r.main, 8 + 4 * i));
                }
                return Ok(true);
            }
            0x60 => return Ok(true), // XLOG_XACT_INVALIDATIONS
            _ => return Ok(false),
        }
        let Some(XactEnd {
            xids,
            rels,
            invals,
            ts,
            commit,
            prepared,
            db: _,
            gid: _,
            origin,
        }) = xact_end(r)
        else {
            return Ok(false);
        };
        self.invals |= invals;
        for &x in &xids {
            self.advance_xid(x);
        }
        let status = if commit {
            XidStatus::Committed
        } else {
            XidStatus::Aborted
        };
        if commit {
            // xact_redo_commit's TransactionTreeSetCommitTsData (origin: none)
            self.commit_ts.set_tree(self.smgr, &xids, ts, 0);
        }
        self.clog.set_tree(self.smgr, &xids, status)?;
        // xact_redo_commit / xact_redo_abort: the origin's progress
        if origin.0 != 0
            && let Some(o) = self.origins
        {
            o.advance(origin.0, origin.1, r.end, false);
        }
        self.ended = Some((xids.clone(), ts, commit));
        for rel in rels {
            self.drop_rel(rel)?;
        }
        if prepared {
            // PrepareRedoRemove(xid, false)
            let fxid = crate::twophase::full_xid(self.next_xid, xids[0]);
            if let Some(i) = self.twophase.iter().position(|e| e.0 == fxid)
                && self.twophase.remove(i).2
            {
                let _ = (self.smgr).remove_file(&crate::twophase::path(fxid));
            }
        }
        Ok(true)
    }

    /// twophase.c `PrepareRedoAdd` for an `XLOG_XACT_PREPARE`: the state
    /// is kept for the end of recovery, unless its file was restored.
    fn prepare_redo(&mut self, r: &Rec) -> Result<()> {
        let s = crate::twophase::State::parse(&r.main).ok_or_else(|| {
            error!(
                sqlstate::DATA_CORRUPTED,
                "corrupted two-phase state in memory for transaction %u of epoch %u",
                r.xid,
                (self.next_xid >> 32) as u32
            )
        })?;
        for &x in std::iter::once(&s.xid).chain(&s.subxids) {
            self.advance_xid(x);
        }
        let fxid = crate::twophase::full_xid(self.next_xid, s.xid);
        if self.twophase.iter().any(|e| e.0 == fxid) {
            self.warnings.push(
                report!(
                    Warning,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "could not recover two-phase state file for transaction %u",
                    s.xid
                )
                .detail(
                    "Two-phase state file has been found in WAL record %X/%08X, but this transaction has already been restored from disk.",
                    errors::args![hi(r.lsn), lo(r.lsn)],
                ),
            );
            return Ok(());
        }
        self.twophase.push((fxid, r.main.clone(), false));
        // PrepareRedoAdd: the origin's progress
        if r.origin != 0
            && let Some(o) = self.origins
            && let Some(l) = r.main.get(56..64)
        {
            o.advance(r.origin, u64_at(l, 0), r.end, false);
        }
        Ok(())
    }

    /// storage.c `smgr_redo`.
    fn smgr_redo(&mut self, r: &Rec) -> Result<bool> {
        let m = &r.main;
        let loc = |at: usize| RelFileLocator {
            spc: u32_at(m, at),
            db: u32_at(m, at + 4),
            rel: u32_at(m, at + 8),
            backend: None,
        };
        match r.op() {
            0x10 => {
                // xl_smgr_create {rlocator, forkNum}
                let fork = match u32_at(m, 12) {
                    0 => Fork::Main,
                    1 => Fork::Fsm,
                    2 => Fork::Vm,
                    _ => Fork::Init,
                };
                self.create(loc(0), fork)?;
            }
            0x20 => {
                // xl_smgr_truncate {blkno, rlocator, flags}
                let (blkno, rel, flags) = (u32_at(m, 0), loc(4), u32_at(m, 16));
                self.create(rel, Fork::Main)?;
                if flags & 1 != 0 {
                    self.truncate(rel, Fork::Main, blkno)?;
                }
                if flags & 4 != 0 && self.smgr.exists(&rel, Fork::Fsm) {
                    // ponytail: the FSM is a hint; it goes whole (vacuum rebuilds it).
                    self.truncate(rel, Fork::Fsm, 0)?;
                }
                if flags & 2 != 0 && self.smgr.exists(&rel, Fork::Vm) {
                    self.truncate_vm(rel, blkno)?;
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `visibilitymap_prepare_truncate` + truncate: the map keeps bits for
    /// heap blocks below `heap_blocks` only.
    fn truncate_vm(&mut self, rel: RelFileLocator, heap_blocks: u32) -> Result<()> {
        const PER_PAGE: u32 = (BLCKSZ as u32 - page::HEADER_SIZE as u32) * 4;
        let (blk, rest) = (heap_blocks / PER_PAGE, heap_blocks % PER_PAGE);
        if rest == 0 {
            return self.truncate(rel, Fork::Vm, blk);
        }
        if let Some(p) = self.buffer(rel, Fork::Vm, blk, false, false)? {
            let byte = page::HEADER_SIZE + rest as usize / 4;
            p[byte] &= !(0xFFu8 << ((rest % 4) * 2));
            p[byte + 1..].fill(0);
            self.pool.redo_frame(&(rel, Fork::Vm, blk), true);
        }
        self.truncate(rel, Fork::Vm, blk + 1)
    }

    /// commit_ts.c `commit_ts_redo`.
    fn commit_ts_redo(&mut self, r: &Rec) -> Result<bool> {
        let pageno = u64_at(&r.main, 0);
        match r.op() {
            crate::commit_ts::ZEROPAGE => {
                self.commit_ts.redo_zero_page(self.smgr, pageno as u32)?
            }
            // xl_commit_ts_truncate {pageno int64, oldestXid}
            crate::commit_ts::TRUNCATE => {
                self.commit_ts.advance_oldest(u32_at(&r.main, 8));
                if let Err(e) = self.commit_ts.truncate(self.smgr, pageno, pageno) {
                    self.warnings.push(e);
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// clog.c `clog_redo`.
    fn clog_redo(&mut self, r: &Rec) -> bool {
        match r.op() {
            0x00 => self
                .clog
                .extend((u64_at(&r.main, 0) as u32).wrapping_mul(XACTS_PER_PAGE)),
            // CLOG_TRUNCATE {pageno int64, oldestXact, oldestXactDb}
            0x10 => {
                let latest = self.next_xid as u32 / XACTS_PER_PAGE;
                if let Err(e) = (self.clog).truncate(self.smgr, u64_at(&r.main, 0), latest as u64) {
                    self.warnings.push(e);
                }
            }
            _ => return false,
        }
        true
    }

    /// dbcommands.c `dbase_redo`: file-copy creation and drop.
    /// tablespace.c `tblspc_redo`: the directories made or removed
    /// (what a hot standby's temporary files keep is a LOG).
    fn tblspc_redo(&mut self, r: &Rec) -> Result<bool> {
        let Some(oid) = r.main.get(..4).map(|_| u32_at(&r.main, 0)) else {
            return Ok(false);
        };
        match r.op() {
            XLOG_TBLSPC_CREATE => {
                let path = &r.main[4..];
                let path = path.split(|&b| b == 0).next().unwrap_or_default();
                self.smgr
                    .create_tablespace_dirs_redo(oid, &String::from_utf8_lossy(path))?;
            }
            XLOG_TBLSPC_DROP => {
                let w = &mut self.warnings;
                if !self
                    .smgr
                    .destroy_tablespace_dirs_redo(oid, &mut |e| w.push(e))
                {
                    w.push(
                        PgError::new(
                            errors::Severity::Log,
                            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                            "directories for tablespace %u could not be removed",
                            errors::args![oid],
                        )
                        .hint(
                            "You can remove the directories manually if necessary.",
                            vec![],
                        ),
                    );
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn dbase_redo(&mut self, r: &Rec) -> Result<bool> {
        let m = &r.main;
        match r.op() {
            0x00 => {
                // xl_dbase_create_file_copy_rec {db, spc, src_db, src_spc}
                let dst = crate::smgr::db_path(u32_at(m, 4), u32_at(m, 0));
                let src = crate::smgr::db_path(u32_at(m, 12), u32_at(m, 8));
                // The source as replayed so far, on disk.
                let src_db = crate::Db {
                    oid: u32_at(m, 8),
                    tablespace: u32_at(m, 12),
                };
                self.pool.flush_db(self.smgr, src_db)?;
                self.forget_dir(u32_at(m, 4), u32_at(m, 0));
                self.smgr.remove_dir(&dst).map_err(|e| io_error(&dst, &e))?;
                if let Some((parent, _)) = dst.rsplit_once('/') {
                    self.create_dbdir(parent, true)?;
                }
                self.create_dbdir(&src, false)?;
                self.smgr.copy_dir(&src, &dst)?;
                self.smgr.sync_dir(&dst)?;
            }
            0x20 => {
                // xl_dbase_drop_rec {db, ntablespaces, tablespace_ids[]}
                let db = u32_at(m, 0);
                for i in 0..u32_at(m, 4) as usize {
                    let spc = u32_at(m, 8 + 4 * i);
                    self.forget_dir(spc, db);
                    let path = crate::smgr::db_path(spc, db);
                    self.smgr
                        .remove_dir(&path)
                        .map_err(|e| io_error(&path, &e))?;
                }
            }
            0x10 => {
                // xl_dbase_create_wal_log_rec {db, spc}: the directory and
                // its PG_VERSION (CreateDirAndVersionFile); the files follow
                // as their own records.
                let (db, spc) = (u32_at(m, 0), u32_at(m, 4));
                let path = crate::smgr::db_path(spc, db);
                if let Some((parent, _)) = path.rsplit_once('/') {
                    self.create_dbdir(parent, true)?;
                }
                let loc = RelFileLocator {
                    spc,
                    db,
                    rel: 0,
                    backend: None,
                };
                self.smgr.create_dir_for(&loc)?;
                let path = format!("{}/PG_VERSION", crate::smgr::db_path(spc, db));
                self.smgr
                    .replace_file(&format!("{path}.tmp"), &path, b"19\n")?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// dbcommands.c `recovery_create_dbdir`: a directory a database
    /// creation needs is gone (its tablespace dropped later): made, as a
    /// plain directory (`only_tblspc`: under pg_tblspc/ only).
    fn create_dbdir(&mut self, path: &str, only_tblspc: bool) -> Result<()> {
        if self.smgr.dir_exists(path) {
            return Ok(());
        }
        if only_tblspc && !path.contains("pg_tblspc/") {
            return Err(errors::report!(
                Panic,
                sqlstate::INTERNAL_ERROR,
                "requested to created invalid directory: %s",
                path.to_string()
            ));
        }
        if self.consistent && !self.in_place_tablespaces {
            return Err(errors::report!(
                Panic,
                sqlstate::INTERNAL_ERROR,
                "missing directory \"%s\"",
                path.to_string()
            ));
        }
        if self.consistent {
            self.warnings.push(errors::report!(
                Warning,
                sqlstate::INTERNAL_ERROR,
                "creating missing directory: %s",
                path.to_string()
            ));
        }
        let mut at = String::new();
        for part in path.split('/') {
            if !at.is_empty() {
                at.push('/');
            }
            at.push_str(part);
            if !self.smgr.dir_exists(&at) {
                self.smgr.create_dir(&at).map_err(|mut e| {
                    e.severity = errors::Severity::Panic;
                    e
                })?;
            }
        }
        Ok(())
    }

    /// relmapper.c `relmap_redo`: put the logged map in place.
    fn relmap_redo(&mut self, r: &Rec) -> Result<bool> {
        let m = &r.main;
        if r.op() != crate::relmap::XLOG_RELMAP_UPDATE || m.len() < 12 {
            return Ok(false);
        }
        // xl_relmap_update {dbid, tsid, nbytes, data}
        let n = u32_at(m, 8) as usize;
        if n != crate::relmap::FILE_SIZE || m.len() < 12 + n {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "relmap_redo: wrong size %u in relmap update record", n as u32
            ));
        }
        let (db, spc) = (u32_at(m, 0), u32_at(m, 4));
        let dir = crate::relmap::dir((db != 0).then_some(crate::Db {
            oid: db,
            tablespace: spc,
        }));
        crate::relmap::write_file(self.smgr, &dir, &m[12..12 + n])?;
        Ok(true)
    }

    fn forget_dir(&mut self, spc: u32, db: u32) {
        self.pool.forget_db(crate::Db {
            oid: db,
            tablespace: spc,
        });
    }
}

const XLOG_FPI_FOR_HINT: u8 = 0xA0;
const XLOG_PARAMETER_CHANGE: u8 = 0x60;

/// `AdvanceNextFullTransactionIdPastXid`.
pub(crate) fn advance_xid(next_xid: &mut u64, xid: u32) {
    let next = *next_xid as u32;
    if xid < FIRST_NORMAL_XID || crate::xact::xid_precedes(xid, next) {
        return;
    }
    let mut epoch = *next_xid >> 32;
    if xid < next {
        epoch += 1;
    }
    *next_xid = (epoch << 32 | xid as u64) + 1;
    while (*next_xid as u32) < FIRST_NORMAL_XID {
        *next_xid += 1;
    }
}

fn io_error(path: &str, e: &std::io::Error) -> PgError {
    let (code, m) = crate::smgr::file_error(e);
    error!(code, "could not remove directory \"%s\": %m", path, m)
}

/// Recover the folder if `pg_control` says it wasn't shut down cleanly:
/// LOG messages go to `log`. Afterwards it reads as cleanly shut down.
/// Returns the pool replay went through, if it ran, and the last commit
/// replayed (`xidLastCommit` stays in shared memory), for the server to
/// take over ([`crate::bufmgr::Buffers::adopt`]).
pub fn recover(
    smgr: &Smgr,
    settings: xlog::WalSettings,
    nbuffers: usize,
    log: &mut dyn FnMut(PgError),
) -> Result<Option<(Pool, crate::commit_ts::LastCommit)>> {
    let control = ControlFile::read(smgr)?;
    if control.state == crate::control::DbState::Shutdowned {
        return Ok(None);
    }
    let mut backup = crate::backup::BackupEnd::from_control(&control.raw);
    if !backup.pending() {
        log(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "database system was not properly shut down; automatic recovery in progress"
        ));
    }
    let mut wal = xlog::Wal::new(smgr, &control.raw)?;
    wal.set_state(smgr, xlog::DB_IN_CRASH_RECOVERY)?;
    let mut reader = Reader::new(smgr, &control);
    // ReadCheckpointRecord
    let ckpt = match reader.read(control.checkpoint, None)? {
        Ok(r)
            if r.rmid == RM_XLOG_ID
                && matches!(
                    r.op(),
                    xlog::XLOG_CHECKPOINT_SHUTDOWN | xlog::XLOG_CHECKPOINT_ONLINE
                ) =>
        {
            r
        }
        _ => {
            return Err(report!(
                Panic,
                sqlstate::DATA_CORRUPTED,
                "could not locate a valid checkpoint record at %X/%08X",
                hi(control.checkpoint),
                lo(control.checkpoint)
            ));
        }
    };
    let clog = Clog::default();
    let commit_ts = crate::commit_ts::CommitTs::new(
        u32_at(&control.raw, xlog::CONTROL_CHECKPOINT_COPY + 80),
        u32_at(&control.raw, xlog::CONTROL_CHECKPOINT_COPY + 84),
    );
    let mxact = crate::multixact::MultiXact::new(&control);
    let pool = Pool::for_redo(smgr, nbuffers, control.data_checksum_version > 0);
    let origins = crate::origin::Origins::load(smgr)?;
    let mut redo = Redo::new(smgr, &control, pool, (&clog, &commit_ts, &mxact));
    redo.origins = Some(&origins);
    // StartupCommitTs
    if control.raw[xlog::CONTROL_TRACK_COMMIT_TS] != 0 {
        redo.commit_ts.activate(smgr, redo.next_xid as u32)?;
    }
    // restoreTwoPhaseData
    let clog = redo.clog;
    let states = crate::twophase::read_dir(
        smgr,
        redo.next_xid,
        &mut |x| Ok(clog.status(smgr, x)? != XidStatus::InProgress),
        log,
    )?;
    redo.twophase = states.into_iter().map(|(f, s)| (f, s, true)).collect();
    // The first record logically after the checkpoint: the redo point's
    // XLOG_CHECKPOINT_REDO, or what follows a shutdown checkpoint.
    let (mut pos, mut prev, mut last) = if control.redo < control.checkpoint {
        let r = match reader.read(control.redo, None)? {
            Ok(r) if r.rmid == RM_XLOG_ID && r.op() == xlog::XLOG_CHECKPOINT_REDO => r,
            _ => {
                return Err(report!(
                    Fatal,
                    sqlstate::DATA_CORRUPTED,
                    "unexpected record type found at redo point %X/%08X",
                    hi(control.redo),
                    lo(control.redo)
                ));
            }
        };
        log(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "redo starts at %X/%08X",
            hi(r.lsn),
            lo(r.lsn)
        ));
        redo.apply(&r)?;
        (r.end, Some(r.lsn), r.lsn)
    } else {
        (ckpt.end, Some(ckpt.lsn), ckpt.lsn)
    };
    let started = std::time::Instant::now();
    let mut any = control.redo < control.checkpoint;
    loop {
        let r = match reader.read(pos, prev)? {
            Ok(r) => r,
            Err(why) => {
                log(why);
                break;
            }
        };
        if !any {
            log(report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "redo starts at %X/%08X",
                hi(r.lsn),
                lo(r.lsn)
            ));
            any = true;
        }
        redo.apply(&r)?;
        redo.warnings.drain(..).for_each(&mut *log);
        backup.replayed(&r, r.end, log);
        (prev, last) = (Some(r.lsn), r.lsn);
        pos = if r.rmid == RM_XLOG_ID && r.op() == 0x40 {
            // XLOG_SWITCH: the rest of the segment is unused.
            r.end.next_multiple_of(reader.seg_size())
        } else {
            r.end
        };
    }
    if any {
        log(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "redo done at %X/%08X system usage: %s",
            hi(last),
            lo(last),
            format!("elapsed: {:.2} s", started.elapsed().as_secs_f64())
        ));
    } else {
        log(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "redo is not required"
        ));
    }
    backup.check_end()?;
    redo.finish()?;
    // The end-of-recovery checkpoint's CheckPointTwoPhase: startup
    // restores the prepared transactions from their files.
    for (fxid, state, ondisk) in &redo.twophase {
        if !ondisk {
            crate::twophase::write_file(smgr, *fxid, state)?;
        }
    }
    // ResetUnloggedRelations(UNLOGGED_RELATION_CLEANUP | INIT), and the
    // temporary relations of the sessions that died (RemovePgTempFiles).
    smgr.reset_unlogged()?;
    // The end-of-recovery checkpoint: what follows the last good record
    // is overwritten.
    let end = if last == ckpt.lsn && !any {
        ckpt.end
    } else {
        pos
    };
    let mut wal = wal.at(smgr, end, last)?;
    wal.settings = settings;
    // crash recovery recovers to the end of WAL: minRecoveryPoint and
    // the backup's start and end go
    wal.control[144..180].fill(0);
    if let Some(p) = redo.params {
        // xlog_redo's ControlFile update for XLOG_PARAMETER_CHANGE: from
        // `wal_level` (offset 180) on, booleans in their first byte.
        for (k, v) in p.into_iter().enumerate() {
            let at = 180 + 4 * k;
            if k == 1 || k == 7 {
                wal.control[at] = v as u8;
            } else {
                wal.control[at..at + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
    }
    let (next_xid, next_oid) = (redo.next_xid, redo.next_oid);
    wal.set_multi(mxact.counters());
    wal.set_oldest_xid(redo.oldest_xid.0, redo.oldest_xid.1);
    wal.set_commit_ts(redo.commit_ts.limits());
    // the slots keep their WAL (StartupReplicationSlots runs before redo)
    wal.slot_min_lsn = crate::slot::Slots::load(smgr)?.checkpoint(smgr)?;
    origins.checkpoint(smgr)?;
    if let Some(on) = redo.logical_status {
        wal.set_logical_decoding(on);
    }
    wal.checkpoint(smgr, true, next_xid, next_oid, 0)?;
    let last = redo.commit_ts.last();
    Ok(Some((redo.pool, last)))
}

/// A commit or abort record, prepared or not (xact.c `ParseCommitRecord`,
/// `ParseAbortRecord`).
pub(crate) struct XactEnd {
    /// The transaction (a prepared one's `twophase_xid`), then its
    /// subtransactions.
    pub xids: Vec<u32>,
    pub rels: Vec<RelFileLocator>,
    /// It carries invalidation messages.
    pub invals: bool,
    /// `xact_time`.
    pub ts: i64,
    pub commit: bool,
    pub prepared: bool,
    /// `XACT_XINFO_HAS_DBINFO`'s database.
    pub db: Option<u32>,
    /// A prepared transaction's GID (`XACT_XINFO_HAS_GID`).
    pub gid: Option<String>,
    /// The record's replication origin (0: none) and `xl_xact_origin`'s
    /// `origin_lsn`, `origin_timestamp`.
    pub origin: (u16, u64, i64),
}

/// Parse an `RM_XACT_ID` record that ends a transaction (`None`: another
/// kind, or a prepared one without its xid).
pub(crate) fn xact_end(r: &Rec) -> Option<XactEnd> {
    if r.rmid != xlog::RM_XACT_ID {
        return None;
    }
    let op = r.op() & 0x70;
    if !matches!(op, 0x00 | 0x20 | 0x30 | 0x40) {
        return None;
    }
    let prepared = op == 0x30 || op == 0x40;
    // ParseCommitRecord / ParseAbortRecord: xact_time, then the
    // optional parts in xinfo order.
    let m = &r.main;
    let mut at = 8;
    let xinfo = if r.info & 0x80 != 0 {
        at += 4;
        u32_at(m, 8)
    } else {
        0
    };
    let (mut db, mut gid) = (None, None);
    if xinfo & 1 != 0 {
        db = Some(u32_at(m, at)); // XACT_XINFO_HAS_DBINFO
        at += 8;
    }
    let mut xids = vec![r.xid];
    if xinfo & (1 << 1) != 0 {
        let n = u32_at(m, at) as usize;
        xids.extend((0..n).map(|i| u32_at(m, at + 4 + 4 * i)));
        at += 4 + 4 * n;
    }
    let mut rels = Vec::new();
    if xinfo & (1 << 2) != 0 {
        let n = u32_at(m, at) as usize;
        for i in 0..n {
            let l = at + 4 + 12 * i;
            rels.push(RelFileLocator {
                spc: u32_at(m, l),
                db: u32_at(m, l + 4),
                rel: u32_at(m, l + 8),
                backend: None,
            });
        }
        at += 4 + 12 * n;
    }
    // XACT_XINFO_HAS_DROPPED_STATS, then XACT_XINFO_HAS_INVALS: 16
    // bytes an item.
    for bit in [1 << 8, 1 << 3] {
        if xinfo & bit != 0 {
            at += 4 + 16 * u32_at(m, at) as usize;
        }
    }
    if prepared {
        if xinfo & (1 << 4) == 0 {
            return None;
        }
        // xact_redo's parsed.twophase_xid
        xids[0] = u32_at(m, at);
        at += 4;
        if xinfo & (1 << 7) != 0
            && let Some(n) = m.get(at..).and_then(|g| g.iter().position(|&c| c == 0))
        {
            // XACT_XINFO_HAS_GID
            gid = Some(String::from_utf8_lossy(&m[at..at + n]).into_owned());
            at += n + 1;
        }
    }
    let mut origin = (r.origin, 0, 0);
    if xinfo & (1 << 5) != 0
        && let Some(o) = m.get(at..at + 16)
    {
        // XACT_XINFO_HAS_ORIGIN
        origin.1 = u64::from_le_bytes(o[..8].try_into().unwrap());
        origin.2 = i64::from_le_bytes(o[8..].try_into().unwrap());
    }
    Some(XactEnd {
        origin,
        invals: xinfo & (1 << 3) != 0,
        ts: i64::from_le_bytes(m[..8].try_into().unwrap()),
        commit: op == 0x00 || op == 0x30,
        xids,
        rels,
        prepared,
        db,
        gid,
    })
}
