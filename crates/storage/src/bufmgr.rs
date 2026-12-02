//! A stand-in for the buffer manager (src/backend/storage/buffer/bufmgr.c):
//! every page we modify stays in memory until [`Buffers::flush`] writes it
//! (with its checksum) through smgr. Pages only read are not cached.
//!
//! ponytail: one global lock, no eviction, write-back only at checkpoint;
//! memory grows with the pages written between checkpoints. Phase 2's
//! shared buffer pool (clock sweep, per-buffer content locks, WAL-before-data)
//! replaces this module; callers only see `with_lock`/`read`/`flush`.

use crate::{BLCKSZ, Fork, RelFileLocator, Result, Smgr, page};
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

pub type Page = Box<[u8; BLCKSZ]>;
type Tag = (RelFileLocator, Fork, u32);

#[derive(Default)]
pub struct Buffers {
    inner: Mutex<Pool>,
}

impl std::fmt::Debug for Buffers {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Buffers").finish_non_exhaustive()
    }
}

/// The locked pool: modified pages plus the size of each fork including
/// blocks not yet written.
#[derive(Default)]
pub struct Pool {
    pages: HashMap<Tag, Page>,
    nblocks: HashMap<(RelFileLocator, Fork), u32>,
}

impl Pool {
    /// `RelationGetNumberOfBlocks`, counting extensions not yet on disk.
    pub fn nblocks(&mut self, smgr: &Smgr, rel: RelFileLocator, fork: Fork) -> Result<u32> {
        if let Some(&n) = self.nblocks.get(&(rel, fork)) {
            return Ok(n);
        }
        let n = if fork != Fork::Main && !smgr.exists(&rel, fork) {
            0
        } else {
            smgr.nblocks(&rel, fork)?
        };
        self.nblocks.insert((rel, fork), n);
        Ok(n)
    }

    /// A page to modify (`ReadBuffer` + exclusive lock + `MarkBufferDirty`).
    /// Disk pages are checked like a scan checks them.
    pub fn page(
        &mut self,
        smgr: &Smgr,
        checksums: bool,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
    ) -> Result<&mut [u8; BLCKSZ]> {
        use std::collections::hash_map::Entry;
        let slot = match self.pages.entry((rel, fork, blk)) {
            Entry::Occupied(e) => return Ok(e.into_mut()),
            Entry::Vacant(e) => e,
        };
        {
            let mut p: Page = Box::new([0; BLCKSZ]);
            smgr.read_block(&rel, fork, blk, &mut p)?;
            if page::verify(&p[..], blk, checksums).is_err() {
                return Err(errors::error!(
                    errors::sqlstate::DATA_CORRUPTED,
                    "invalid page in block %u of relation \"%s\"",
                    blk,
                    rel.path(fork)
                ));
            }
            Ok(slot.insert(p))
        }
    }

    /// Copy a block into `buf` without caching it: our modified copy, or
    /// the disk block (checked like a scan checks it).
    pub fn get(
        &self,
        smgr: &Smgr,
        checksums: bool,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<()> {
        if let Some(p) = self.pages.get(&(rel, fork, blk)) {
            buf.copy_from_slice(&p[..]);
            return Ok(());
        }
        smgr.read_block(&rel, fork, blk, buf)?;
        if page::verify(&buf[..], blk, checksums).is_err() {
            return Err(errors::error!(
                errors::sqlstate::DATA_CORRUPTED,
                "invalid page in block %u of relation \"%s\"",
                blk,
                rel.path(fork)
            ));
        }
        Ok(())
    }

    /// Add a new block initialized by `init` (`ExtendBufferedRel`).
    pub fn extend(
        &mut self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        init: impl FnOnce(&mut [u8]),
    ) -> Result<(u32, &mut [u8; BLCKSZ])> {
        let blk = self.nblocks(smgr, rel, fork)?;
        self.nblocks.insert((rel, fork), blk + 1);
        let mut p: Page = Box::new([0; BLCKSZ]);
        init(&mut p[..]);
        let slot = self
            .pages
            .entry((rel, fork, blk))
            .insert_entry(p)
            .into_mut();
        Ok((blk, slot))
    }

    /// Give `dst` copies of all of `src`'s blocks, ours in memory
    /// included (`RelationCopyStorage`; ALTER TABLE SET TABLESPACE).
    pub fn copy_rel(
        &mut self,
        smgr: &Smgr,
        checksums: bool,
        src: RelFileLocator,
        dst: RelFileLocator,
    ) -> Result<()> {
        let mut buf: Page = Box::new([0; BLCKSZ]);
        for fork in [Fork::Main, Fork::Fsm, Fork::Vm, Fork::Init] {
            let n = self.nblocks(smgr, src, fork)?;
            if n > 0 && fork != Fork::Main && !smgr.exists(&dst, fork) {
                smgr.create(&dst, fork)?;
            }
            for blk in 0..n {
                self.get(smgr, checksums, src, fork, blk, &mut buf)?;
                self.extend(smgr, dst, fork, |p| p.copy_from_slice(&buf[..]))?;
            }
        }
        Ok(())
    }

    /// Drop a relation's pages without writing them (`DropRelationBuffers`).
    pub fn forget(&mut self, rel: RelFileLocator) {
        self.pages.retain(|t, _| t.0 != rel);
        self.nblocks.retain(|t, _| t.0 != rel);
    }

    /// Empty a relation now, not at commit (`RelationTruncate` to 0 blocks
    /// of every fork; heap_truncate's non-transactional truncation).
    pub fn truncate(&mut self, smgr: &Smgr, rel: RelFileLocator) -> Result<()> {
        self.forget(rel);
        for fork in [Fork::Main, Fork::Fsm, Fork::Vm] {
            smgr.truncate(&rel, fork, 0)?;
        }
        Ok(())
    }

    /// Drop a database's pages (`DropDatabaseBuffers`).
    pub fn forget_db(&mut self, db: crate::Db) {
        let ours = |r: &RelFileLocator| r.db == db.oid && r.spc == db.tablespace;
        self.pages.retain(|t, _| !ours(&t.0));
        self.nblocks.retain(|t, _| !ours(&t.0));
    }

    /// Give database `dst` copies of `src`'s modified pages: what a file
    /// copy would see had the pages been flushed first (createdb's
    /// checkpoint), without writing them early.
    pub fn copy_db(&mut self, src: crate::Db, dst: crate::Db) {
        let map = |r: RelFileLocator| {
            (r.db == src.oid && r.spc == src.tablespace).then_some(RelFileLocator {
                spc: dst.tablespace,
                db: dst.oid,
                ..r
            })
        };
        let pages: Vec<_> = (self.pages.iter())
            .filter_map(|(t, p)| Some(((map(t.0)?, t.1, t.2), p.clone())))
            .collect();
        let sizes: Vec<_> = (self.nblocks.iter())
            .filter_map(|(t, &n)| Some(((map(t.0)?, t.1), n)))
            .collect();
        self.pages.extend(pages);
        self.nblocks.extend(sizes);
    }
}

impl Buffers {
    pub fn lock(&self) -> MutexGuard<'_, Pool> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Copy a block into `buf` for reading: our modified copy if we have one
    /// (returns `true`), else the disk block.
    pub fn read(
        &self,
        smgr: &Smgr,
        rel: RelFileLocator,
        fork: Fork,
        blk: u32,
        buf: &mut [u8; BLCKSZ],
    ) -> Result<bool> {
        let pool = self.lock();
        if let Some(p) = pool.pages.get(&(rel, fork, blk)) {
            buf.copy_from_slice(&p[..]);
            return Ok(true);
        }
        smgr.read_block(&rel, fork, blk, buf)?;
        Ok(false)
    }

    /// Write every modified page (checksum set first) and fsync the files,
    /// then forget them (`CheckPointBuffers`). Temporary relations' pages
    /// are local buffers upstream, never checkpointed: they are left out
    /// (and stay in memory until their relation goes).
    // ponytail: temp pages share this one pool (keyed by proc number);
    // per-session local buffers come with the phase 2 buffer manager.
    pub fn flush(&self, smgr: &Smgr, checksums: bool) -> Result<()> {
        let mut pool = self.lock();
        let mut tags: Vec<Tag> = (pool.pages.keys())
            .filter(|t| t.0.backend.is_none())
            .copied()
            .collect();
        tags.sort_by_key(|t| (t.0.rel, t.1 as u8, t.2));
        for t in &tags {
            let p = pool.pages.get_mut(t).unwrap();
            if checksums && !page::is_new(&p[..]) {
                page::set_checksum(&mut p[..], t.2);
            }
            smgr.write_block(&t.0, t.1, t.2, p)?;
        }
        tags.dedup_by_key(|t| (t.0, t.1));
        for t in &tags {
            smgr.sync_rel(&t.0, t.1)?;
        }
        pool.pages.retain(|t, _| t.0.backend.is_some());
        pool.nblocks.retain(|t, _| t.0.backend.is_some());
        Ok(())
    }
}
