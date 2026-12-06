//! `ginbulkdelete` / `ginvacuumcleanup` (ginvacuum.c): entry leaf tuples'
//! posting lists and posting tree leaves lose the TIDs of dead heap rows;
//! the cleanup pass counts pages and entries into the metapage
//! (`ginUpdateStats`).
//!
//! Both first move the pending list into the trees (`ginInsertCleanup`
//! with `maintenance_work_mem`; after a bulk delete the cleanup finds it
//! empty).
//!
//! Not done (ponytail): deleting emptied posting tree pages
//! (`ginDeletePostingPage`: they stay, empty), and GIN's own WAL records:
//! changed pages are logged as full-page images like every other GIN write.

use super::btree::vacuum_data_leaf;
use super::*;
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
    let mut pool = c.buffers.write();
    let mut r = Rel {
        pool: &mut pool,
        c,
        ix,
        stats: None,
        x: None,
    };
    r.insert_cleanup(true, false, true, work_mem_kb)?;
    let mut stats = Stats::default();
    let is_gone = |t: Tid| gone.contains(&t);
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
        let mut v = vacuum_entry_page(ix, &p[..], &is_gone)?;
        if v.0.is_some() {
            p = r.lock(blk)?;
            v = vacuum_entry_page(ix, &p[..], &is_gone)?;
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
            loop {
                let mut p = r.read(b)?;
                if vacuum_data_leaf(&p[..], &is_gone).0.is_some() {
                    p = r.lock(b)?;
                    let n = btree::leaf_items(&p[..]).len();
                    let (np, live) = vacuum_data_leaf(&p[..], &is_gone);
                    if let Some(np) = np {
                        stats.tuples_removed += (n - live) as f64;
                        r.write(b, &np[..])?;
                    }
                    r.unlock(b)?;
                }
                if is_rightmost(&p[..]) {
                    break;
                }
                b = rightlink(&p[..]);
            }
        }
        if is_rightmost(&p[..]) {
            break;
        }
        blk = rightlink(&p[..]);
    }
    Ok(stats)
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
    let mut pool = c.buffers.write();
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
        if recyclable(&p[..]) {
            crate::freespace::record(&mut pool, c, ix.loc, blk, BLCKSZ - 1)?;
            continue;
        }
        if flags(&p[..]) & GIN_DELETED != 0 {
            continue;
        }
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
