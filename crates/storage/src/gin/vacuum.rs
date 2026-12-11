//! `ginbulkdelete` / `ginvacuumcleanup` (ginvacuum.c): entry leaf tuples'
//! posting lists and posting tree leaves lose the TIDs of dead heap rows;
//! the cleanup pass counts pages and entries into the metapage
//! (`ginUpdateStats`).
//!
//! Both first move the pending list into the trees (`ginInsertCleanup`
//! with `maintenance_work_mem`; after a bulk delete the cleanup finds it
//! empty).
//!
//! A posting tree left with an empty leaf is scanned again under its
//! root's cleanup lock, and its empty pages that are neither leftmost
//! nor rightmost on their level are deleted (`ginScanPostingTreeToDelete`,
//! `ginDeletePostingPage`), logged as `XLOG_GIN_DELETE_PAGE`. Other
//! changes go as full-page images like every other GIN write (ponytail:
//! no `XLOG_GIN_VACUUM_PAGE` / `VACUUM_DATA_LEAF_PAGE` records).

use super::btree::{delete_posting_item, leaf_items, posting_item, vacuum_data_leaf};
use super::*;
use crate::xlog::{self, Put};
use std::collections::HashSet;

/// `IndexBulkDeleteResult`'s counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub num_pages: u32,
    pub num_index_tuples: f64,
    pub tuples_removed: f64,
}

/// `ginbulkdelete`: each entry leaf, then the posting trees it points
/// to, one leaf at a time; a page that loses TIDs is changed under its
/// lock (read again there: inserts and splits go on meanwhile).
pub fn bulk_delete(
    c: &Cluster,
    ix: &GinIndex,
    gone: &HashSet<Tid>,
    work_mem_kb: usize,
) -> Result<Stats> {
    bulk_delete_by(c, ix, &|t| gone.contains(&t), work_mem_kb)
}

/// [`bulk_delete`] of the TIDs `is_gone` picks (index.c `validate_index`
/// passes one that picks none and keeps them all).
pub fn bulk_delete_by(
    c: &Cluster,
    ix: &GinIndex,
    is_gone: &dyn Fn(Tid) -> bool,
    work_mem_kb: usize,
) -> Result<Stats> {
    let mut pool = c.buffers.write(&c.io);
    let mut r = Rel {
        pool: &mut pool,
        c,
        ix,
        stats: None,
        x: None,
    };
    r.insert_cleanup(true, false, true, work_mem_kb)?;
    let mut stats = Stats::default();
    // the leftmost entry leaf
    let mut blk = GIN_ROOT_BLKNO;
    loop {
        let p = r.read(blk)?;
        if is_leaf(&p[..]) {
            break;
        }
        blk = tuple_block(nbtree::item(&p[..], 1));
    }
    loop {
        let mut p = r.read(blk)?;
        let mut v = vacuum_entry_page(ix, &p[..], is_gone)?;
        if v.0.is_some() {
            p = r.lock(blk)?;
            v = vacuum_entry_page(ix, &p[..], is_gone)?;
            if let Some(np) = &v.0 {
                r.write(blk, &np[..])?;
            }
            r.unlock(blk)?;
        }
        let (_, roots, removed) = v;
        stats.tuples_removed += removed as f64;
        for root in roots {
            // ginVacuumPostingTree: its leaves, left to right
            let mut b = root;
            loop {
                let p = r.read(b)?;
                if is_leaf(&p[..]) {
                    break;
                }
                b = btree::posting_item(&p[..], 1).0;
            }
            let mut void = false;
            loop {
                let mut p = r.read(b)?;
                if vacuum_data_leaf(&p[..], is_gone).0.is_some() {
                    p = r.lock(b)?;
                    let n = leaf_items(&p[..]).len();
                    let (np, live) = vacuum_data_leaf(&p[..], is_gone);
                    if let Some(np) = np {
                        stats.tuples_removed += (n - live) as f64;
                        r.write(b, &np[..])?;
                        p = np;
                    }
                    r.unlock(b)?;
                }
                void |= leaf_items(&p[..]).is_empty();
                if is_rightmost(&p[..]) {
                    break;
                }
                b = rightlink(&p[..]);
            }
            if void {
                r.delete_empty_pages(root)?;
            }
        }
        if is_rightmost(&p[..]) {
            break;
        }
        blk = rightlink(&p[..]);
    }
    Ok(stats)
}

/// One level of `ginScanPostingTreeToDelete`'s descent
/// (`DataPageDeleteStack`): the page last kept on it, held, the left
/// sibling of the next one.
#[derive(Default)]
struct DelLevel {
    left: Option<u32>,
}

impl Rel<'_> {
    /// `ginVacuumPostingTree`'s second pass: the posting tree at `root`
    /// under its root's cleanup lock (no insert in it: they keep the root
    /// pinned), its empty pages deleted.
    fn delete_empty_pages(&mut self, root: u32) -> Result<()> {
        let (c, loc) = (self.c, self.ix.loc);
        loop {
            self.lock(root)?;
            if self.pool.cleanup_ok(loc, Fork::Main, root, 0) {
                break;
            }
            self.unlock(root)?;
            c.buffers.wait_for_pins(loc, Fork::Main, root, 0);
        }
        let mut levels = vec![DelLevel::default()];
        let r = self.scan_to_delete(&mut levels, 0, root, &[], 0);
        // the root, or what an error left held
        for l in levels.iter().rev().filter_map(|l| l.left) {
            self.unlock(l)?;
        }
        r.map(drop)
    }

    /// `ginScanPostingTreeToDelete`: page `blk` (held) at depth `d`,
    /// linked from offset `myoff` of the last of `parents`, its children
    /// first; true if it was deleted. The path down to it stays held, and
    /// each level's left sibling (lock order: left to right, as
    /// `ginStepRight`).
    fn scan_to_delete(
        &mut self,
        levels: &mut Vec<DelLevel>,
        d: usize,
        blk: u32,
        parents: &[u32],
        myoff: u16,
    ) -> Result<bool> {
        let mut p = self.read(blk)?;
        if !is_leaf(&p[..]) {
            if levels.len() == d + 1 {
                levels.push(DelLevel::default());
            }
            let path: Vec<u32> = parents.iter().copied().chain([blk]).collect();
            let mut i = 1;
            while i <= opaque_maxoff(&p[..]) {
                let child = posting_item(&p[..], i).0;
                self.lock(child)?;
                // a child deleted took its downlink: the same offset again
                if !self.scan_to_delete(levels, d + 1, child, &path, i)? {
                    i += 1;
                }
                p = self.read(blk)?;
            }
            if is_rightmost(&p[..])
                && let Some(l) = levels[d + 1].left.take()
            {
                self.unlock(l)?;
            }
        }
        let empty = if is_leaf(&p[..]) {
            leaf_items(&p[..]).is_empty()
        } else {
            opaque_maxoff(&p[..]) < 1
        };
        // Not the leftmost nor the rightmost; neither it nor its left
        // sibling (by the parent level, so maybe not by rightlinks: an
        // incomplete split's right half has no downlink) half split.
        if let Some(left) = levels[d].left
            && empty
            && !is_rightmost(&p[..])
            && flags(&p[..]) & GIN_INCOMPLETE_SPLIT == 0
            && flags(&self.read(left)?[..]) & GIN_INCOMPLETE_SPLIT == 0
        {
            self.delete_posting_page(blk, left, *parents.last().unwrap(), myoff)?;
            self.unlock(blk)?;
            return Ok(true);
        }
        if let Some(l) = levels[d].left.replace(blk) {
            self.unlock(l)?;
        }
        Ok(false)
    }

    /// `ginDeletePostingPage`: page `blk` out of its level's chain (left
    /// sibling `left`'s rightlink skips it) and its downlink at `myoff`
    /// out of `parent`; marked deleted with the next xid, which no scan
    /// that read a link to it precedes. All three held.
    fn delete_posting_page(&mut self, blk: u32, left: u32, parent: u32, myoff: u16) -> Result<()> {
        let mut p = self.read(blk)?;
        let right = rightlink(&p[..]);
        // inserts that would have gone to it go to its right sibling
        crate::predicate::page_combine(self.c, &self.ix.loc, blk, right);
        let mut lp = self.read(left)?;
        debug_assert_eq!(rightlink(&lp[..]), blk);
        set_rightlink(&mut lp[..], right);
        self.write(left, &lp[..])?;
        let mut pp = self.read(parent)?;
        debug_assert_eq!(posting_item(&pp[..], myoff).0, blk);
        delete_posting_item(&mut pp[..], myoff);
        self.write(parent, &pp[..])?;
        // the rightlink stays, for scans on their way through it
        let xid = self.c.next_full_xid() as u32;
        let f = flags(&p[..]) | GIN_DELETED;
        set_flags(&mut p[..], f);
        p[20..24].copy_from_slice(&xid.to_le_bytes()); // GinPageSetDeleteXid
        self.write(blk, &p[..])?;
        // ginxlogDeletePage {parentOffset, rightLink, deleteXid}
        let mut rec = xlog::Record::new(xlog::RM_GIN_ID, 0x50, 0);
        let loc = self.ix.loc;
        rec.block(0, loc, Fork::Main, blk, 0);
        rec.block(1, loc, Fork::Main, parent, xlog::REGBUF_STANDARD);
        rec.block(2, loc, Fork::Main, left, 0);
        rec.main.u16(myoff).u16(0).u32(right).u32(xid);
        self.c.buffers.log(self.pool, &rec).map(drop)
    }
}

/// `ginVacuumEntryPage`: entry leaf `p` without the TIDs `is_gone`
/// picks (`None` if it loses none), the posting trees it points to, and
/// how many TIDs went.
#[allow(clippy::type_complexity)]
fn vacuum_entry_page(
    ix: &GinIndex,
    p: &[u8],
    is_gone: &dyn Fn(Tid) -> bool,
) -> Result<(Option<Page>, Vec<u32>, usize)> {
    let mut np = new_page();
    np.copy_from_slice(p);
    let mut changed = false;
    let mut roots = Vec::new();
    let mut removed = 0;
    for off in 1..=page::max_offset(p) {
        let t = nbtree::item(&np[..], off).to_vec();
        if is_posting_tree(&t) {
            roots.push(tuple_block(&t));
            continue;
        }
        if nposting(&t) == 0 {
            continue;
        }
        let items = read_posting(ix, &t)?;
        let kept: Vec<Tid> = items.iter().copied().filter(|&t| !is_gone(t)).collect();
        if kept.len() == items.len() {
            continue;
        }
        removed += items.len() - kept.len();
        // the tuple re-formed in place
        let key = tuple_key(ix, &t)?;
        let seg = if kept.is_empty() {
            Vec::new()
        } else {
            postinglist::compress(&kept, GIN_MAX_ITEM_SIZE).0
        };
        let nt = form_tuple(ix, &key, &seg, kept.len(), true)?.unwrap();
        delete_item(&mut np[..], off);
        if !nbtree::add_item(&mut np[..], &nt, nt.len(), off) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "failed to add item to index page in \"%s\"", &ix.name
            ));
        }
        changed = true;
    }
    Ok((changed.then_some(np), roots, removed))
}

/// `ginvacuumcleanup`: the metapage's page and entry counts, free pages
/// into the free space map; the index's tuples are the heap's
/// (`num_heap_tuples`).
pub fn cleanup(
    c: &Cluster,
    ix: &GinIndex,
    num_heap_tuples: f64,
    work_mem_kb: usize,
) -> Result<Stats> {
    let mut pool = c.buffers.write(&c.io);
    Rel {
        pool: &mut pool,
        c,
        ix,
        stats: None,
        x: None,
    }
    .insert_cleanup(true, false, true, work_mem_kb)?;
    let npages = pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    let (mut entry_pages, mut data_pages, mut entries) = (0u32, 0u32, 0i64);
    let mut p = new_page();
    for blk in GIN_ROOT_BLKNO..npages {
        pool.get(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk, &mut p)?;
        if recyclable(c, &p[..]) {
            crate::freespace::record(&mut pool, c, ix.loc, blk, BLCKSZ - 1)?;
            continue;
        }
        // a deleted page not yet recyclable counts (as stock's does)
        if is_data(&p[..]) {
            data_pages += 1;
        } else if flags(&p[..]) & GIN_LIST == 0 {
            entry_pages += 1;
            if is_leaf(&p[..]) {
                entries += page::max_offset(&p[..]) as i64;
            }
        }
    }
    let mp = pool.page(
        &c.smgr,
        c.checksums(),
        ix.loc,
        Fork::Main,
        GIN_METAPAGE_BLKNO,
    )?;
    let mut m = read_meta(&mp[..]);
    m.n_total_pages = npages;
    m.n_entry_pages = entry_pages;
    m.n_data_pages = data_pages;
    m.n_entries = entries;
    write_meta(&mut mp[..], &m);
    c.buffers
        .unlock(&mut pool, ix.loc, Fork::Main, GIN_METAPAGE_BLKNO)?;
    // IndexFreeSpaceMapVacuum
    crate::freespace::vacuum_range(&mut pool, c, ix.loc, 0, u32::MAX)?;
    Ok(Stats {
        num_pages: npages,
        num_index_tuples: num_heap_tuples.max(0.0),
        tuples_removed: 0.0,
    })
}
