//! Crash recovery (src/backend/access/transam/xlogrecovery.c
//! `InitWalRecovery`/`PerformWalRecovery`, xlog.c `StartupXLOG`): replay
//! the WAL from the last checkpoint's redo point to its end, then write an
//! end-of-recovery checkpoint (a shutdown checkpoint, as stock's
//! `CHECKPOINT_END_OF_RECOVERY`), so the folder opens as cleanly shut down.
//!
//! Redo goes to pages kept in memory ([`Redo`], the replay side of
//! xlogutils.c `XLogReadBufferForRedo`): full-page images are restored
//! first, a page whose LSN is at least the record's end is skipped, and
//! everything is written and fsynced at the end. The resource managers
//! replayed: XLOG, Transaction, Storage, CLOG, Database (file copy, drop), RelMap,
//! MultiXact ([`crate::multixact`]), Sequence ([`crate::sequence`]),
//! Standby (nothing to do outside hot standby), Heap ([`crate::heapam_xlog`])
//! and Btree ([`crate::nbtree::xlog`]): what we write, and what stock's
//! plain DML writes. Anything else is an error naming the record.
//!
//! ponytail: every replayed page stays in memory until the end (like
//! [`crate::bufmgr`] between checkpoints); no invalid-page bookkeeping (`log_invalid_page`: a page missing
//! for a record is skipped without checking it was dropped later), FSM
//! updates and the `pg_control` fields of `XLOG_PARAMETER_CHANGE`; one
//! timeline.

use crate::clog::{Clog, FIRST_NORMAL_XID, XACTS_PER_PAGE, XidStatus};
use crate::xlog::{self, Lsn, RM_XLOG_ID};
use crate::xlogreader::{BKPIMAGE_COMPRESSED, Block, Reader, Rec};
use crate::{BLCKSZ, ControlFile, Fork, RelFileLocator, Smgr, page, u32_at, u64_at};
use errors::{PgError, Result, error, report, sqlstate};
use std::collections::{HashMap, HashSet};

pub type Page = Box<[u8; BLCKSZ]>;
type Tag = (RelFileLocator, Fork, u32);

fn hi(l: Lsn) -> u32 {
    (l >> 32) as u32
}
fn lo(l: Lsn) -> u32 {
    l as u32
}

/// Pages being replayed, and the counters replay moves.
pub struct Redo<'a> {
    pub smgr: &'a Smgr,
    checksums: bool,
    pages: HashMap<Tag, Page>,
    nblocks: HashMap<(RelFileLocator, Fork), u32>,
    to_sync: HashSet<(RelFileLocator, Fork)>,
    pub clog: Clog,
    /// `TransamVariables->nextXid` (full) and `nextOid`.
    pub next_xid: u64,
    pub next_oid: u32,
    mxact: crate::multixact::Pages,
    multi: crate::multixact::Counters,
    /// Blocks of the current record restored from their image, and the
    /// pages handed out for it (their LSN is set after the record).
    restored: Vec<u8>,
    handed: Vec<Tag>,
}

impl<'a> Redo<'a> {
    fn new(smgr: &'a Smgr, control: &ControlFile) -> Redo<'a> {
        Redo {
            smgr,
            checksums: control.data_checksum_version > 0,
            pages: HashMap::new(),
            nblocks: HashMap::new(),
            to_sync: HashSet::new(),
            clog: Clog::default(),
            next_xid: control.next_xid,
            next_oid: control.next_oid,
            mxact: Default::default(),
            multi: crate::multixact::Counters {
                next: control.next_multi,
                next_offset: control.next_multi_offset,
                oldest: control.oldest_multi,
                oldest_db: control.oldest_multi_db,
            },
            restored: Vec::new(),
            handed: Vec::new(),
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

    fn nblocks(&mut self, rel: RelFileLocator, fork: Fork) -> Result<u32> {
        if let Some(&n) = self.nblocks.get(&(rel, fork)) {
            return Ok(n);
        }
        let n = self.smgr.nblocks(&rel, fork)?;
        self.nblocks.insert((rel, fork), n);
        Ok(n)
    }

    /// `XLogReadBufferExtended`: the page, read or (`zero`) zeroed, the
    /// fork extended to it if needed; `None` in normal mode for a block
    /// that doesn't exist or is all zeros. `extend` (`RBM_ZERO_ON_ERROR`):
    /// a missing block is added, zeroed.
    fn buffer(
        &mut self,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        zero: bool,
        extend: bool,
    ) -> Result<Option<&mut [u8; BLCKSZ]>> {
        self.create(rel, fork)?;
        let n = self.nblocks(rel, fork)?;
        let tag = (rel, fork, blk);
        if blk >= n {
            if !zero && !extend {
                return Ok(None);
            }
            for b in n..=blk {
                self.pages.insert((rel, fork, b), Box::new([0; BLCKSZ]));
            }
            self.nblocks.insert((rel, fork), blk + 1);
        } else if zero {
            self.pages.insert(tag, Box::new([0; BLCKSZ]));
        } else if !self.pages.contains_key(&tag) {
            let mut p: Page = Box::new([0; BLCKSZ]);
            self.smgr.read_block(&rel, fork, blk, &mut p)?;
            if page::verify(&p[..], blk, self.checksums).is_err() {
                return Err(error!(
                    sqlstate::DATA_CORRUPTED,
                    "invalid page in block %u of relation \"%s\"",
                    blk,
                    rel.path(fork)
                ));
            }
            self.pages.insert(tag, p);
        }
        let p = self.pages.get_mut(&tag).unwrap();
        if !zero && !extend && page::is_new(&p[..]) {
            return Ok(None);
        }
        Ok(Some(p))
    }

    /// `RestoreBlockImage` into the block's page.
    fn restore(&mut self, r: &Rec, b: &Block) -> Result<()> {
        let img = b.image.as_ref().unwrap();
        let (off, len) = (img.hole_off, img.hole_len);
        let raw = BLCKSZ - len;
        // matches xlogreader.c RestoreBlockImage
        let unpacked;
        let bytes = match img.info & BKPIMAGE_COMPRESSED {
            0 => Some(&img.bytes),
            0x04 => {
                unpacked = types::pglz::decompress(&img.bytes, raw, true);
                unpacked.as_ref()
            }
            0x08 => {
                unpacked = types::lz4::decompress_safe(&img.bytes, raw);
                unpacked.as_ref()
            }
            _ => {
                // ponytail: no zstd decoder (it would be a dependency).
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "could not restore image at %X/%08X compressed with %s not supported by build, block %d",
                    hi(r.lsn),
                    lo(r.lsn),
                    "zstd",
                    b.id as i32
                ));
            }
        }
        .filter(|u| u.len() == raw)
        .ok_or_else(|| {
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
        p[..off].copy_from_slice(&bytes[..off]);
        p[off..off + len].fill(0);
        p[off + len..].copy_from_slice(&bytes[off..]);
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

    /// Write the pages out (not fsynced: see [`Redo::finish`]) and drop
    /// them from memory.
    fn write_all(&mut self) -> Result<()> {
        let mut tags: Vec<Tag> = self.pages.keys().copied().collect();
        tags.sort_by_key(|t| (t.0.spc, t.0.db, t.0.rel, t.1 as u8, t.2));
        for t in tags {
            let mut p = self.pages.remove(&t).unwrap();
            if self.checksums && !page::is_new(&p[..]) {
                page::set_checksum(&mut p[..], t.2);
            }
            self.smgr.write_block(&t.0, t.1, t.2, &p)?;
            self.to_sync.insert((t.0, t.1));
        }
        self.nblocks.clear();
        Ok(())
    }

    /// Write and fsync everything replayed.
    fn finish(&mut self) -> Result<()> {
        self.write_all()?;
        for (rel, fork) in std::mem::take(&mut self.to_sync) {
            self.smgr.sync_rel(&rel, fork)?;
        }
        self.mxact.flush(self.smgr)?;
        self.clog.flush(self.smgr)
    }

    /// `DropRelationBuffers` for every fork, then the files go.
    fn drop_rel(&mut self, rel: RelFileLocator) -> Result<()> {
        self.pages.retain(|t, _| t.0 != rel);
        self.nblocks.retain(|t, _| t.0 != rel);
        self.smgr.unlink(&rel)
    }

    /// `smgrtruncate` of one fork to `n` blocks.
    fn truncate(&mut self, rel: RelFileLocator, fork: Fork, n: u32) -> Result<()> {
        self.pages
            .retain(|t, _| !(t.0 == rel && t.1 == fork && t.2 >= n));
        if self.nblocks(rel, fork)? > n {
            self.nblocks.insert((rel, fork), n);
        }
        self.smgr.truncate(&rel, fork, n)
    }

    fn advance_xid(&mut self, xid: u32) {
        advance_xid(&mut self.next_xid, xid);
    }

    /// Replay one record.
    fn apply(&mut self, r: &Rec) -> Result<()> {
        self.advance_xid(r.xid);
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
            xlog::RM_DBASE_ID => self.dbase_redo(r)?,
            xlog::RM_MULTIXACT_ID => {
                let next_xid = &mut self.next_xid;
                crate::multixact::redo(self.smgr, &mut self.mxact, &mut self.multi, r, &mut |x| {
                    advance_xid(next_xid, x)
                })?
            }
            xlog::RM_RELMAP_ID => self.relmap_redo(r)?,
            // standby_redo: only hot standby needs its records.
            xlog::RM_STANDBY_ID => r.op() <= 0x20,
            xlog::RM_HEAP_ID => crate::heapam_xlog::heap_redo(self, r)?,
            xlog::RM_HEAP2_ID => crate::heapam_xlog::heap2_redo(self, r)?,
            xlog::RM_BTREE_ID => crate::nbtree::xlog::btree_redo(self, r)?,
            xlog::RM_HASH_ID => crate::hash::xlog::hash_redo(self, r)?,
            xlog::RM_SEQ_ID => crate::sequence::seq_redo(self, r)?,
            xlog::RM_SPGIST_ID => crate::spgist::xlog::spg_redo(self, r)?,
            xlog::RM_BRIN_ID => crate::brin::xlog::brin_redo(self, r)?,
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
        for t in std::mem::take(&mut self.handed) {
            if let Some(p) = self.pages.get_mut(&t)
                && !page::is_new(&p[..])
                && xlog::page_lsn(&p[..]) < r.end
            {
                xlog::set_page_lsn(&mut p[..], r.end);
            }
        }
        Ok(())
    }

    /// xlog.c `xlog_redo`.
    fn xlog_redo(&mut self, r: &Rec) -> Result<bool> {
        match r.op() {
            xlog::XLOG_NEXTOID => self.next_oid = u32_at(&r.main, 0),
            xlog::XLOG_CHECKPOINT_SHUTDOWN => {
                let m = &r.main;
                self.next_xid = u64_at(m, 32);
                self.next_oid = u32_at(m, 40);
                self.multi = crate::multixact::Counters {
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
                self.multi.advance(u32_at(m, 44), u64_at(m, 48));
                // MultiXactAdvanceOldest
                let oldest = u32_at(m, 64);
                if (self.multi.oldest.wrapping_sub(oldest) as i32) < 0 {
                    (self.multi.oldest, self.multi.oldest_db) = (oldest, u32_at(m, 68));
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
            // NOOP, SWITCH, BACKUP_END, PARAMETER_CHANGE, RESTORE_POINT,
            // FPW_CHANGE, END_OF_RECOVERY, ASSIGN_LSN, OVERWRITE_CONTRECORD,
            // CHECKPOINT_REDO, LOGICAL_DECODING_STATUS_CHANGE.
            _ => {}
        }
        Ok(true)
    }

    /// xact.c `xact_redo`: commit and abort (`xact_redo_commit`,
    /// `xact_redo_abort`), the rest only matters to hot standby.
    fn xact_redo(&mut self, r: &Rec) -> Result<bool> {
        let op = r.op() & 0x70;
        match op {
            0x00 | 0x20 => {}
            0x50 => {
                // XLOG_XACT_ASSIGNMENT: xtop, nsubxacts, xsub[]
                let n = u32_at(&r.main, 4) as usize;
                for i in 0..n {
                    self.advance_xid(u32_at(&r.main, 8 + 4 * i));
                }
                return Ok(true);
            }
            0x60 => return Ok(true), // XLOG_XACT_INVALIDATIONS
            _ => return Ok(false),   // two-phase
        }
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
        if xinfo & (1 << 4) != 0 {
            return Ok(false); // XACT_XINFO_HAS_TWOPHASE
        }
        if xinfo & 1 != 0 {
            at += 8; // XACT_XINFO_HAS_DBINFO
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
        }
        for &x in &xids {
            self.advance_xid(x);
        }
        let status = if op == 0x00 {
            XidStatus::Committed
        } else {
            XidStatus::Aborted
        };
        self.clog.set_tree(self.smgr, &xids, status)?;
        for rel in rels {
            self.drop_rel(rel)?;
        }
        Ok(true)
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
        }
        self.truncate(rel, Fork::Vm, blk + 1)
    }

    /// clog.c `clog_redo`.
    fn clog_redo(&mut self, r: &Rec) -> bool {
        match r.op() {
            0x00 => self
                .clog
                .extend((u64_at(&r.main, 0) as u32).wrapping_mul(XACTS_PER_PAGE)),
            // CLOG_TRUNCATE. ponytail: old pg_xact segments stay.
            0x10 => {}
            _ => return false,
        }
        true
    }

    /// dbcommands.c `dbase_redo`: file-copy creation and drop.
    fn dbase_redo(&mut self, r: &Rec) -> Result<bool> {
        let m = &r.main;
        match r.op() {
            0x00 => {
                // xl_dbase_create_file_copy_rec {db, spc, src_db, src_spc}
                let dst = crate::smgr::db_path(u32_at(m, 4), u32_at(m, 0));
                let src = crate::smgr::db_path(u32_at(m, 12), u32_at(m, 8));
                // The source as replayed so far, on disk.
                self.write_all()?;
                self.forget_dir(u32_at(m, 4), u32_at(m, 0));
                self.smgr.remove_dir(&dst).map_err(|e| io_error(&dst, &e))?;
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
        let ours = |r: &RelFileLocator| r.spc == spc && r.db == db;
        self.pages.retain(|t, _| !ours(&t.0));
        self.nblocks.retain(|t, _| !ours(&t.0));
        self.to_sync.retain(|t| !ours(&t.0));
    }
}

const XLOG_FPI_FOR_HINT: u8 = 0xA0;

/// `AdvanceNextFullTransactionIdPastXid`.
fn advance_xid(next_xid: &mut u64, xid: u32) {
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
pub fn recover(
    smgr: &Smgr,
    settings: xlog::WalSettings,
    log: &mut dyn FnMut(PgError),
) -> Result<()> {
    let control = ControlFile::read(smgr)?;
    if control.state == crate::control::DbState::Shutdowned {
        return Ok(());
    }
    log(report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "database system was not properly shut down; automatic recovery in progress"
    ));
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
    let mut redo = Redo::new(smgr, &control);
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
    redo.finish()?;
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
    let (next_xid, next_oid) = (redo.next_xid, redo.next_oid);
    wal.set_multi(redo.multi);
    wal.checkpoint(smgr, true, next_xid, next_oid, 0)
}
