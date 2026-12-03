//! `btbulkdelete` / `btvacuumcleanup` (nbtree.c `btvacuumscan`,
//! `btvacuumpage`, `btreevacuumposting`; nbtpage.c `_bt_delitems_vacuum`):
//! every leaf page in physical order loses the entries (and posting list
//! TIDs) of dead heap rows, one `XLOG_BTREE_VACUUM` per changed page.
//!
//! Not done (ponytail): page deletion (`_bt_pagedel`: emptied leaf pages
//! stay, still linked, which scans and inserts handle) and recycling into
//! the index's FSM; the writer holds the pool lock, so there is no
//! concurrent split to backtrack for (`btpo_cycleid`).

use super::*;
use crate::Transaction;
use crate::xlog::Put;
use std::collections::HashSet;

const XLOG_BTREE_VACUUM: u8 = 0xC0;

/// `IndexBulkDeleteResult`'s counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub num_pages: u32,
    pub num_index_tuples: f64,
    pub tuples_removed: f64,
}

/// `btbulkdelete`: drop the entries pointing at `dead`.
pub fn bulk_delete(x: &Transaction, ix: &BtIndex, dead: &HashSet<Tid>) -> Result<Stats> {
    let c = x.cluster();
    let mut pool = c.buffers.lock();
    let mut r = Rel {
        pool: &mut pool,
        c,
        ix,
        xid: x.xid_if_any().unwrap_or(0),
    };
    let num_pages = r.pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    let mut stats = Stats {
        num_pages,
        ..Stats::default()
    };
    for blk in BTREE_METAPAGE + 1..num_pages {
        let mut p = new_page();
        r.pool
            .get(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk, &mut p)?;
        if page::is_new(&p[..]) {
            continue;
        }
        let p = r.read(blk)?;
        let flags = opaque_flags(&p[..]);
        if flags & (BTP_DELETED | BTP_HALF_DEAD) != 0 || !is_leaf(&p[..]) {
            continue;
        }
        let (minoff, maxoff) = (first_data_key(&p[..]), page::max_offset(&p[..]));
        let mut deletable = Vec::new();
        let mut updatable: Vec<(u16, Vec<u16>, Vec<Tid>)> = Vec::new();
        let mut live = 0usize;
        for off in minoff..=maxoff {
            let it = item(&p[..], off);
            if !is_posting(it) {
                if heap_tid(it).is_some_and(|t| dead.contains(&t)) {
                    deletable.push(off);
                    stats.tuples_removed += 1.0;
                } else {
                    live += 1;
                }
                continue;
            }
            // btreevacuumposting
            let n = nposting(it);
            let gone: Vec<u16> = (0..n)
                .filter(|&k| dead.contains(&posting_tid(it, k)))
                .map(|k| k as u16)
                .collect();
            let keep: Vec<Tid> = (0..n)
                .filter(|&k| !gone.contains(&(k as u16)))
                .map(|k| posting_tid(it, k))
                .collect();
            stats.tuples_removed += gone.len() as f64;
            live += keep.len();
            if keep.is_empty() {
                deletable.push(off);
            } else if !gone.is_empty() {
                updatable.push((off, gone, keep));
            }
        }
        if !deletable.is_empty() || !updatable.is_empty() {
            // _bt_delitems_vacuum, as btree_xlog_vacuum replays it
            let mut np = p.clone();
            for (off, _, keep) in &updatable {
                let t = form_posting(item(&p[..], *off), keep);
                if !overwrite_item(&mut np[..], *off, &t) {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "failed to update partially dead item in block %u of index \"%s\"",
                        blk,
                        &ix.name
                    ));
                }
            }
            if !deletable.is_empty() {
                delete_items(&mut np[..], &deletable);
            }
            let f = opaque_flags(&np[..]);
            set_flags(&mut np[..], f & !BTP_HAS_GARBAGE);
            set_cycleid(&mut np[..], 0);
            r.write(blk, &np[..])?;
            let mut main = Vec::new();
            main.u16(deletable.len() as u16).u16(updatable.len() as u16);
            let mut d = Vec::new();
            for &o in &deletable {
                d.u16(o);
            }
            for (o, _, _) in &updatable {
                d.u16(*o);
            }
            for (_, gone, _) in &updatable {
                d.u16(gone.len() as u16);
                for &g in gone {
                    d.u16(g);
                }
            }
            r.log(
                XLOG_BTREE_VACUUM,
                main,
                vec![(0, blk, crate::xlog::REGBUF_STANDARD, d)],
            )?;
        }
        if minoff <= page::max_offset(&r.read(blk)?[..]) {
            stats.num_index_tuples += live as f64;
        }
    }
    Ok(stats)
}

/// `btvacuumcleanup` after a bulk delete: the count is exact, but no
/// more than the heap's when that is (`!estimated_count`).
pub fn cleanup(mut s: Stats, num_heap_tuples: f64, estimated: bool) -> Stats {
    if !estimated && s.num_index_tuples > num_heap_tuples {
        s.num_index_tuples = num_heap_tuples;
    }
    s
}
