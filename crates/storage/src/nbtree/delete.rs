//! Index tuple deletion on a full leaf before it splits: simple deletion
//! of LP_DEAD items and of their heap blocks' other dead entries
//! (nbtinsert.c `_bt_simpledel_pass`, `_bt_deadblocks`), bottom-up
//! deletion of old versions (nbtdedup.c `_bt_bottomupdel_pass`), both
//! through nbtpage.c `_bt_delitems_delete_check` and heapam.c
//! `heap_index_delete_tuples` (logged as XLOG_BTREE_DELETE).

use super::*;
use crate::TransactionId;
use crate::heap::{self, HEAP_HOT_UPDATED, HEAP_ONLY_TUPLE, HeapTuple};

/// `BOTTOMUP_MAX_NBLOCKS`, `BOTTOMUP_TOLERANCE_NBLOCKS`.
const BOTTOMUP_MAX_NBLOCKS: usize = 6;
const BOTTOMUP_TOLERANCE_NBLOCKS: i64 = 3;

/// `TM_IndexDelete`: a heap TID and its `TM_IndexStatus` (by `id`).
#[derive(Clone, Copy)]
struct DelTid {
    tid: Tid,
    id: usize,
}

/// `TM_IndexStatus`.
struct Status {
    idxoffnum: u16,
    knowndeletable: bool,
    promising: bool,
    freespace: usize,
}

/// `TM_IndexDeleteOp`.
struct DelOp {
    bottomup: bool,
    bottomupfreespace: usize,
    deltids: Vec<DelTid>,
    status: Vec<Status>,
}

impl DelOp {
    fn new(bottomup: bool, bottomupfreespace: usize) -> DelOp {
        DelOp {
            bottomup,
            bottomupfreespace,
            deltids: Vec::new(),
            status: Vec::new(),
        }
    }

    fn push(
        &mut self,
        tid: Tid,
        idxoffnum: u16,
        knowndeletable: bool,
        promising: bool,
        freespace: usize,
    ) {
        let id = self.status.len();
        self.deltids.push(DelTid { tid, id });
        self.status.push(Status {
            idxoffnum,
            knowndeletable,
            promising,
            freespace,
        });
    }
}

/// The heap relation an insert's entries point into, and the horizon
/// before which its versions are dead to everyone (`GlobalVisTestFor`).
pub(super) struct HeapRef {
    pub loc: RelFileLocator,
    pub horizon: TransactionId,
}

/// `_bt_simpledel_pass`: the LP_DEAD items `deletable` go, with the other
/// entries pointing into their heap blocks (or the new item's) that the
/// heap says are dead.
pub(super) fn simpledel_pass(
    r: &mut Rel,
    blk: u32,
    page: &mut [u8],
    heap: &HeapRef,
    deletable: &[u16],
    newitem: &[u8],
) -> Result<()> {
    // _bt_deadblocks
    let mut deadblocks = vec![read_tid(newitem, 0).0];
    for &off in deletable {
        deadblocks.extend(heap_tids(item(page, off)).iter().map(|t| t.0));
    }
    deadblocks.sort_unstable();
    let mut d = DelOp::new(false, 0);
    for off in first_data_key(page)..=page::max_offset(page) {
        let dead = item_is_dead(page, off);
        for tid in heap_tids(item(page, off)) {
            if deadblocks.binary_search(&tid.0).is_ok() {
                d.push(tid, off, dead, false, 0);
            }
        }
    }
    delitems_delete_check(r, blk, page, heap, d)
}

/// `_bt_bottomupdel_pass`: delete old versions of duplicates (an UPDATE
/// that changed no indexed column comes in); whether the page then has
/// room enough not to need deduplication.
pub(super) fn bottomupdel_pass(
    r: &mut Rel,
    blk: u32,
    page: &mut [u8],
    heap: &HeapRef,
    newitemsz: usize,
) -> Result<bool> {
    let newitemsz = newitemsz + ITEMID;
    let nkeyatts = r.ix.nkeyatts();
    // (not really deduplicating)
    let mut st = super::insert::Dedup::new(BLCKSZ);
    let mut d = DelOp::new(true, (BLCKSZ / 16).max(newitemsz));
    let mut nintervals = 0;
    let (minoff, maxoff) = (first_data_key(page), page::max_offset(page));
    let mut baseoff = minoff;
    for off in minoff..=maxoff {
        let t = item(page, off);
        if off == minoff {
            st.start_pending(t);
        } else if keep_natts_fast(r.ix, &st.base, t)? > nkeyatts && st.save_htid(t) {
        } else {
            bottomupdel_finish_pending(page, &mut st, baseoff, &mut d, &mut nintervals);
            st.start_pending(t);
            baseoff = off;
        }
    }
    bottomupdel_finish_pending(page, &mut st, baseoff, &mut d, &mut nintervals);
    delitems_delete_check(r, blk, page, heap, d)?;
    if nintervals == 0 {
        return Ok(true); // never deduplicate a page without duplicates
    }
    Ok(exact_free_space(page) >= (BLCKSZ / 24).max(newitemsz))
}

/// `_bt_bottomupdel_finish_pending`: the pending interval's TIDs, those
/// of duplicates promising.
fn bottomupdel_finish_pending(
    page: &[u8],
    st: &mut super::insert::Dedup,
    baseoff: u16,
    d: &mut DelOp,
    nintervals: &mut usize,
) {
    let dupinterval = st.nitems > 1;
    for i in 0..st.nitems {
        let off = baseoff + i as u16;
        let t = item(page, off);
        if !is_posting(t) {
            let len = page::item_id(page, off).len as usize;
            d.push(read_tid(t, 0), off, false, dupinterval, len + ITEMID);
            continue;
        }
        let n = nposting(t);
        let (mut first, mut last) = (false, false);
        if dupinterval {
            let (min, mid, max) = (
                posting_tid(t, 0).0,
                posting_tid(t, n / 2).0,
                posting_tid(t, n - 1).0,
            );
            first = min == mid;
            last = !first && mid == max;
        }
        for p in 0..n {
            let promising = first && p == 0 || last && p == n - 1;
            d.push(posting_tid(t, p), off, false, promising, TID_SIZE);
        }
    }
    if dupinterval {
        *nintervals += 1;
    }
    st.htids.clear();
    st.nitems = 0;
    st.phystupsize = 0;
}

/// `_bt_delitems_delete_check`: ask the heap which TIDs are dead, then
/// delete the items all of whose TIDs are, and shrink the posting lists
/// some of whose are (`_bt_delitems_delete`).
fn delitems_delete_check(
    r: &mut Rel,
    blk: u32,
    page: &mut [u8],
    heap: &HeapRef,
    mut d: DelOp,
) -> Result<()> {
    let horizon = index_delete_tuples(r, heap, blk, &mut d)?;
    d.deltids.sort_by_key(|t| t.id);
    let n = d.deltids.len();
    let (mut deletable, mut updatable) = (Vec::new(), Vec::new());
    let mut postingidxoffnum = 0;
    for i in 0..n {
        let st = &d.status[d.deltids[i].id];
        let off = st.idxoffnum;
        if off == postingidxoffnum {
            continue;
        }
        let t = item(page, off);
        if !is_posting(t) {
            if st.knowndeletable {
                deletable.push(off);
            }
            continue;
        }
        postingidxoffnum = off;
        let mut nestedi = i;
        let nitem = nposting(t);
        let mut gone = Vec::new();
        for p in 0..nitem {
            let ptid = posting_tid(t, p);
            let mut cmp = std::cmp::Ordering::Less;
            while nestedi < n {
                let tc = d.deltids[nestedi];
                let ts = &d.status[tc.id];
                if ts.idxoffnum != off {
                    break;
                }
                if ts.knowndeletable {
                    cmp = tc.tid.cmp(&ptid);
                    if cmp.is_ge() {
                        break;
                    }
                }
                nestedi += 1;
            }
            if cmp.is_eq() {
                gone.push(p as u16);
            }
        }
        if gone.len() == nitem {
            deletable.push(off);
        } else if !gone.is_empty() {
            let keep: Vec<Tid> = (0..nitem)
                .filter(|&p| !gone.contains(&(p as u16)))
                .map(|p| posting_tid(t, p))
                .collect();
            updatable.push((off, gone, keep));
        }
    }
    if deletable.is_empty() && updatable.is_empty() {
        return Ok(());
    }
    let np = super::vacuum::delitems(r, blk, page, &deletable, &updatable, Some(horizon))?;
    page.copy_from_slice(&np);
    Ok(())
}

/// `heap_index_delete_tuples`: mark the TIDs whose heap tuples (HOT
/// chains) are dead to everyone `knowndeletable` (bottom-up: visiting the
/// most promising heap blocks only, until enough space would be freed);
/// `d.deltids` keeps those up to the last deletable one. Returns the
/// snapshotConflictHorizon of the deletable ones.
fn index_delete_tuples(r: &Rel, heap: &HeapRef, iblk: u32, d: &mut DelOp) -> Result<TransactionId> {
    let c = r.c;
    let mut conflict: TransactionId = 0;
    // index_delete_sort: TIDs are unique
    d.deltids.sort_by_key(|t| t.tid);
    let mut nblocksfavorable = if d.bottomup {
        bottomup_sort_and_shrink(d)
    } else {
        0
    };
    let mut curtargetfreespace = d.bottomupfreespace;
    let (mut lastfreespace, mut actualfreespace) = (0, 0);
    let mut final_block = false;
    let mut nblocksaccessed = 0;
    let mut finalndeltids = 0;
    let mut cur: Option<(u32, Page)> = None;
    for i in 0..d.deltids.len() {
        let DelTid { tid, id } = d.deltids[i];
        if cur.as_ref().map(|c| c.0) != Some(tid.0) {
            if d.bottomup {
                if final_block || nblocksaccessed >= 1 && actualfreespace == lastfreespace {
                    break;
                }
                lastfreespace = actualfreespace;
                if nblocksfavorable > 0 {
                    nblocksfavorable -= 1;
                } else {
                    curtargetfreespace /= 2;
                }
            }
            let mut p = new_page();
            r.pool
                .get(&c.smgr, c.checksums(), heap.loc, Fork::Main, tid.0, &mut p)?;
            nblocksaccessed += 1;
            cur = Some((tid.0, p));
        }
        let p = &cur.as_ref().unwrap().1[..];
        let maxoff = if page::is_new(p) {
            0
        } else {
            page::max_offset(p)
        };
        check_htid(r, p, maxoff, tid, d.status[id].idxoffnum, iblk)?;
        let st = &mut d.status[id];
        if !st.knowndeletable {
            // heap_hot_search_buffer with SnapshotNonVacuumable
            let live = |t: &HeapTuple| {
                Ok(heap::satisfies_vacuum(t, c, heap.horizon)? != heap::VacStatus::Dead)
            };
            if crate::heapam::hot_search_page(c, heap.loc, p, tid, live)?.is_some() {
                continue;
            }
            st.knowndeletable = true;
            if d.bottomup {
                actualfreespace += st.freespace;
                if actualfreespace >= curtargetfreespace {
                    final_block = true;
                }
            }
        }
        // the horizon from the whole HOT chain
        let mut off = tid.1;
        let mut prior_xmax: Option<TransactionId> = None;
        for _ in 0..=maxoff {
            if off == 0 || off > maxoff {
                break;
            }
            let lp = page::item_id(p, off);
            if lp.flags == page::LP_REDIRECT {
                off = lp.off;
                continue;
            }
            let (s, l) = (lp.off as usize, lp.len as usize);
            if lp.flags != page::LP_NORMAL || s + l > BLCKSZ || l < heap::HEADER_LEN {
                break;
            }
            let t = HeapTuple::parse(p[s..s + l].to_vec(), (tid.0, off), lp.off)?;
            if prior_xmax.is_some_and(|x| x != t.xmin) {
                break;
            }
            crate::vacuumlazy::advance_horizon(c, &t, &mut conflict)?;
            if t.infomask2 & HEAP_HOT_UPDATED == 0 {
                break;
            }
            off = t.ctid.1;
            prior_xmax = Some(heap::update_xid(&t, c)?);
        }
        finalndeltids = i + 1;
    }
    d.deltids.truncate(finalndeltids);
    Ok(conflict)
}

/// `index_delete_check_htid`: an index entry's TID must point at a used,
/// non-heap-only line pointer.
fn check_htid(
    r: &Rel,
    p: &[u8],
    maxoff: u16,
    (blk, off): Tid,
    idxoff: u16,
    iblk: u32,
) -> Result<()> {
    let name = &r.ix.name;
    if off > maxoff {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "heap tid from index tuple (%u,%u) points past end of heap page line pointer array at offset %u of block %u in index \"%s\"",
            blk,
            off as u32,
            idxoff as u32,
            iblk,
            name
        ));
    }
    let lp = page::item_id(p, off);
    if lp.flags == page::LP_UNUSED {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "heap tid from index tuple (%u,%u) points to unused heap page item at offset %u of block %u in index \"%s\"",
            blk,
            off as u32,
            idxoff as u32,
            iblk,
            name
        ));
    }
    let (s, l) = (lp.off as usize, lp.len as usize);
    if lp.flags == page::LP_NORMAL
        && l >= heap::HEADER_LEN
        && s + l <= BLCKSZ
        && u16_at(p, s + 18) & HEAP_ONLY_TUPLE != 0
    {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "heap tid from index tuple (%u,%u) points to heap-only tuple at offset %u of block %u in index \"%s\"",
            blk,
            off as u32,
            idxoff as u32,
            iblk,
            name
        ));
    }
    Ok(())
}

/// `bottomup_sort_and_shrink`: keep the TIDs of the (at most six) heap
/// blocks with the most promising TIDs, best first; how many of those
/// blocks are near each other (`bottomup_nblocksfavorable`).
fn bottomup_sort_and_shrink(d: &mut DelOp) -> usize {
    // IndexDeleteCounts (ifirsttid, ntids, npromisingtids)
    let mut groups: Vec<(usize, usize, u32)> = Vec::new();
    let mut curblock = None;
    for (i, t) in d.deltids.iter().enumerate() {
        if curblock != Some(t.tid.0) {
            curblock = Some(t.tid.0);
            groups.push((i, 0, 0));
        }
        let g = groups.last_mut().unwrap();
        g.1 += 1;
        if d.status[t.id].promising {
            g.2 += 1;
        }
    }
    for g in &mut groups {
        g.2 = if g.2 <= 4 { 4 } else { g.2.next_power_of_two() };
    }
    groups.sort_by(|a, b| {
        (b.2.cmp(&a.2))
            .then(b.1.next_power_of_two().cmp(&a.1.next_power_of_two()))
            .then(a.0.cmp(&b.0))
    });
    groups.truncate(BOTTOMUP_MAX_NBLOCKS);
    let mut lastblock: i64 = -1;
    let mut nblocksfavorable = 0;
    for g in &groups {
        let block = d.deltids[g.0].tid.0 as i64;
        if lastblock != -1
            && (block < lastblock - BOTTOMUP_TOLERANCE_NBLOCKS
                || block > lastblock + BOTTOMUP_TOLERANCE_NBLOCKS)
        {
            break;
        }
        nblocksfavorable += 1;
        lastblock = block;
    }
    d.deltids = (groups.iter())
        .flat_map(|g| d.deltids[g.0..g.0 + g.1].iter().copied())
        .collect();
    nblocksfavorable
}
