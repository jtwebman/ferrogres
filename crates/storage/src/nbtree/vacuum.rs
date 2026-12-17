//! `btbulkdelete` / `btvacuumcleanup` (nbtree.c `btvacuumscan`,
//! `btvacuumpage`, `btreevacuumposting`; nbtpage.c `_bt_delitems_vacuum`,
//! `_bt_pagedel`, `_bt_mark_page_halfdead`, `_bt_unlink_halfdead_page`,
//! `_bt_lock_subtree_parent`, `_bt_pendingfsm_finalize`,
//! `_bt_vacuum_needs_cleanup`, `_bt_set_cleanup_info`): every leaf page in
//! physical order loses the entries (and posting list TIDs) of dead heap
//! rows, one `XLOG_BTREE_VACUUM` per changed page; emptied leaves (and
//! parents left with no other child) are unlinked, and deleted pages go
//! to the index's FSM once no snapshot can still reach them.
//!
//! Inserts run meanwhile: pages are locked as stock locks them (one leaf
//! at a time; deletion locks the leaf, then its parent, or the left
//! sibling, target and right sibling, then the metapage), and a split of
//! a page the scan already passed is caught by its cycle id
//! (`btpo_cycleid`, [`super::VacuumCycles`]) and gone back to.

use super::*;
use crate::Transaction;
use crate::xlog::Put;
use std::collections::HashSet;

const XLOG_BTREE_UNLINK_PAGE: u8 = 0x80;
const XLOG_BTREE_UNLINK_PAGE_META: u8 = 0x90;
const XLOG_BTREE_MARK_PAGE_HALFDEAD: u8 = 0xB0;
const XLOG_BTREE_VACUUM: u8 = 0xC0;
const XLOG_BTREE_DELETE: u8 = 0x70;
const XLOG_BTREE_META_CLEANUP: u8 = 0xE0;
const INVALID_BLOCK: u32 = u32::MAX;
/// `FirstNormalFullTransactionId`: a deleted page without a full xid.
const FIRST_NORMAL_FULL_XID: u64 = 3;

/// `IndexBulkDeleteResult`'s counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub num_pages: u32,
    pub num_index_tuples: f64,
    pub tuples_removed: f64,
    pub pages_newly_deleted: u32,
    pub pages_deleted: u32,
    pub pages_free: u32,
    /// `estimated_count` (a cleanup-only scan).
    pub estimated: bool,
}

/// `btbulkdelete`: drop the entries pointing at `dead`. `prior`: an
/// earlier pass's stats in this VACUUM (`tuples_removed` and
/// `pages_newly_deleted` add up).
pub fn bulk_delete(
    x: &Transaction,
    ix: &BtIndex,
    dead: &HashSet<Tid>,
    prior: Option<Stats>,
) -> Result<Stats> {
    let mut cb = |t: Tid| dead.contains(&t);
    vacuum_scan(x, ix, Some(&mut cb), prior.unwrap_or_default())
}

/// The heap TIDs of every leaf entry, as `validate_index`'s bulk delete
/// (index.c `validate_index_callback`, which keeps them all) collects
/// them: a VACUUM scan, so entries a concurrent split moves are not
/// missed.
pub fn all_heap_tids(x: &Transaction, ix: &BtIndex) -> Result<HashSet<Tid>> {
    let mut out = HashSet::new();
    let mut cb = |t: Tid| {
        out.insert(t);
        false
    };
    vacuum_scan(x, ix, Some(&mut cb), Stats::default())?;
    Ok(out)
}

/// `btvacuumcleanup`: `stats` from the bulk deletes, if any (else a
/// cleanup-only scan when `_bt_vacuum_needs_cleanup` says so: `None` when
/// skipped). Keeps the metapage's count of deleted pages not yet
/// recyclable; the tuple count is no more than the heap's when that is
/// exact (`!heap_estimated`).
pub fn cleanup(
    x: &Transaction,
    ix: &BtIndex,
    stats: Option<Stats>,
    num_heap_tuples: f64,
    heap_estimated: bool,
) -> Result<Option<Stats>> {
    let mut s = match stats {
        Some(s) => s,
        None => {
            if !needs_cleanup(x, ix)? {
                return Ok(None);
            }
            let mut s = vacuum_scan(x, ix, None, Stats::default())?;
            s.estimated = true;
            s
        }
    };
    set_cleanup_info(x, ix, s.pages_deleted - s.pages_free)?;
    if !heap_estimated && s.num_index_tuples > num_heap_tuples {
        s.num_index_tuples = num_heap_tuples;
    }
    Ok(Some(s))
}

fn rel<'a>(x: &'a Transaction, pool: &'a mut Pool, ix: &'a BtIndex) -> Rel<'a> {
    Rel {
        pool,
        c: x.cluster(),
        ix,
        xid: x.xid_if_any().unwrap_or(0),
        top_xid: x.top_xid_if_any().unwrap_or(0),
    }
}

/// `_bt_vacuum_needs_cleanup`.
fn needs_cleanup(x: &Transaction, ix: &BtIndex) -> Result<bool> {
    let c = x.cluster();
    let mut pool = c.buffers.share(&c.io);
    let r = rel(x, &mut pool, ix);
    let mp = r.read(BTREE_METAPAGE)?;
    let prev = u32_at(&mp[..], META + 24);
    let n = r.pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    Ok(prev > 0 && prev > n / 20)
}

/// `_bt_set_cleanup_info`.
fn set_cleanup_info(x: &Transaction, ix: &BtIndex, num_delpages: u32) -> Result<()> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let mut r = rel(x, &mut pool, ix);
    let mut mp = r.lock(BTREE_METAPAGE)?;
    read_meta(&mp[..], &ix.name)?;
    if u32_at(&mp[..], META + 24) == num_delpages {
        return Ok(());
    }
    mp[META + 24..META + 28].copy_from_slice(&num_delpages.to_le_bytes());
    mp[META + 32..META + 40].copy_from_slice(&(-1.0f64).to_le_bytes());
    r.write(BTREE_METAPAGE, &mp[..])?;
    let flags = crate::xlog::REGBUF_WILL_INIT | crate::xlog::REGBUF_STANDARD;
    let d = super::insert::xlmeta(&mp[..]);
    r.log(
        XLOG_BTREE_META_CLEANUP,
        Vec::new(),
        vec![(0, BTREE_METAPAGE, flags, d)],
    )
}

/// `BTPageIsRecyclable`: a deleted page no snapshot can still reach
/// (`GlobalVisCheckRemovableFullXid` with the horizon `oldest`).
pub(crate) fn recyclable(c: &Cluster, p: &[u8], oldest: crate::TransactionId) -> bool {
    if opaque_flags(p) & BTP_DELETED == 0 {
        return false;
    }
    let safexid = if opaque_flags(p) & BTP_HAS_FULLXID != 0 {
        u64::from_le_bytes(
            p[page::HEADER_SIZE..page::HEADER_SIZE + 8]
                .try_into()
                .unwrap(),
        )
    } else {
        FIRST_NORMAL_FULL_XID
    };
    removable(c, safexid, oldest)
}

/// `safexid` precedes the horizon `oldest` (a 32-bit xid in the epoch
/// of the next xid or the one before).
pub(crate) fn removable(c: &Cluster, safexid: u64, oldest: crate::TransactionId) -> bool {
    let next = c.next_full_xid();
    let horizon = next - (next as u32).wrapping_sub(oldest) as u64;
    safexid < horizon
}

/// What a scan keeps (`BTVacState`).
struct Vac<'d> {
    /// The bulk delete's callback: whether a heap TID goes.
    dead: Option<&'d mut dyn FnMut(Tid) -> bool>,
    /// This scan's cycle id.
    cycleid: u16,
    stats: Stats,
    /// Pages this scan deleted, with their safexids (`pendingpages`).
    pending: Vec<(u32, u64)>,
    oldest: crate::TransactionId,
}

/// `btvacuumscan`.
fn vacuum_scan(
    x: &Transaction,
    ix: &BtIndex,
    dead: Option<&mut dyn FnMut(Tid) -> bool>,
    prior: Stats,
) -> Result<Stats> {
    let c = x.cluster();
    let cycle = c.btree_vacuum.start(ix)?;
    let mut pool = c.buffers.write(&c.io);
    let mut v = Vac {
        dead,
        cycleid: cycle.id,
        stats: Stats {
            num_index_tuples: 0.0,
            pages_deleted: 0,
            pages_free: 0,
            ..prior
        },
        pending: Vec::new(),
        oldest: c.oldest_nonremovable(Some(ix.loc), Some(x)),
    };
    let mut blk = BTREE_METAPAGE + 1;
    let mut num_pages;
    loop {
        num_pages = pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
        if blk >= num_pages {
            break;
        }
        while blk < num_pages {
            vacuum_page(&mut rel(x, &mut pool, ix), &mut v, blk)?;
            // (every page let go)
            pool.log_touched()?;
            blk += 1;
        }
    }
    let mut r = rel(x, &mut pool, ix);
    v.stats.num_pages = num_pages;
    // _bt_pendingfsm_finalize
    let oldest = c.oldest_nonremovable(Some(ix.loc), Some(x));
    for &(target, safexid) in &v.pending {
        if !removable(c, safexid, oldest) {
            break;
        }
        record_free(&mut r, target)?;
        v.stats.pages_free += 1;
    }
    if v.stats.pages_free > 0 {
        crate::freespace::vacuum_range(r.pool, c, ix.loc, 0, u32::MAX)?;
    }
    Ok(v.stats)
}

/// `RecordFreeIndexPage`.
fn record_free(r: &mut Rel, blk: u32) -> Result<()> {
    crate::freespace::record(r.pool, r.c, r.ix.loc, blk, BLCKSZ - 1)
}

/// `btvacuumpage`: page `scanblk` (exclusively locked; stock's cleanup
/// lock), then the pages a split during this scan moved its entries to
/// that the scan already passed (`backtrack_to`). Every page is let go by
/// the end.
fn vacuum_page(r: &mut Rel, v: &mut Vac, scanblk: u32) -> Result<()> {
    let c = r.c;
    let ix = r.ix;
    let mut blk = scanblk;
    loop {
        let mut attempt_pagedel = false;
        let mut backtrack_to = P_NONE;
        let mut p = new_page();
        p.copy_from_slice(&r.pool.lock_page(&c.smgr, ix.loc, Fork::Main, blk)?[..]);
        let new = page::is_new(&p[..]);
        if !new {
            // _bt_checkpage
            read_page(r.pool, c, ix, blk)?;
        }
        let flags = if new { 0 } else { opaque_flags(&p[..]) };
        if blk != scanblk
            && (new
                || !is_leaf(&p[..])
                || flags & (BTP_HALF_DEAD | BTP_DELETED) != 0
                || cycleid_of(&p[..]) != v.cycleid)
        {
            // (a page in an inconsistent state stock only LOGs)
            return r.unlock(blk);
        }
        if new || recyclable(c, &p[..], v.oldest) {
            record_free(r, blk)?;
            v.stats.pages_deleted += 1;
            v.stats.pages_free += 1;
        } else if flags & BTP_DELETED != 0 {
            v.stats.pages_deleted += 1;
        } else if flags & BTP_HALF_DEAD != 0 {
            attempt_pagedel = true;
        } else if is_leaf(&p[..]) {
            if v.cycleid != 0
                && cycleid_of(&p[..]) == v.cycleid
                && flags & BTP_SPLIT_END == 0
                && !is_rightmost(&p[..])
                && opaque_next(&p[..]) < scanblk
            {
                backtrack_to = opaque_next(&p[..]);
            }
            // ponytail: a page of this cycle with nothing to delete keeps
            // its cycle id (stock clears it as a hint); a later VACUUM
            // with the same id only looks at it again.
            let (minoff, maxoff) = (first_data_key(&p[..]), page::max_offset(&p[..]));
            let mut live = 0usize;
            if let Some(dead) = v.dead.as_mut() {
                let mut deletable = Vec::new();
                let mut updatable: Vec<(u16, Vec<u16>, Vec<Tid>)> = Vec::new();
                for off in minoff..=maxoff {
                    let it = item(&p[..], off);
                    if !is_posting(it) {
                        if heap_tid(it).is_some_and(&mut **dead) {
                            deletable.push(off);
                            v.stats.tuples_removed += 1.0;
                        } else {
                            live += 1;
                        }
                        continue;
                    }
                    // btreevacuumposting
                    let n = nposting(it);
                    let mut gone: Vec<u16> = Vec::new();
                    let mut keep: Vec<Tid> = Vec::new();
                    for k in 0..n {
                        let t = posting_tid(it, k);
                        if dead(t) {
                            gone.push(k as u16);
                        } else {
                            keep.push(t);
                        }
                    }
                    v.stats.tuples_removed += gone.len() as f64;
                    live += keep.len();
                    if keep.is_empty() {
                        deletable.push(off);
                    } else if !gone.is_empty() {
                        updatable.push((off, gone, keep));
                    }
                }
                if !deletable.is_empty() || !updatable.is_empty() {
                    delitems(r, blk, &p[..], &deletable, &updatable, None)?;
                }
            } else {
                live = (minoff..=maxoff).count();
            }
            if minoff > page::max_offset(&r.read(blk)?[..]) {
                attempt_pagedel = blk == scanblk;
            } else {
                v.stats.num_index_tuples += live as f64;
            }
        }
        if attempt_pagedel {
            pagedel(r, v, blk)?;
        } else {
            r.unlock(blk)?;
        }
        if backtrack_to == P_NONE {
            return Ok(());
        }
        blk = backtrack_to;
    }
}

/// `_bt_delitems_vacuum`, as `btree_xlog_vacuum` replays it, or with
/// `delete`'s snapshotConflictHorizon `_bt_delitems_delete` (as
/// `btree_xlog_delete` does): the page as changed.
pub(super) fn delitems(
    r: &mut Rel,
    blk: u32,
    p: &[u8],
    deletable: &[u16],
    updatable: &[(u16, Vec<u16>, Vec<Tid>)],
    delete: Option<crate::TransactionId>,
) -> Result<Vec<u8>> {
    let mut np = p.to_vec();
    for (off, _, keep) in updatable {
        let t = form_posting(item(p, *off), keep);
        if !overwrite_item(&mut np[..], *off, &t) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "failed to update partially dead item in block %u of index \"%s\"", blk, &r.ix.name
            ));
        }
    }
    if !deletable.is_empty() {
        delete_items(&mut np[..], deletable);
    }
    let f = opaque_flags(&np[..]);
    set_flags(&mut np[..], f & !BTP_HAS_GARBAGE);
    if delete.is_none() {
        set_cycleid(&mut np[..], 0);
    }
    r.write(blk, &np[..])?;
    // xl_btree_vacuum {ndeleted, nupdated}; xl_btree_delete
    // {snapshotConflictHorizon, ndeleted, nupdated, isCatalogRel}
    let mut main = Vec::new();
    if let Some(h) = delete {
        main.u32(h);
    }
    main.u16(deletable.len() as u16).u16(updatable.len() as u16);
    if delete.is_some() {
        // ponytail: isCatalogRel false (RelationIsAccessibleInLogicalDecoding
        // needs wal_level logical)
        main.u8(0);
    }
    let mut d = Vec::new();
    for &o in deletable {
        d.u16(o);
    }
    for (o, _, _) in updatable {
        d.u16(*o);
    }
    for (_, gone, _) in updatable {
        d.u16(gone.len() as u16);
        for &g in gone {
            d.u16(g);
        }
    }
    let info = if delete.is_some() {
        XLOG_BTREE_DELETE
    } else {
        XLOG_BTREE_VACUUM
    };
    r.log(info, main, vec![(0, blk, crate::xlog::REGBUF_STANDARD, d)])?;
    Ok(np)
}

/// `_bt_leftsib_splitflag`.
fn leftsib_splitflag(r: &Rel, leftsib: u32, target: u32) -> Result<bool> {
    if leftsib == P_NONE {
        return Ok(false);
    }
    let p = r.read(leftsib)?;
    Ok(opaque_next(&p[..]) == target && opaque_flags(&p[..]) & BTP_INCOMPLETE_SPLIT != 0)
}

/// `_bt_pagedel`: delete the empty leaf `scanblk` (held for change; let
/// go by the end, like every page locked here) and the parents it was
/// the only child of, then its right sibling if that is empty too.
fn pagedel(r: &mut Rel, v: &mut Vac, scanblk: u32) -> Result<()> {
    let mut leafblk = scanblk;
    let mut stack: Option<Vec<(u32, u16)>> = None;
    loop {
        let p = r.read(leafblk)?;
        let flags = opaque_flags(&p[..]);
        // (a half-dead internal page or a deleted one: stock LOGs it)
        if !is_leaf(&p[..])
            || flags & BTP_DELETED != 0
            || is_rightmost(&p[..])
            || flags & BTP_ROOT != 0
            || first_data_key(&p[..]) <= page::max_offset(&p[..])
            || flags & BTP_INCOMPLETE_SPLIT != 0
        {
            return r.unlock(leafblk);
        }
        if flags & BTP_HALF_DEAD == 0 {
            let Some(stack) = stack.as_mut() else {
                // The path to the leaf, by its high key, searched with
                // the leaf let go (then locked again and looked at anew).
                let hikey = item(&p[..], P_HIKEY).to_vec();
                let leftsib = opaque_prev(&p[..]);
                r.unlock(leafblk)?;
                if leftsib_splitflag(r, leftsib, leafblk)? {
                    return Ok(());
                }
                let m = r.meta()?;
                let mut key = mkscankey(r.ix, &hikey, m.allequalimage)?;
                key.nextkey = false;
                key.backward = true;
                let Some((_, _, s)) = r.search(&key, false)? else {
                    return Ok(());
                };
                stack = Some(s);
                r.lock(leafblk)?;
                continue;
            };
            if !mark_page_halfdead(r, leafblk, stack)? {
                return r.unlock(leafblk);
            }
        }
        let mut rightsib_empty = false;
        while opaque_flags(&r.read(leafblk)?[..]) & BTP_HALF_DEAD != 0 {
            if !unlink_halfdead_page(r, v, leafblk, scanblk, &mut rightsib_empty)? {
                return r.unlock(leafblk);
            }
        }
        let rightsib = opaque_next(&r.read(leafblk)?[..]);
        r.unlock(leafblk)?;
        if !rightsib_empty {
            return Ok(());
        }
        r.lock(rightsib)?;
        leafblk = rightsib;
    }
}

/// `_bt_lock_subtree_parent`: the page (held for change) and offset of
/// the downlink to remove for deleting `child` (at depth `level + 1` of
/// `stack`), going up while a parent has `child` as its only downlink
/// (`topparent` and `topparentrightsib` follow). The leaf stays locked.
fn lock_subtree_parent(
    r: &mut Rel,
    child: u32,
    stack: &mut [(u32, u16)],
    level: usize,
    topparent: &mut u32,
    topparentrightsib: &mut u32,
) -> Result<Option<(u32, u16)>> {
    let (blk, start) = stack[level];
    // _bt_getstackbuf: locked, moved right if need be
    let Some((parent, poff, p)) = r.getstackbuf(blk, start, child, &stack[..level])? else {
        // (stock LOGs "failed to re-find parent key")
        return Ok(None);
    };
    stack[level] = (parent, poff);
    let maxoff = page::max_offset(&p[..]);
    if poff < maxoff {
        return Ok(Some((parent, poff)));
    }
    r.unlock(parent)?;
    if poff != first_data_key(&p[..]) || is_rightmost(&p[..]) || level == 0 {
        return Ok(None);
    }
    *topparent = parent;
    *topparentrightsib = opaque_next(&p[..]);
    if leftsib_splitflag(r, opaque_prev(&p[..]), parent)? {
        return Ok(None);
    }
    lock_subtree_parent(r, parent, stack, level - 1, topparent, topparentrightsib)
}

/// `_bt_mark_page_halfdead`: remove the downlink to the subtree that
/// holds the leaf (held for change, and kept) and mark the leaf
/// half-dead; the parent is locked after the leaf and let go.
fn mark_page_halfdead(r: &mut Rel, leafblk: u32, stack: &mut [(u32, u16)]) -> Result<bool> {
    let mut lp = r.read(leafblk)?;
    let leafrightsib = opaque_next(&lp[..]);
    // _bt_rightsib_halfdeadflag
    if opaque_flags(&r.read(leafrightsib)?[..]) & BTP_HALF_DEAD != 0 {
        return Ok(false);
    }
    let (mut topparent, mut topparentrightsib) = (leafblk, leafrightsib);
    let Some(level) = stack.len().checked_sub(1) else {
        return Ok(false);
    };
    let Some((pblk, poffset)) = lock_subtree_parent(
        r,
        leafblk,
        stack,
        level,
        &mut topparent,
        &mut topparentrightsib,
    )?
    else {
        return Ok(false);
    };
    let mut pp = r.read(pblk)?;
    if downlink(item(&pp[..], poffset + 1)) != topparentrightsib {
        r.unlock(pblk)?;
        return Ok(false);
    }
    // Inserts that would have gone to the leaf now go to its right
    // sibling: so do its SIREAD locks.
    crate::predicate::page_combine(r.c, &r.ix.loc, leafblk, leafrightsib);
    let at = page::item_id(&pp[..], poffset).off as usize;
    set_downlink(&mut pp[at..], topparentrightsib);
    delete_items(&mut pp[..], &[poffset + 1]);
    let f = opaque_flags(&lp[..]);
    set_flags(&mut lp[..], f | BTP_HALF_DEAD);
    let top = if topparent != leafblk {
        topparent
    } else {
        INVALID_BLOCK
    };
    if !overwrite_item(&mut lp[..], P_HIKEY, &top_parent_tuple(top)) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "could not overwrite high key in half-dead page"
        ));
    }
    let std = crate::xlog::REGBUF_STANDARD | r.unlogged(pblk);
    r.write(pblk, &pp[..])?;
    r.write(leafblk, &lp[..])?;
    // xl_btree_mark_page_halfdead {poffset, leafblk, leftblk, rightblk, topparent}
    let mut main = Vec::new();
    main.u16(poffset).u16(0).u32(leafblk);
    main.u32(opaque_prev(&lp[..])).u32(leafrightsib).u32(top);
    r.log(
        XLOG_BTREE_MARK_PAGE_HALFDEAD,
        main,
        vec![
            (0, leafblk, crate::xlog::REGBUF_WILL_INIT, Vec::new()),
            (1, pblk, std, Vec::new()),
        ],
    )?;
    r.unlock(pblk)?;
    Ok(true)
}

/// `_bt_unlink_halfdead_page`: unlink the top page of the half-dead
/// leaf's subtree from its siblings and mark it deleted. The leaf (held
/// for change) is let go first; then locked again before the others if
/// it isn't the target, and they are: the left sibling, the target, the
/// right sibling, the metapage. The leaf is held at the end (and let go
/// on `false`).
fn unlink_halfdead_page(
    r: &mut Rel,
    v: &mut Vac,
    leafblk: u32,
    scanblk: u32,
    rightsib_empty: &mut bool,
) -> Result<bool> {
    let corrupt = |what: &'static str, blk: u32, ix: &BtIndex| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "%s in block %u of index \"%s\"", what, blk, &ix.name
        )
    };
    let mut lp = r.read(leafblk)?;
    let top = tid_block(item(&lp[..], P_HIKEY));
    let (mut leafleftsib, mut leafrightsib) = (opaque_prev(&lp[..]), opaque_next(&lp[..]));
    r.unlock(leafblk)?;
    let (target, mut leftsib, targetlevel) = if top == INVALID_BLOCK {
        (leafblk, leafleftsib, 0)
    } else {
        let tp = r.read(top)?;
        (top, opaque_prev(&tp[..]), opaque_level(&tp[..]))
    };
    if target != leafblk {
        lp = r.lock(leafblk)?;
        (leafleftsib, leafrightsib) = (opaque_prev(&lp[..]), opaque_next(&lp[..]));
    }
    let mut lbuf = None;
    if leftsib != P_NONE {
        let mut l = r.lock(leftsib)?;
        while opaque_flags(&l[..]) & BTP_DELETED != 0 || opaque_next(&l[..]) != target {
            let valid = !(is_rightmost(&l[..])
                || opaque_flags(&l[..]) & BTP_DELETED != 0
                || leftsib == opaque_next(&l[..]));
            r.unlock(leftsib)?;
            leftsib = opaque_next(&l[..]);
            if !valid {
                // (stock LOGs "valid left sibling for deletion target
                // could not be located")
                return Ok(false);
            }
            l = r.lock(leftsib)?;
        }
        lbuf = Some(l);
    }
    let mut tp = r.lock(target)?;
    let tflags = opaque_flags(&tp[..]);
    if is_rightmost(&tp[..]) || tflags & (BTP_ROOT | BTP_DELETED) != 0 {
        return Err(corrupt(
            "target page changed status unexpectedly",
            target,
            r.ix,
        ));
    }
    if opaque_prev(&tp[..]) != leftsib {
        return Err(corrupt(
            "target page left link unexpectedly changed",
            target,
            r.ix,
        ));
    }
    let leaftopparent = if target == leafblk {
        if first_data_key(&tp[..]) <= page::max_offset(&tp[..])
            || !is_leaf(&tp[..])
            || tflags & BTP_HALF_DEAD == 0
        {
            return Err(corrupt(
                "target leaf page changed status unexpectedly",
                target,
                r.ix,
            ));
        }
        INVALID_BLOCK
    } else {
        if first_data_key(&tp[..]) != page::max_offset(&tp[..]) || is_leaf(&tp[..]) {
            return Err(corrupt(
                "target internal page changed status unexpectedly",
                target,
                r.ix,
            ));
        }
        match downlink(item(&tp[..], first_data_key(&tp[..]))) {
            b if b == leafblk => INVALID_BLOCK,
            b => b,
        }
    };
    let rightsib = opaque_next(&tp[..]);
    let mut rp = r.lock(rightsib)?;
    if opaque_prev(&rp[..]) != target {
        // (stock LOGs "right sibling's left-link doesn't match")
        if lbuf.is_some() {
            r.unlock(leftsib)?;
        }
        r.unlock(rightsib)?;
        if target != leafblk {
            r.unlock(target)?;
        }
        return Ok(false);
    }
    *rightsib_empty = first_data_key(&rp[..]) > page::max_offset(&rp[..]);
    let mut meta = None;
    if leftsib == P_NONE && is_rightmost(&rp[..]) {
        let mp = r.lock(BTREE_METAPAGE)?;
        let m = read_meta(&mp[..], &r.ix.name)?;
        if m.fastlevel <= targetlevel + 1 {
            meta = Some((mp, m));
        } else {
            r.unlock(BTREE_METAPAGE)?;
        }
    }
    let std = |r: &Rel, b: u32| crate::xlog::REGBUF_STANDARD | r.unlogged(b);
    let mut blocks = vec![(0, target, crate::xlog::REGBUF_WILL_INIT, Vec::new())];
    if let Some(mut l) = lbuf {
        set_next(&mut l[..], rightsib);
        blocks.push((1, leftsib, std(r, leftsib), Vec::new()));
        r.write(leftsib, &l[..])?;
    }
    set_prev(&mut rp[..], leftsib);
    blocks.push((2, rightsib, std(r, rightsib), Vec::new()));
    r.write(rightsib, &rp[..])?;
    if target != leafblk {
        let at = page::item_id(&lp[..], P_HIKEY).off as usize;
        set_tid_block(&mut lp[at..], leaftopparent);
        r.write(leafblk, &lp[..])?;
        blocks.push((3, leafblk, crate::xlog::REGBUF_WILL_INIT, Vec::new()));
    }
    // BTPageSetDeleted
    let safexid = r.c.next_full_xid();
    set_flags(
        &mut tp[..],
        tflags & !BTP_HALF_DEAD | BTP_DELETED | BTP_HAS_FULLXID,
    );
    set_lower(&mut tp[..], page::HEADER_SIZE + 8);
    set_upper(&mut tp[..], SPECIAL);
    tp[page::HEADER_SIZE..page::HEADER_SIZE + 8].copy_from_slice(&safexid.to_le_bytes());
    set_cycleid(&mut tp[..], 0);
    r.write(target, &tp[..])?;
    let mut info = XLOG_BTREE_UNLINK_PAGE;
    let has_meta = meta.is_some();
    if let Some((mut mp, mut m)) = meta {
        (m.fastroot, m.fastlevel) = (rightsib, targetlevel);
        write_meta(&mut mp[..], &m);
        r.write(BTREE_METAPAGE, &mp[..])?;
        let flags = crate::xlog::REGBUF_WILL_INIT | crate::xlog::REGBUF_STANDARD;
        blocks.push((4, BTREE_METAPAGE, flags, super::insert::xlmeta(&mp[..])));
        info = XLOG_BTREE_UNLINK_PAGE_META;
    }
    // xl_btree_unlink_page {leftsib, rightsib, level, safexid, leafleftsib,
    // leafrightsib, leaftopparent}
    let mut main = Vec::new();
    main.u32(leftsib).u32(rightsib).u32(targetlevel).u32(0);
    main.extend_from_slice(&safexid.to_le_bytes());
    main.u32(leafleftsib).u32(leafrightsib).u32(leaftopparent);
    r.log(info, main, blocks)?;
    if has_meta {
        r.unlock(BTREE_METAPAGE)?;
    }
    if leftsib != P_NONE {
        r.unlock(leftsib)?;
    }
    r.unlock(rightsib)?;
    if target != leafblk {
        r.unlock(target)?;
    }
    v.stats.pages_newly_deleted += 1;
    if target <= scanblk {
        v.stats.pages_deleted += 1;
    }
    v.pending.push((target, safexid));
    Ok(true)
}
