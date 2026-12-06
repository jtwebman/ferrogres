//! `gistbulkdelete` / `gistvacuumcleanup` (gistvacuum.c `gistvacuumscan`,
//! `gistvacuumpage`): leaf pages, in physical order, lose the entries of
//! dead heap rows (`PageIndexMultiDelete` + `GistMarkTuplesDeleted`).
//!
//! Inserts run meanwhile: each page is locked while it is cleaned, and
//! the scan goes on to the blocks splits added until there are no more.
//! (No page is ever reused, so a split moves entries only to later
//! blocks: nothing to go back for.)
//!
//! Not done (ponytail): deleting emptied leaf pages
//! (`gistvacuum_delete_empty_pages`: they stay), the index FSM, and
//! GiST's WAL records (pages go as full-page images, like every GiST
//! write here).

use super::*;
use std::collections::HashSet;

/// `IndexBulkDeleteResult`'s counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub num_pages: u32,
    pub num_index_tuples: f64,
    pub tuples_removed: f64,
}

/// `gistvacuumscan` with `gone` as the callback (`None`: the cleanup
/// pass's count only).
pub fn vacuum_scan(c: &Cluster, ix: &GistIndex, gone: Option<&HashSet<Tid>>) -> Result<Stats> {
    let mut pool = c.buffers.write();
    let mut r = Rel::new(&mut pool, c, ix);
    let mut stats = Stats::default();
    let mut buf = new_page();
    let mut blk = GIST_ROOT_BLKNO;
    loop {
        let num_pages = r.pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
        if blk >= num_pages {
            stats.num_pages = num_pages;
            break;
        }
        while blk < num_pages {
            vacuum_page(&mut r, &mut stats, gone, blk, &mut buf)?;
            blk += 1;
        }
    }
    Ok(stats)
}

/// `gistvacuumpage`: leaf `blk`'s dead entries go, the page locked.
fn vacuum_page(
    r: &mut Rel,
    stats: &mut Stats,
    gone: Option<&HashSet<Tid>>,
    blk: u32,
    buf: &mut Page,
) -> Result<()> {
    let (c, ix) = (r.c, r.ix);
    r.pool
        .get(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk, buf)?;
    if page::is_new(&buf[..]) || is_deleted(&buf[..]) || !is_leaf(&buf[..]) {
        return Ok(());
    }
    let p = r.lock(blk)?;
    // (the root may have split meanwhile, no longer a leaf)
    if !is_deleted(&p[..]) && is_leaf(&p[..]) {
        let items = page_items(&p[..]);
        let keep: Vec<Vec<u8>> = match gone {
            Some(g) => items
                .iter()
                .filter(|t| !g.contains(&heap_tid(t)))
                .cloned()
                .collect(),
            None => items.clone(),
        };
        if keep.len() != items.len() {
            stats.tuples_removed += (items.len() - keep.len()) as f64;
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
        stats.num_index_tuples += keep.len() as f64;
    }
    r.unlock(blk)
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
