//! Local buffers: the pages of a session's temporary relations
//! (src/backend/storage/buffer/localbuf.c). Each session has its own
//! `temp_buffers` slots, made on first use; a page is read into a slot,
//! changed there, and written through smgr only when its slot is reused
//! (no WAL, no checkpoint). A slot pinned by a running scan is never
//! reused: with every slot pinned, "no empty local buffer available".
//!
//! ponytail: the sessions' pools live in the shared [`crate::bufmgr::Pool`]
//! keyed by proc number (the owner in a temp relation's locator), behind
//! its one lock; per-session ownership comes with the phase 2 buffer
//! manager.

use crate::bufmgr::{Page, SessionIo, Tag};
use crate::{BLCKSZ, Fork, RelFileLocator, Result, Smgr, page};
use errors::{error, sqlstate};
use std::collections::HashMap;

/// `BM_MAX_USAGE_COUNT`.
const MAX_USAGE: u8 = 5;

/// `DEFAULT_TEMP_BUFFERS` (8MB).
const DEFAULT_SIZE: usize = 1024;

/// I/O on temporary relations (`IOOBJECT_TEMP_RELATION` in `pg_stat_io`).
#[derive(Clone, Copy, Default, Debug)]
pub struct LocalCounters {
    pub reads: u64,
    pub writes: u64,
    pub extends: u64,
    pub hits: u64,
    pub evictions: u64,
    /// Buffers dirtied (`MarkLocalBufferDirty` of a clean one).
    pub dirtied: u64,
}

#[derive(Default)]
struct Buf {
    tag: Option<Tag>,
    /// Allocated on the slot's first use (`GetLocalBufferStorage`).
    page: Option<Page>,
    dirty: bool,
    usage: u8,
    /// `LocalRefCount`.
    refs: u32,
}

/// One session's local buffers.
pub(crate) struct LocalBuffers {
    /// `num_temp_buffers` until the slots are made, then `NLocBuffer`.
    size: usize,
    bufs: Vec<Buf>,
    map: HashMap<Tag, usize>,
    /// `nextFreeLocalBufId`.
    next_victim: usize,
}

impl Default for LocalBuffers {
    fn default() -> Self {
        LocalBuffers {
            size: DEFAULT_SIZE,
            bufs: Vec::new(),
            map: HashMap::new(),
            next_victim: 0,
        }
    }
}

impl LocalBuffers {
    /// `NLocBuffer`: 0 until the slots are made.
    pub(crate) fn nloc_buffer(&self) -> usize {
        self.bufs.len()
    }

    /// Set `num_temp_buffers`; no effect once the slots are made.
    pub(crate) fn set_size(&mut self, n: usize) {
        if self.bufs.is_empty() {
            self.size = n.max(1);
        }
    }

    /// The cached page of `tag`, if any.
    pub(crate) fn lookup(&self, tag: &Tag) -> Option<&Page> {
        let &i = self.map.get(tag)?;
        self.bufs[i].page.as_ref()
    }

    /// `LocalBufferAlloc` (plus the read when `load`, else a zeroed page):
    /// the slot holding `tag`, unpinned. `hit`: it was there already.
    fn alloc(
        &mut self,
        smgr: &Smgr,
        checksums: bool,
        stats: &mut LocalCounters,
        tag: Tag,
        load: Option<&SessionIo>,
    ) -> Result<(usize, bool)> {
        if self.bufs.is_empty() {
            // InitLocalBuffers
            self.bufs = (0..self.size).map(|_| Buf::default()).collect();
        }
        if let Some(&i) = self.map.get(&tag) {
            let b = &mut self.bufs[i];
            if b.refs == 0 && b.usage < MAX_USAGE {
                b.usage += 1;
            }
            stats.hits += 1;
            return Ok((i, true));
        }
        let i = self.victim(smgr, checksums, stats)?;
        let b = &mut self.bufs[i];
        let p = b.page.get_or_insert_with(|| Box::new([0; BLCKSZ]));
        if let Some(io) = load {
            let (rel, fork, blk) = tag;
            smgr.read_block(&rel, fork, blk, p)?;
            stats.reads += 1;
            if !io.verify_read(p, tag, checksums) {
                return Err(error!(
                    sqlstate::DATA_CORRUPTED,
                    "invalid page in block %u of relation \"%s\"",
                    blk,
                    rel.path(fork)
                ));
            }
        } else {
            p.fill(0);
        }
        b.tag = Some(tag);
        b.usage = 1;
        self.map.insert(tag, i);
        Ok((i, false))
    }

    /// `GetLocalVictimBuffer`: clock sweep for an unpinned slot with no
    /// usage left; writes it out if dirty and forgets its old page.
    fn victim(&mut self, smgr: &Smgr, checksums: bool, stats: &mut LocalCounters) -> Result<usize> {
        let n = self.bufs.len();
        let mut tries = n;
        let i = loop {
            let i = self.next_victim;
            self.next_victim = (i + 1) % n;
            let b = &mut self.bufs[i];
            if b.refs == 0 {
                if b.usage > 0 {
                    b.usage -= 1;
                    tries = n;
                } else {
                    break i;
                }
            } else {
                tries -= 1;
                if tries == 0 {
                    // matches localbuf.c GetLocalVictimBuffer
                    return Err(error!(
                        sqlstate::INSUFFICIENT_RESOURCES,
                        "no empty local buffer available"
                    ));
                }
            }
        };
        let b = &mut self.bufs[i];
        if let Some(t) = b.tag.take() {
            if b.dirty {
                // FlushLocalBuffer
                let p = b.page.as_mut().unwrap();
                if checksums && !page::is_new(&p[..]) {
                    page::set_checksum(&mut p[..], t.2);
                }
                if let Err(e) = smgr.write_block(&t.0, t.1, t.2, p) {
                    b.tag = Some(t);
                    return Err(e);
                }
                b.dirty = false;
                stats.writes += 1;
            }
            self.map.remove(&t);
            stats.evictions += 1;
        }
        Ok(i)
    }

    /// A page to change (`ReadBuffer` + `MarkLocalBufferDirty`).
    pub(crate) fn page(
        &mut self,
        smgr: &Smgr,
        checksums: bool,
        stats: &mut LocalCounters,
        io: &SessionIo,
        tag: Tag,
    ) -> Result<&mut [u8; BLCKSZ]> {
        let (i, _) = self.alloc(smgr, checksums, stats, tag, Some(io))?;
        let b = &mut self.bufs[i];
        stats.dirtied += !b.dirty as u64;
        b.dirty = true;
        Ok(b.page.as_mut().unwrap())
    }

    /// A new block past the end (`ExtendBufferedRelLocal`), dirty.
    pub(crate) fn extend(
        &mut self,
        smgr: &Smgr,
        checksums: bool,
        stats: &mut LocalCounters,
        tag: Tag,
    ) -> Result<&mut [u8; BLCKSZ]> {
        smgr.zero_extend(&tag.0, tag.1, tag.2)?;
        let (i, _) = self.alloc(smgr, checksums, stats, tag, None)?;
        stats.extends += 1;
        let b = &mut self.bufs[i];
        stats.dirtied += !b.dirty as u64;
        b.dirty = true;
        let p = b.page.as_mut().unwrap();
        p.fill(0);
        Ok(p)
    }

    /// Copy a block into `buf` through the pool; `pin` keeps its slot
    /// pinned (`PinLocalBuffer`) and returns it. `hit`: it was cached.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn read(
        &mut self,
        smgr: &Smgr,
        checksums: bool,
        stats: &mut LocalCounters,
        io: &SessionIo,
        tag: Tag,
        buf: &mut [u8; BLCKSZ],
        pin: bool,
    ) -> Result<(bool, Option<usize>)> {
        let (i, hit) = self.alloc(smgr, checksums, stats, tag, Some(io))?;
        let b = &mut self.bufs[i];
        buf.copy_from_slice(&b.page.as_ref().unwrap()[..]);
        if pin {
            b.refs += 1;
        }
        Ok((hit, pin.then_some(i)))
    }

    /// `UnpinLocalBuffer` of a pin [`Self::read`] gave for `tag` (gone
    /// already if the relation was dropped meanwhile).
    pub(crate) fn unpin(&mut self, i: usize, tag: Tag) {
        if let Some(b) = self.bufs.get_mut(i)
            && b.tag == Some(tag)
            && b.refs > 0
        {
            b.refs -= 1;
        }
    }

    /// `FlushLocalBuffer` + `InvalidateLocalBuffer` of `tag`'s slot:
    /// whether it was cached and unpinned (and is gone now).
    pub(crate) fn evict(
        &mut self,
        smgr: &Smgr,
        checksums: bool,
        stats: &mut LocalCounters,
        tag: &Tag,
    ) -> Result<bool> {
        let Some(&i) = self.map.get(tag) else {
            return Ok(false);
        };
        let b = &mut self.bufs[i];
        if b.refs > 0 {
            return Ok(false);
        }
        if b.dirty {
            let p = b.page.as_mut().unwrap();
            if checksums && !page::is_new(&p[..]) {
                page::set_checksum(&mut p[..], tag.2);
            }
            smgr.write_block(&tag.0, tag.1, tag.2, p)?;
            stats.writes += 1;
        }
        *b = Buf {
            page: b.page.take(),
            ..Buf::default()
        };
        self.map.remove(tag);
        Ok(true)
    }

    /// Whether `tag` is cached and changed since read.
    pub(crate) fn is_cached(&self, tag: &Tag) -> bool {
        self.map.contains_key(tag)
    }

    /// `DropRelationLocalBuffers`: forget the pages of `rel` (of `fork`
    /// from block `from` on, if given) without writing them.
    pub(crate) fn drop_rel(&mut self, rel: RelFileLocator, fork: Option<(Fork, u32)>) {
        let hit = |t: &Tag| t.0 == rel && fork.is_none_or(|(f, from)| t.1 == f && t.2 >= from);
        for b in &mut self.bufs {
            if b.tag.as_ref().is_some_and(hit) {
                // stock refuses a still-pinned page ("block %u of %s is
                // still referenced"); CheckTableNotInUse keeps that from
                // happening, so just let the pin go.
                *b = Buf {
                    page: b.page.take(),
                    ..Buf::default()
                };
            }
        }
        self.map.retain(|t, _| !hit(t));
    }

    /// Forget the pages of every relation `keep` refuses.
    pub(crate) fn retain(&mut self, keep: impl Fn(&RelFileLocator) -> bool) {
        let gone: Vec<RelFileLocator> = (self.map.keys())
            .filter(|t| !keep(&t.0))
            .map(|t| t.0)
            .collect();
        for r in gone {
            self.drop_rel(r, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel() -> RelFileLocator {
        RelFileLocator {
            spc: 1663,
            db: 5,
            rel: 16384,
            backend: Some(3),
        }
    }

    /// The clock sweep reuses unpinned slots (writing dirty ones) and
    /// fails once every slot is pinned.
    #[test]
    fn sweep_and_pins() {
        let dir = std::env::temp_dir().join(format!("ferro-localbuf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("base/5")).unwrap();
        let smgr = Smgr::new(&dir);
        smgr.create(&rel(), Fork::Main).unwrap();
        let mut lb = LocalBuffers::default();
        lb.set_size(3);
        let mut st = LocalCounters::default();
        let tag = |b| (rel(), Fork::Main, b);
        let io = SessionIo::default();
        for b in 0..5 {
            let p = lb.extend(&smgr, false, &mut st, tag(b)).unwrap();
            page::init(&mut p[..], 0);
            p[100] = b as u8 + 1;
        }
        assert_eq!(lb.nloc_buffer(), 3);
        lb.set_size(50); // too late
        assert_eq!(lb.nloc_buffer(), 3);
        assert_eq!(st.writes, 2);
        let mut buf = Box::new([0u8; BLCKSZ]);
        let mut pins = Vec::new();
        for b in 0..3 {
            let (_, pin) = lb
                .read(&smgr, false, &mut st, &io, tag(b), &mut buf, true)
                .unwrap();
            assert_eq!(buf[100], b as u8 + 1);
            pins.push((pin.unwrap(), tag(b)));
        }
        let e = lb
            .read(&smgr, false, &mut st, &io, tag(4), &mut buf, false)
            .unwrap_err();
        assert_eq!(e.message.id, "no empty local buffer available");
        let (i, t) = pins.pop().unwrap();
        lb.unpin(i, t);
        lb.read(&smgr, false, &mut st, &io, tag(4), &mut buf, false)
            .unwrap();
        assert_eq!(buf[100], 5);
        lb.drop_rel(rel(), None);
        assert!(!lb.is_cached(&tag(0)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
