//! The fast-update pending list (src/backend/access/gin/ginfast.c): with
//! `fastupdate` on, an insert appends the row's entries, as key-only
//! tuples carrying the heap TID, to a chain of `GIN_LIST` pages hanging
//! off the metapage; once the list outgrows `gin_pending_list_limit`,
//! [`Rel::insert_cleanup`] moves it into the entry tree and deletes its
//! pages. Scans read the list ([`super::scan::pending_rows`]).
//!
//! Concurrency as stock's: an insert locks the metapage, then the tail
//! page (a new sublist is written and logged first, the metapage let go
//! meanwhile). One cleanup at a time (the metapage's page lock); it moves
//! a batch into the tree unlocked, then with the metapage locked reads
//! the batch's last page again for rows added meanwhile and deletes the
//! batch's pages, none of them pinned by a scan. Changed pages are
//! WAL-logged as full-page images like every other GIN write, not as
//! `XLOG_GIN_INSERT_LISTPAGE` etc.

use super::*;
use crate::freespace;

/// `GIN_PAGE_FREESIZE`.
const PAGE_FREESIZE: usize = BLCKSZ - maxalign(page::HEADER_SIZE) - maxalign(OPAQUE);
/// `GinListPageSize`.
const LIST_PAGE_SIZE: usize = BLCKSZ - page::HEADER_SIZE - maxalign(OPAQUE);
/// `GIN_NDELETE_AT_ONCE`.
const GIN_NDELETE_AT_ONCE: usize = 16;

/// `PageGetExactFreeSpace`.
fn exact_free(p: &[u8]) -> u32 {
    let h = page::header(p);
    h.upper.saturating_sub(h.lower) as u32
}

/// `gininsert` with `fastupdate` on: `ginHeapTupleFastCollect` for the
/// row's entries, then `ginHeapTupleFastInsert`. `cleanup_kb` is
/// `GinGetPendingListCleanupSize`, `work_mem_kb` the cleanup's memory.
pub fn insert(
    x: &Transaction,
    ix: &GinIndex,
    entries: &[Key],
    tid: Tid,
    cleanup_kb: usize,
    work_mem_kb: usize,
) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let mut tuples = Vec::with_capacity(entries.len());
    for k in entries {
        let mut t = form_tuple(ix, k, &[], 0, true)?.unwrap();
        write_tid(&mut t, 0, tid);
        tuples.push(t);
    }
    let sumsize: usize = tuples.iter().map(|t| t.len()).sum();
    let need = sumsize + tuples.len() * 4;
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let mut rel = Rel {
        pool: &mut pool,
        c,
        ix,
        stats: None,
        x: Some(x),
    };
    // matches ginfast.c ginHeapTupleFastInsert: a pending-list row could
    // belong anywhere in the index, and every scan locks the metapage
    rel.conflict_in(GIN_METAPAGE_BLKNO)?;
    // the metapage, then the tail page; a sublist is made (and logged)
    // before, with the metapage let go
    let mut separate = need > LIST_PAGE_SIZE;
    if !separate {
        let m = read_meta(&rel.lock(GIN_METAPAGE_BLKNO)?[..]);
        if m.head == INVALID_BLOCK || need > m.tail_free_size as usize {
            separate = true;
            rel.unlock(GIN_METAPAGE_BLKNO)?;
        }
    }
    let sublist = if separate {
        Some(rel.make_sublist(&tuples)?)
    } else {
        None
    };
    let mut mp = rel.lock(GIN_METAPAGE_BLKNO)?;
    let mut m = read_meta(&mp[..]);
    let mut tail = None;
    if let Some((head, sub_tail, tail_free, npages)) = sublist {
        if m.head == INVALID_BLOCK {
            m.head = head;
            m.n_pending_pages = npages;
            m.n_pending_heap_tuples = 1;
        } else {
            let mut tp = rel.lock(m.tail)?;
            tail = Some(m.tail);
            set_rightlink(&mut tp[..], head);
            rel.write(m.tail, &tp[..])?;
            m.n_pending_pages += npages;
            m.n_pending_heap_tuples += 1;
        }
        m.tail = sub_tail;
        m.tail_free_size = tail_free;
    } else {
        let mut tp = rel.lock(m.tail)?;
        tail = Some(m.tail);
        let first = page::max_offset(&tp[..]) + 1;
        let n = opaque_maxoff(&tp[..]) + 1;
        set_opaque_maxoff(&mut tp[..], n);
        m.n_pending_heap_tuples += 1;
        for (off, t) in (first..).zip(&tuples) {
            if !nbtree::add_item(&mut tp[..], t, t.len(), off) {
                return Err(add_failed(ix));
            }
        }
        m.tail_free_size = exact_free(&tp[..]);
        rel.write(m.tail, &tp[..])?;
    }
    write_meta(&mut mp[..], &m);
    rel.write(GIN_METAPAGE_BLKNO, &mp[..])?;
    let mut changed = vec![GIN_METAPAGE_BLKNO];
    changed.extend(tail);
    rel.log_pages(&changed)?;
    for b in changed {
        rel.unlock(b)?;
    }
    if m.n_pending_pages as usize * PAGE_FREESIZE > cleanup_kb * 1024 {
        rel.insert_cleanup(false, true, false, work_mem_kb)?;
    }
    Ok(())
}

fn add_failed(ix: &GinIndex) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "failed to add item to index page in \"%s\"", &ix.name
    )
}

/// `ginInsertCleanup(must_empty_list = true, fill_fsm = true)` as
/// `gin_clean_pending_list` calls it: the number of list pages deleted.
pub fn clean_pending_list(c: &Cluster, ix: &GinIndex, work_mem_kb: usize) -> Result<u32> {
    let mut pool = c.buffers.write(&c.io);
    let mut rel = Rel {
        pool: &mut pool,
        c,
        ix,
        stats: None,
        x: None,
    };
    rel.insert_cleanup(true, true, true, work_mem_kb)
}

/// `GetMemoryChunkSpace` of an aset.c `palloc(size)` (64-bit).
fn chunk_space(size: usize) -> usize {
    if size > 8192 {
        maxalign(size) + 8
    } else {
        size.max(8).next_power_of_two() + 8
    }
}

/// The space of a `GinEntryAccumulator` list holding `n` TIDs (starts at
/// `DEF_NPTR` = 5, doubles when full).
fn list_space(n: usize) -> usize {
    let mut max = 5;
    while max < n {
        max *= 2;
    }
    chunk_space(max * 6)
}

/// What `processPendingPage` feeds the `BuildAccumulator`, with its
/// `allocatedMemory` estimated (ginbulk.c): the distinct keys so far with
/// their TID counts.
#[derive(Default)]
struct Accum {
    pairs: Vec<(Key, Tid)>,
    distinct: Vec<(Key, usize)>,
    mem: usize,
}

impl Accum {
    fn add_page(&mut self, ix: &GinIndex, p: &[u8], first: u16) -> Result<()> {
        let start = self.pairs.len();
        for off in first..=page::max_offset(p) {
            let t = nbtree::item(p, off);
            self.pairs.push((tuple_key(ix, t)?, read_tid(t, 0)));
        }
        // this page's keys, sorted, with counts
        let mut keys: Vec<&Key> = self.pairs[start..].iter().map(|e| &e.0).collect();
        let mut err = None;
        let mut cmp = |a: &Key, b: &Key| match compare_att_entries(ix, a, b) {
            Ok(v) => v,
            Err(e) => {
                err.get_or_insert(e);
                0
            }
        };
        keys.sort_by(|a, b| cmp(a, b).cmp(&0));
        let mut runs: Vec<(&Key, usize)> = Vec::new();
        for k in keys {
            match runs.last_mut() {
                Some((last, n)) if cmp(last, k) == 0 => *n += 1,
                _ => runs.push((k, 1)),
            }
        }
        // merge into the distinct keys (binary search per run)
        let old = std::mem::take(&mut self.distinct);
        let mut out = Vec::with_capacity(old.len() + runs.len());
        let mut at = 0;
        for (k, n) in runs {
            let pos = at + old[at..].partition_point(|e| cmp(&e.0, k) < 0);
            out.extend_from_slice(&old[at..pos]);
            at = pos;
            if at < old.len() && cmp(&old[at].0, k) == 0 {
                let c = old[at].1;
                self.mem = self.mem + list_space(c + n) - list_space(c);
                out.push((old[at].0.clone(), c + n));
                at += 1;
            } else {
                // ginAllocEntryAccumulator: DEF_NENTRY (2048) 64-byte
                // accumulators at a time
                if (out.len() + old.len() - at).is_multiple_of(2048) {
                    self.mem += chunk_space(2048 * 64);
                }
                if let Some(b @ (Datum::ByRef(_) | Datum::Inline(_))) = &k.datum {
                    self.mem += chunk_space(b.as_bytes().len() + 1);
                }
                self.mem += list_space(n);
                out.push((k.clone(), n));
            }
        }
        out.extend_from_slice(&old[at..]);
        self.distinct = out;
        match err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl Rel<'_> {
    /// `writeListPage`: a list page of `tuples` at `blk`; returns its free
    /// space.
    fn write_list_page(&mut self, blk: u32, tuples: &[Vec<u8>], right: u32) -> Result<u32> {
        let mut p = new_page();
        init_page(&mut p[..], GIN_LIST);
        for (i, t) in tuples.iter().enumerate() {
            if !nbtree::add_item(&mut p[..], t, t.len(), i as u16 + 1) {
                return Err(add_failed(self.ix));
            }
        }
        set_rightlink(&mut p[..], right);
        // the tail page holds whole rows only, or a row's last part
        if right == INVALID_BLOCK {
            set_flags(&mut p[..], GIN_LIST | GIN_LIST_FULLROW);
            set_opaque_maxoff(&mut p[..], 1);
        }
        self.write(blk, &p[..])?;
        // logged before the list links to it
        self.unlock(blk)?;
        Ok(exact_free(&p[..]))
    }

    /// `makeSublist`: (head, tail, tail free size, pages).
    fn make_sublist(&mut self, tuples: &[Vec<u8>]) -> Result<(u32, u32, u32, u32)> {
        let (mut head, mut npages) = (INVALID_BLOCK, 0);
        let mut cur: Option<u32> = None;
        let mut prev: Option<u32> = None;
        let (mut start, mut size, mut i) = (0, 0, 0);
        while i < tuples.len() {
            if cur.is_none() {
                let b = self.alloc()?;
                cur = Some(b);
                match prev {
                    Some(p) => {
                        npages += 1;
                        self.write_list_page(p, &tuples[start..i], b)?;
                    }
                    None => head = b,
                }
                prev = cur;
                start = i;
                size = 0;
            }
            let ts = maxalign(tuples[i].len()) + 4;
            if size + ts > LIST_PAGE_SIZE {
                cur = None; // a new page, and this tuple again
            } else {
                size += ts;
                i += 1;
            }
        }
        let tail = cur.unwrap();
        let free = self.write_list_page(tail, &tuples[start..], INVALID_BLOCK)?;
        Ok((head, tail, free, npages + 1))
    }

    /// `shiftList`, with the metapage locked: delete the list pages
    /// before `new_head`, `GIN_NDELETE_AT_ONCE` at a time, each batch
    /// logged with the metapage; counts them into `deleted`. A page to
    /// delete must have no pins (a scan reading the list pins the page
    /// it is on and the next: [`super::scan::pending_rows`]); if one has,
    /// that block comes back, the batch let go: the caller lets the
    /// metapage go, waits for the pins to go and tries again (waiting with
    /// the metapage would block the scan, which reads it for the head).
    /// Stock's scans share-lock the page instead of pinning it, so its
    /// exclusive lock here does the waiting.
    fn shift_list(
        &mut self,
        new_head: u32,
        fill_fsm: bool,
        deleted: &mut u32,
    ) -> Result<Option<u32>> {
        let loc = self.ix.loc;
        let mut mp = self.read(GIN_METAPAGE_BLKNO)?;
        let mut m = read_meta(&mp[..]);
        while m.head != new_head {
            let (mut blk, mut heap_tuples) = (m.head, 0i64);
            let mut batch: Vec<(u32, Page)> = Vec::new();
            while batch.len() < GIN_NDELETE_AT_ONCE && blk != new_head {
                let p = self.lock(blk)?;
                if !self.pool.cleanup_ok(loc, Fork::Main, blk, 0) {
                    self.unlock(blk)?;
                    for (b, _) in batch {
                        self.unlock(b)?;
                    }
                    return Ok(Some(blk));
                }
                heap_tuples += opaque_maxoff(&p[..]) as i64;
                let next = rightlink(&p[..]);
                batch.push((blk, p));
                blk = next;
            }
            let n = batch.len() as u32;
            m.head = blk;
            m.n_pending_pages = m.n_pending_pages.saturating_sub(n);
            m.n_pending_heap_tuples = (m.n_pending_heap_tuples - heap_tuples).max(0);
            if blk == INVALID_BLOCK {
                m.tail = INVALID_BLOCK;
                m.tail_free_size = 0;
                m.n_pending_pages = 0;
                m.n_pending_heap_tuples = 0;
            }
            write_meta(&mut mp[..], &m);
            self.write(GIN_METAPAGE_BLKNO, &mp[..])?;
            let mut logged = vec![GIN_METAPAGE_BLKNO];
            for (b, p) in &mut batch {
                set_flags(&mut p[..], GIN_DELETED);
                self.write(*b, &p[..])?;
                logged.push(*b);
            }
            self.log_pages(&logged)?;
            for (b, _) in &batch {
                self.unlock(*b)?;
            }
            *deleted += n;
            if fill_fsm {
                for (b, _) in batch {
                    // RecordFreeIndexPage
                    freespace::record(self.pool, self.c, loc, b, BLCKSZ - 1)?;
                }
            }
        }
        Ok(None)
    }

    /// `ginInsertCleanup`: move the pending list into the entry tree, in
    /// batches of about `work_mem_kb`, deleting its pages; returns the
    /// number of pages deleted (`pages_deleted`). Without
    /// `must_empty_list`, stop after the tail page seen at the start.
    /// One cleanup at a time (the metapage's page lock): with `force`
    /// (VACUUM, `gin_clean_pending_list`) wait for one running, else
    /// leave the list to it. Inserts into the list go on: a batch's
    /// last page is read again with the metapage locked for rows added
    /// meanwhile.
    pub(crate) fn insert_cleanup(
        &mut self,
        must_empty_list: bool,
        fill_fsm: bool,
        force: bool,
        work_mem_kb: usize,
    ) -> Result<u32> {
        let Some(_cleanup) = self
            .c
            .buffers
            .page_lock(self.ix.loc, GIN_METAPAGE_BLKNO, force)
        else {
            return Ok(0);
        };
        let m = read_meta(&self.read(GIN_METAPAGE_BLKNO)?[..]);
        if m.head == INVALID_BLOCK {
            return Ok(0);
        }
        let finish = m.tail;
        let mut blk = m.head;
        let mut acc = Accum::default();
        let (mut deleted, mut last) = (0, false);
        loop {
            let p = self.read(blk)?;
            last |= blk == finish && !must_empty_list;
            acc.add_page(self.ix, &p[..], 1)?;
            if rightlink(&p[..]) == INVALID_BLOCK
                || (flags(&p[..]) & GIN_LIST_FULLROW != 0 && acc.mem >= work_mem_kb * 1024)
            {
                let mut maxoff = page::max_offset(&p[..]);
                self.insert_ba(std::mem::take(&mut acc).pairs)?;
                let next = loop {
                    self.lock(GIN_METAPAGE_BLKNO)?;
                    // rows added to the page while it was unlocked (an
                    // insert adds no row continuing on a next page)
                    let p = self.read(blk)?;
                    if page::max_offset(&p[..]) != maxoff {
                        let mut more = Accum::default();
                        more.add_page(self.ix, &p[..], maxoff + 1)?;
                        self.insert_ba(more.pairs)?;
                        maxoff = page::max_offset(&p[..]);
                    }
                    let next = rightlink(&p[..]);
                    let busy = self.shift_list(next, fill_fsm, &mut deleted)?;
                    self.unlock(GIN_METAPAGE_BLKNO)?;
                    let Some(busy) = busy else {
                        break next;
                    };
                    // LockBufferForCleanup's sleep, holding nothing
                    (self.c.buffers).wait_for_pins(self.ix.loc, Fork::Main, busy, 0);
                };
                if next == INVALID_BLOCK || last {
                    break;
                }
                blk = next;
            } else {
                blk = rightlink(&p[..]);
            }
        }
        if fill_fsm && deleted > 0 {
            // IndexFreeSpaceMapVacuum
            freespace::vacuum_range(self.pool, self.c, self.ix.loc, 0, u32::MAX)?;
        }
        Ok(deleted)
    }
}
