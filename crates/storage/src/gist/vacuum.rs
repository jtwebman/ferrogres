//! `gistbulkdelete` / `gistvacuumcleanup` (gistvacuum.c `gistvacuumscan`,
//! `gistvacuumpage`): leaf pages, in physical order, lose the entries of
//! dead heap rows (`PageIndexMultiDelete` + `GistMarkTuplesDeleted`).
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
    let mut pool = c.buffers.lock();
    let mut r = Rel::new(&mut pool, c, ix);
    let num_pages = r.pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    let mut stats = Stats {
        num_pages,
        ..Stats::default()
    };
    let mut buf = new_page();
    for blk in GIST_ROOT_BLKNO..num_pages {
        r.pool
            .get(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk, &mut buf)?;
        if page::is_new(&buf[..]) {
            continue;
        }
        let p = r.read(blk)?;
        if is_deleted(&p[..]) || !is_leaf(&p[..]) {
            continue;
        }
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
        }
        stats.num_index_tuples += keep.len() as f64;
    }
    Ok(stats)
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
