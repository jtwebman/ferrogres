//! The free space map fork in stock's format (src/backend/storage/
//! freespace/freespace.c, fsmpage.c): a three-level tree of FSM pages, each
//! a binary max-tree of one-byte categories (free space / 32) over its
//! slots, the leaves of the bottom level one per heap block.
//!
//! Like stock, FSM changes are hints: not WAL-logged but through
//! `MarkBufferDirtyHint` (with checksums, `FPI_FOR_HINT` images), except
//! the image of the last page a truncation keeps
//! (`FreeSpaceMapPrepareTruncateRel`'s `log_newpage_buffer`).
//! Callers hold the page pool's lock.

use crate::bufmgr::Pool;
use crate::{BLCKSZ, Cluster, Fork, RelFileLocator, Result, page};

/// `FSM_CAT_STEP`.
const CAT_STEP: usize = BLCKSZ / 256;
/// `MaxFSMRequestSize`.
const MAX_REQUEST: usize = page::MAX_HEAP_TUPLE_SIZE;
/// Where `FSMPageData` starts (`PageGetContents`), and its nodes.
const CONTENTS: usize = page::HEADER_SIZE;
const NODES: usize = CONTENTS + 4;
/// `NodesPerPage`, `NonLeafNodesPerPage`, `LeafNodesPerPage`.
const NODES_PER_PAGE: usize = BLCKSZ - CONTENTS - 4;
const NON_LEAF: usize = BLCKSZ / 2 - 1;
/// `SlotsPerFSMPage`.
pub const SLOTS: u32 = (NODES_PER_PAGE - NON_LEAF) as u32;
/// `FSM_TREE_DEPTH` (`SlotsPerFSMPage >= 1626`), root and bottom level.
const DEPTH: u32 = 3;
const ROOT: Addr = Addr {
    level: DEPTH - 1,
    logpageno: 0,
};

/// `FSMAddress`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Addr {
    level: u32,
    logpageno: u32,
}

/// `fsm_space_avail_to_cat`.
fn avail_to_cat(avail: usize) -> u8 {
    if avail >= MAX_REQUEST {
        return 255;
    }
    (avail / CAT_STEP).min(254) as u8
}

/// `fsm_space_needed_to_cat`.
fn needed_to_cat(needed: usize) -> u8 {
    if needed == 0 {
        return 1;
    }
    needed.div_ceil(CAT_STEP).min(255) as u8
}

/// `fsm_space_cat_to_avail`.
fn cat_to_avail(cat: u8) -> usize {
    if cat == 255 {
        MAX_REQUEST
    } else {
        cat as usize * CAT_STEP
    }
}

/// `fsm_logical_to_physical`.
fn physical(a: Addr) -> u32 {
    let mut leafno = a.logpageno;
    for _ in 0..a.level {
        leafno *= SLOTS;
    }
    let mut pages = 0;
    for _ in 0..DEPTH {
        pages += leafno + 1;
        leafno /= SLOTS;
    }
    pages - a.level - 1
}

/// `fsm_get_location`.
fn location(heapblk: u32) -> (Addr, u32) {
    (
        Addr {
            level: 0,
            logpageno: heapblk / SLOTS,
        },
        heapblk % SLOTS,
    )
}

fn parent(a: Addr) -> (Addr, u32) {
    (
        Addr {
            level: a.level + 1,
            logpageno: a.logpageno / SLOTS,
        },
        a.logpageno % SLOTS,
    )
}

fn child(a: Addr, slot: u32) -> Addr {
    Addr {
        level: a.level - 1,
        logpageno: a.logpageno * SLOTS + slot,
    }
}

// --- fsmpage.c ---

fn left(x: usize) -> usize {
    2 * x + 1
}
fn parent_of(x: usize) -> usize {
    (x - 1) / 2
}
fn right_neighbor(mut x: usize) -> usize {
    x += 1;
    if ((x + 1) & x) == 0 {
        x = parent_of(x);
    }
    x
}

fn node(p: &[u8], n: usize) -> u8 {
    p[NODES + n]
}

fn next_slot(p: &[u8]) -> i32 {
    i32::from_le_bytes(p[CONTENTS..CONTENTS + 4].try_into().unwrap())
}

fn set_next_slot(p: &mut [u8], v: i32) {
    p[CONTENTS..CONTENTS + 4].copy_from_slice(&v.to_le_bytes());
}

/// `fsm_set_avail`: whether the page changed.
fn set_avail(p: &mut [u8], slot: u32, value: u8) -> bool {
    let mut n = NON_LEAF + slot as usize;
    if node(p, n) == value && value <= node(p, 0) {
        return false;
    }
    p[NODES + n] = value;
    loop {
        n = parent_of(n);
        let l = left(n);
        let mut v = node(p, l);
        if l + 1 < NODES_PER_PAGE {
            v = v.max(node(p, l + 1));
        }
        if node(p, n) == v {
            break;
        }
        p[NODES + n] = v;
        if n == 0 {
            break;
        }
    }
    if value > node(p, 0) {
        rebuild(p);
    }
    true
}

fn get_avail(p: &[u8], slot: u32) -> u8 {
    node(p, NON_LEAF + slot as usize)
}

/// `fsm_rebuild_page`.
fn rebuild(p: &mut [u8]) -> bool {
    let mut changed = false;
    for n in (0..NON_LEAF).rev() {
        let l = left(n);
        let mut v = 0;
        if l < NODES_PER_PAGE {
            v = node(p, l);
        }
        if l + 1 < NODES_PER_PAGE {
            v = v.max(node(p, l + 1));
        }
        if node(p, n) != v {
            p[NODES + n] = v;
            changed = true;
        }
    }
    changed
}

/// `fsm_search_avail`: a slot with at least `min`, starting at
/// `fp_next_slot` and moving it on.
fn search_avail(p: &mut [u8], min: u8, advancenext: bool) -> Option<u32> {
    loop {
        if node(p, 0) < min {
            return None;
        }
        let mut target = next_slot(p);
        if target < 0 || target as u32 >= SLOTS {
            target = 0;
        }
        let mut n = target as usize + NON_LEAF;
        while n > 0 {
            if node(p, n) >= min {
                break;
            }
            n = parent_of(right_neighbor(n));
        }
        let mut corrupt = false;
        while n < NON_LEAF {
            let c = left(n);
            if c < NODES_PER_PAGE && node(p, c) >= min {
                n = c;
            } else if c + 1 < NODES_PER_PAGE && node(p, c + 1) >= min {
                n = c + 1;
            } else {
                corrupt = true;
                break;
            }
        }
        if corrupt {
            rebuild(p);
            continue;
        }
        let slot = (n - NON_LEAF) as u32;
        set_next_slot(p, slot as i32 + advancenext as i32);
        return Some(slot);
    }
}

/// `fsm_truncate_avail`.
fn truncate_avail(p: &mut [u8], nslots: u32) -> bool {
    let from = NODES + NON_LEAF + nslots as usize;
    let to = NODES + NODES_PER_PAGE;
    let changed = p[from..to].iter().any(|&b| b != 0);
    p[from..to].fill(0);
    if changed {
        rebuild(p);
    }
    changed
}

// --- freespace.c ---

/// `fsm_readbuf` without extending: a copy of the FSM page, `None` past
/// the end of the fork.
/// `XLogRecordPageWithFreeSpace`'s FSM block for heap block `heap_blk`.
pub(crate) fn redo_block(heap_blk: u32) -> u32 {
    physical(location(heap_blk).0)
}

/// `XLogRecordPageWithFreeSpace` on the FSM page [`redo_block`] names
/// (initialised if new): `heap_blk`'s slot gets `avail`'s category; the
/// upper levels wait for the next vacuum, as stock's. Whether it changed.
pub(crate) fn redo_set(p: &mut [u8], heap_blk: u32, avail: usize) -> bool {
    if page::is_new(p) {
        page::init(p, 0);
    }
    set_avail(p, location(heap_blk).1, avail_to_cat(avail))
}

fn read(pool: &mut Pool, c: &Cluster, rel: RelFileLocator, a: Addr) -> Result<Option<Vec<u8>>> {
    let blk = physical(a);
    if blk >= pool.nblocks(&c.smgr, rel, Fork::Fsm)? {
        return Ok(None);
    }
    let mut p = Box::new([0u8; BLCKSZ]);
    if pool
        .get(&c.smgr, c.checksums(), rel, Fork::Fsm, blk, &mut p)
        .is_err()
    {
        p.fill(0); // RBM_ZERO_ON_ERROR
    }
    if page::is_new(&p[..]) {
        page::init(&mut p[..], 0);
    }
    Ok(Some(p.to_vec()))
}

/// Change FSM page `a` with `f` (extending the fork to it if `extend`)
/// as a hint, marked dirty (`MarkBufferDirtyHint`) if `f` says so. `None`
/// if it's past the end and not extended. The page is locked only
/// meanwhile (unless the caller held it already): one FSM page at a time,
/// as fsm_set_and_search's.
fn modify<R>(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    a: Addr,
    extend: bool,
    f: impl FnOnce(&mut [u8]) -> (R, bool),
) -> Result<Option<R>> {
    let blk = physical(a);
    let n = pool.nblocks(&c.smgr, rel, Fork::Fsm)?;
    let was_held = pool.holds(rel, Fork::Fsm, blk);
    if blk >= n {
        if !extend {
            return Ok(None);
        }
        // fsm_extend: zero pages up to and including blk
        for _ in n..=blk {
            pool.extend_zero(&c.smgr, rel, Fork::Fsm)?;
        }
    }
    let logged = pool.has_unlogged(rel, Fork::Fsm, blk);
    let mut r = None;
    c.buffers.hint_held(pool, rel, Fork::Fsm, blk, false, |p| {
        if page::is_new(&p[..]) {
            page::init(&mut p[..], 0);
        }
        let (v, dirty) = f(&mut p[..]);
        r = Some(v);
        dirty
    })?;
    let r = r.unwrap();
    if !logged {
        pool.skip_wal(rel, Fork::Fsm, blk);
    }
    if !was_held {
        pool.unlock_unlogged(rel, Fork::Fsm, blk);
    }
    Ok(Some(r))
}

/// `fsm_set_and_search`.
fn set_and_search(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    a: Addr,
    slot: u32,
    value: u8,
    min: u8,
) -> Result<Option<u32>> {
    let r = modify(pool, c, rel, a, true, |p| {
        let dirty = set_avail(p, slot, value);
        let found = if min != 0 {
            search_avail(p, min, a.level == 0)
        } else {
            None
        };
        (found, dirty)
    })?;
    Ok(r.flatten())
}

/// `fsm_does_block_exist`.
fn block_exists(pool: &mut Pool, c: &Cluster, rel: RelFileLocator, blk: u32) -> Result<bool> {
    Ok(blk < pool.nblocks(&c.smgr, rel, Fork::Main)?)
}

/// `fsm_search`.
fn search(pool: &mut Pool, c: &Cluster, rel: RelFileLocator, min: u8) -> Result<Option<u32>> {
    let mut restarts = 0;
    let mut a = ROOT;
    loop {
        let mut max_avail = 0;
        let slot = match read(pool, c, rel, a)? {
            Some(p) => {
                // The search moves fp_next_slot: a hint change.
                let s = modify(pool, c, rel, a, false, |p| {
                    (search_avail(p, min, a.level == 0), false)
                })?
                .flatten();
                if s.is_none() {
                    max_avail = node(&p, 0);
                }
                s
            }
            None => None,
        };
        if let Some(slot) = slot {
            if a.level == 0 {
                let blk = a.logpageno * SLOTS + slot;
                if block_exists(pool, c, rel, blk)? {
                    return Ok(Some(blk));
                }
                modify(pool, c, rel, a, false, |p| ((), set_avail(p, slot, 0)))?;
                restarts += 1;
                if restarts > 10000 {
                    return Ok(None);
                }
                a = ROOT;
                continue;
            }
            a = child(a, slot);
        } else if a.level == ROOT.level {
            return Ok(None);
        } else {
            let (par, pslot) = parent(a);
            set_and_search(pool, c, rel, par, pslot, max_avail, 0)?;
            restarts += 1;
            if restarts > 10000 {
                return Ok(None);
            }
            a = ROOT;
        }
    }
}

/// `GetPageWithFreeSpace`.
pub fn get_page_with_free_space(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    needed: usize,
) -> Result<Option<u32>> {
    search(pool, c, rel, needed_to_cat(needed))
}

/// `RecordAndGetPageWithFreeSpace`.
pub fn record_and_get(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    old_page: u32,
    old_avail: usize,
    needed: usize,
) -> Result<Option<u32>> {
    let (old_cat, search_cat) = (avail_to_cat(old_avail), needed_to_cat(needed));
    let (a, slot) = location(old_page);
    if let Some(s) = set_and_search(pool, c, rel, a, slot, old_cat, search_cat)? {
        let blk = a.logpageno * SLOTS + s;
        if block_exists(pool, c, rel, blk)? {
            return Ok(Some(blk));
        }
    }
    search(pool, c, rel, search_cat)
}

/// `RecordPageWithFreeSpace`.
pub fn record(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    heap_blk: u32,
    avail: usize,
) -> Result<()> {
    let (a, slot) = location(heap_blk);
    set_and_search(pool, c, rel, a, slot, avail_to_cat(avail), 0).map(drop)
}

/// `GetRecordedFreeSpace`.
pub fn recorded(pool: &mut Pool, c: &Cluster, rel: RelFileLocator, heap_blk: u32) -> Result<usize> {
    let (a, slot) = location(heap_blk);
    Ok(match read(pool, c, rel, a)? {
        Some(p) => cat_to_avail(get_avail(&p, slot)),
        None => 0,
    })
}

/// `FreeSpaceMapVacuumRange` (`end` = `u32::MAX`: `FreeSpaceMapVacuum`).
pub fn vacuum_range(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    start: u32,
    end: u32,
) -> Result<()> {
    if end > start {
        vacuum_page(pool, c, rel, ROOT, start, end)?;
    }
    Ok(())
}

/// `fsm_vacuum_page`: the page's max, `None` past the end of the fork.
fn vacuum_page(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    a: Addr,
    start: u32,
    end: u32,
) -> Result<Option<u8>> {
    let Some(p) = read(pool, c, rel, a)? else {
        return Ok(None);
    };
    if a.level > 0 {
        let (mut s, mut s_slot) = location(start);
        let (mut e, mut e_slot) = location(end - 1);
        while s.level < a.level {
            (s, s_slot) = parent(s);
            (e, e_slot) = parent(e);
        }
        let start_slot = match s.logpageno.cmp(&a.logpageno) {
            std::cmp::Ordering::Equal => s_slot as i64,
            std::cmp::Ordering::Greater => SLOTS as i64,
            std::cmp::Ordering::Less => 0,
        };
        let end_slot = match e.logpageno.cmp(&a.logpageno) {
            std::cmp::Ordering::Equal => e_slot as i64,
            std::cmp::Ordering::Greater => SLOTS as i64 - 1,
            std::cmp::Ordering::Less => -1,
        };
        let mut eof = false;
        for slot in start_slot..=end_slot {
            let slot = slot as u32;
            let avail = if eof {
                0
            } else {
                match vacuum_page(pool, c, rel, child(a, slot), start, end)? {
                    Some(v) => v,
                    None => {
                        eof = true;
                        0
                    }
                }
            };
            if get_avail(&read(pool, c, rel, a)?.unwrap(), slot) != avail {
                modify(pool, c, rel, a, false, |p| ((), set_avail(p, slot, avail)))?;
            }
        }
    }
    let p = read(pool, c, rel, a)?.unwrap_or(p);
    let max = node(&p, 0);
    // Reset the next slot pointer (a hint, not even dirtying the page).
    if next_slot(&p) != 0 {
        modify(pool, c, rel, a, false, |p| (set_next_slot(p, 0), false))?;
    }
    Ok(Some(max))
}

/// `FreeSpaceMapPrepareTruncateRel`: clear the slots of heap blocks
/// `nblocks` on; the FSM fork's new length, if it shrinks.
pub fn prepare_truncate(
    pool: &mut Pool,
    c: &Cluster,
    rel: RelFileLocator,
    nblocks: u32,
) -> Result<Option<u32>> {
    if pool.nblocks(&c.smgr, rel, Fork::Fsm)? == 0 {
        return Ok(None);
    }
    let (a, slot) = location(nblocks);
    if slot > 0 {
        let blk = physical(a);
        if blk >= pool.nblocks(&c.smgr, rel, Fork::Fsm)? {
            return Ok(None);
        }
        // MarkBufferDirty + log_newpage_buffer (checksums on): logged
        // as an image when the pool lock goes.
        let p = pool.page(&c.smgr, c.checksums(), rel, Fork::Fsm, blk)?;
        if page::is_new(&p[..]) {
            page::init(&mut p[..], 0);
        }
        truncate_avail(&mut p[..], slot);
        if !c.checksums() {
            pool.skip_wal(rel, Fork::Fsm, blk);
        }
        Ok(Some(blk + 1))
    } else {
        let n = physical(a);
        if pool.nblocks(&c.smgr, rel, Fork::Fsm)? <= n {
            return Ok(None);
        }
        Ok(Some(n))
    }
}

/// The free space recorded for each heap block below `nblocks`
/// (`pg_freespacemap`'s `pg_freespace`).
pub fn recorded_all(c: &Cluster, rel: RelFileLocator, nblocks: u32) -> Result<Vec<usize>> {
    let mut pool = c.buffers.share(&c.io);
    (0..nblocks)
        .map(|b| recorded(&mut pool, c, rel, b))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        assert_eq!(SLOTS, 4069);
        assert_eq!(physical(ROOT), 0);
        assert_eq!(
            physical(Addr {
                level: 1,
                logpageno: 0
            }),
            1
        );
        assert_eq!(physical(location(0).0), 2);
        assert_eq!(physical(location(SLOTS).0), 3);
        assert_eq!(avail_to_cat(8000), 250);
        assert_eq!(needed_to_cat(100), 4);
    }

    #[test]
    fn set_and_find() {
        let mut p = vec![0u8; BLCKSZ];
        page::init(&mut p, 0);
        set_avail(&mut p, 5, 10);
        set_avail(&mut p, 9, 30);
        assert_eq!(node(&p, 0), 30);
        assert_eq!(search_avail(&mut p, 20, true), Some(9));
        assert_eq!(next_slot(&p), 10);
        assert_eq!(search_avail(&mut p, 5, true), Some(5));
        assert_eq!(search_avail(&mut p, 31, true), None);
        assert!(truncate_avail(&mut p, 6));
        assert_eq!(node(&p, 0), 10);
    }
}
