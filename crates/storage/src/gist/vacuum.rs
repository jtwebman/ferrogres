//! `gistbulkdelete` / `gistvacuumcleanup` (gistvacuum.c `gistvacuumscan`,
//! `gistvacuumpage`, `gistvacuum_delete_empty_pages`, `gistdeletepage`):
//! leaf pages, in physical order, lose the entries of dead heap rows
//! (`PageIndexMultiDelete` + `GistMarkTuplesDeleted`); then leaves left
//! empty are unlinked from their parents and marked deleted with the next
//! full xid, and deleted pages no snapshot can reach any more go to the
//! index's FSM, for [`Rel::alloc`] to reuse.
//!
//! Inserts run meanwhile: each page is locked while it is cleaned, and
//! the scan goes on to the blocks splits added until there are no more. A
//! split since the scan began (NSN past its start) that moved entries to
//! a reused block the scan already passed sends it back there. A leaf is
//! deleted locked after its parent (child before parent, as inserts
//! lock), both checked again first.
//!
//! Not done (ponytail): the `LOG` about pre-9.1 invalid inner tuples.

use super::*;
use crate::freespace;
use std::collections::{BTreeSet, HashSet};

/// `IndexBulkDeleteResult`'s counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub num_pages: u32,
    pub num_index_tuples: f64,
    pub tuples_removed: f64,
    pub pages_newly_deleted: u32,
    pub pages_deleted: u32,
    pub pages_free: u32,
}

/// `GistVacState`.
struct Vac<'g> {
    gone: Option<&'g dyn Fn(Tid) -> bool>,
    stats: Stats,
    start_nsn: u64,
    internal: BTreeSet<u32>,
    empty_leaves: HashSet<u32>,
}

/// `gistvacuumscan` with `gone` as the callback (`None`: the cleanup
/// pass's count only).
pub fn vacuum_scan(c: &Cluster, ix: &GistIndex, gone: Option<&HashSet<Tid>>) -> Result<Stats> {
    match gone {
        Some(g) => vacuum_scan_by(c, ix, Some(&|t| g.contains(&t))),
        None => vacuum_scan_by(c, ix, None),
    }
}

/// [`vacuum_scan`] dropping the entries whose heap TID `gone` picks
/// (index.c `validate_index` passes one that picks none and keeps them all).
pub fn vacuum_scan_by(
    c: &Cluster,
    ix: &GistIndex,
    gone: Option<&dyn Fn(Tid) -> bool>,
) -> Result<Stats> {
    let mut pool = c.buffers.write(&c.io);
    let mut r = Rel::new(&mut pool, c, ix);
    let start_nsn = if r.pool.needs_wal(&c.smgr, ix.loc, Fork::Main) {
        c.insert_lsn()?
    } else {
        // XLogGetFakeLSN
        r.log_pages(&[])?
    };
    let mut v = Vac {
        gone,
        stats: Stats::default(),
        start_nsn,
        internal: BTreeSet::new(),
        empty_leaves: HashSet::new(),
    };
    let mut blk = GIST_ROOT_BLKNO;
    let num_pages = loop {
        let num_pages = r.pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
        if blk >= num_pages {
            break num_pages;
        }
        while blk < num_pages {
            vacuum_page(&mut r, &mut v, blk)?;
            blk += 1;
        }
    };
    if v.stats.pages_free > 0 {
        // IndexFreeSpaceMapVacuum
        freespace::vacuum_range(r.pool, c, ix.loc, 0, u32::MAX)?;
    }
    v.stats.num_pages = num_pages;
    delete_empty_pages(&mut r, &mut v)?;
    Ok(v.stats)
}

/// `gistvacuumpage`: page `orig` locked: recorded free if recyclable;
/// a leaf loses its dead entries (and is remembered if left empty), an
/// internal page is remembered; then the pages a split since the scan
/// began moved entries to behind the scan.
// matches src/backend/access/gist/gistvacuum.c gistvacuumpage
fn vacuum_page(r: &mut Rel, v: &mut Vac, orig: u32) -> Result<()> {
    let (c, ix) = (r.c, r.ix);
    let mut blk = orig;
    loop {
        let mut recurse_to = INVALID_BLOCK;
        let mut p = new_page();
        p.copy_from_slice(&r.pool.lock_page(&c.smgr, ix.loc, Fork::Main, blk)?[..]);
        if recyclable(c, &p[..]) {
            // RecordFreeIndexPage
            freespace::record(r.pool, c, ix.loc, blk, BLCKSZ - 1)?;
            v.stats.pages_deleted += 1;
            v.stats.pages_free += 1;
        } else if is_deleted(&p[..]) {
            v.stats.pages_deleted += 1;
        } else if is_leaf(&p[..]) {
            let rl = rightlink(&p[..]);
            if (follow_right(&p[..]) || v.start_nsn < nsn(&p[..]))
                && rl != INVALID_BLOCK
                && rl < orig
            {
                recurse_to = rl;
            }
            let items = page_items(&p[..]);
            let keep: Vec<Vec<u8>> = match v.gone {
                Some(g) => items.iter().filter(|t| !g(heap_tid(t))).cloned().collect(),
                None => items.clone(),
            };
            if keep.len() != items.len() {
                v.stats.tuples_removed += (items.len() - keep.len()) as f64;
                let mut np = new_page();
                np.copy_from_slice(&p[..]);
                page::set_lower(&mut np[..], page::HEADER_SIZE as u16);
                np[14..16].copy_from_slice(&(SPECIAL as u16).to_le_bytes());
                fill_buffer(&mut np[..], &keep)?;
                let f = flags(&np[..]);
                set_flags(&mut np[..], f | F_TUPLES_DELETED);
                r.write(blk, &np[..])?;
                r.log_pages(&[blk])?;
            }
            if keep.is_empty() {
                // (not when recursing: the next VACUUM gets it)
                if blk == orig {
                    v.empty_leaves.insert(blk);
                }
            } else {
                v.stats.num_index_tuples += keep.len() as f64;
            }
        } else if blk == orig {
            v.internal.insert(blk);
        }
        r.unlock(blk)?;
        if recurse_to == INVALID_BLOCK {
            return Ok(());
        }
        blk = recurse_to;
    }
}

/// `gistvacuum_delete_empty_pages`: each internal page's downlinks to
/// the empty leaves seen, deleted one by one (never the last downlink).
// matches src/backend/access/gist/gistvacuum.c gistvacuum_delete_empty_pages
fn delete_empty_pages(r: &mut Rel, v: &mut Vac) -> Result<()> {
    let mut remaining = v.empty_leaves.len();
    let internal = std::mem::take(&mut v.internal);
    for parent in internal {
        if remaining == 0 {
            break;
        }
        let p = r.read(parent)?;
        if is_deleted(&p[..]) || is_leaf(&p[..]) {
            continue;
        }
        let maxoff = page::max_offset(&p[..]);
        let mut todelete: Vec<(u16, u32)> = Vec::new();
        for off in 1..=maxoff {
            if todelete.len() + 1 >= maxoff as usize {
                break;
            }
            let leaf = downlink(nbtree::item(&p[..], off));
            if v.empty_leaves.contains(&leaf) {
                todelete.push((off, leaf));
            }
        }
        let mut deleted = 0;
        for &(off, leaf) in &todelete {
            // the leaf first, then the parent (insert's order)
            let lp = r.lock(leaf)?;
            let pp = r.lock(parent)?;
            let last = page::max_offset(&pp[..]) <= 1;
            if !last && delete_page(r, v, parent, pp, off - deleted, leaf, lp)? {
                deleted += 1;
            }
            r.unlock(parent)?;
            r.unlock(leaf)?;
            if last {
                break;
            }
        }
        remaining = remaining.saturating_sub(todelete.len());
    }
    Ok(())
}

/// `gistdeletepage`: delete `leaf` (locked, as `lp`) and its downlink at
/// `off` in `parent` (locked, as `pp`) if the leaf is still empty and the
/// downlink still there; false if a concurrent insert or split got in the
/// way (the next VACUUM tries again).
// matches src/backend/access/gist/gistvacuum.c gistdeletepage
fn delete_page(
    r: &mut Rel,
    v: &mut Vac,
    parent: u32,
    mut pp: Page,
    off: u16,
    leaf: u32,
    mut lp: Page,
) -> Result<bool> {
    if !is_leaf(&lp[..]) || follow_right(&lp[..]) || page::max_offset(&lp[..]) != 0 {
        return Ok(false);
    }
    if is_deleted(&pp[..]) || is_leaf(&pp[..]) {
        return Ok(false);
    }
    let maxoff = page::max_offset(&pp[..]);
    if maxoff < off || maxoff <= 1 || downlink(nbtree::item(&pp[..], off)) != leaf {
        return Ok(false);
    }
    // In-progress scans that saw the downlink may still visit the page:
    // it is recycled once every snapshot is newer than the next xid now.
    let (c, loc) = (r.c, r.ix.loc);
    let txid = c.next_full_xid();
    set_deleted(&mut lp[..], txid);
    v.stats.pages_newly_deleted += 1;
    v.stats.pages_deleted += 1;
    crate::gin::delete_item(&mut pp[..], off);
    r.write(leaf, &lp[..])?;
    r.write(parent, &pp[..])?;
    if r.pool.needs_wal(&c.smgr, loc, Fork::Main) {
        // gistXLogPageDelete: gistxlogPageDelete {deleteXid, downlinkOffset}
        use crate::xlog::{Put, REGBUF_STANDARD, RM_GIST_ID, Record};
        let mut rec = Record::new(RM_GIST_ID, xlog::PAGE_DELETE, 0);
        rec.main.u64(txid).u16(off);
        rec.block(0, loc, Fork::Main, leaf, REGBUF_STANDARD);
        rec.block(1, loc, Fork::Main, parent, REGBUF_STANDARD);
        c.buffers.log(r.pool, &rec)?;
    } else {
        // XLogGetFakeLSN on both
        r.log_pages(&[leaf, parent])?;
    }
    Ok(true)
}

/// `gistvacuumcleanup`: after a bulk delete its stats, else a counting
/// scan; no more tuples than the heap when that count is exact.
pub fn cleanup(
    c: &Cluster,
    ix: &GistIndex,
    stats: Option<Stats>,
    num_heap_tuples: f64,
    estimated: bool,
) -> Result<Stats> {
    let mut s = match stats {
        Some(s) => s,
        None => vacuum_scan(c, ix, None)?,
    };
    if !estimated && s.num_index_tuples > num_heap_tuples {
        s.num_index_tuples = num_heap_tuples;
    }
    Ok(s)
}
