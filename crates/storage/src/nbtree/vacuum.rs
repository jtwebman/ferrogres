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
//! The writer holds the pool lock throughout, so there is no concurrent
//! split to backtrack for (`btpo_cycleid`) and the descent stack stays
//! valid.

use super::*;
use crate::Transaction;
use crate::xlog::Put;
use std::collections::HashSet;

const XLOG_BTREE_UNLINK_PAGE: u8 = 0x80;
const XLOG_BTREE_UNLINK_PAGE_META: u8 = 0x90;
const XLOG_BTREE_MARK_PAGE_HALFDEAD: u8 = 0xB0;
const XLOG_BTREE_VACUUM: u8 = 0xC0;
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
    vacuum_scan(x, ix, Some(dead), prior.unwrap_or_default())
}

/// The heap TIDs of every leaf entry, as `validate_index`'s bulk delete
/// (index.c `validate_index_callback`, which keeps them all) collects
/// them. Under the pool lock throughout, like [`bulk_delete`]: no split
/// moves entries past the scan.
pub fn all_heap_tids(x: &Transaction, ix: &BtIndex) -> Result<HashSet<Tid>> {
    let c = x.cluster();
    let _vac = c.btree_vacuum.exclusive(ix.loc);
    let mut pool = c.buffers.share();
    let mut out = HashSet::new();
    let n = pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    let mut p = new_page();
    for blk in BTREE_METAPAGE + 1..n {
        pool.get(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk, &mut p)?;
        if page::is_new(&p[..]) || ignore(&p[..]) || !is_leaf(&p[..]) {
            continue;
        }
        for off in first_data_key(&p[..])..=page::max_offset(&p[..]) {
            out.extend(heap_tids(item(&p[..], off)));
        }
    }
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
    }
}

/// `_bt_vacuum_needs_cleanup`.
fn needs_cleanup(x: &Transaction, ix: &BtIndex) -> Result<bool> {
    let c = x.cluster();
    let mut pool = c.buffers.share();
    let r = rel(x, &mut pool, ix);
    let (mp, _) = r.meta()?;
    let prev = u32_at(&mp[..], META + 24);
    let n = r.pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    Ok(prev > 0 && prev > n / 20)
}

/// `_bt_set_cleanup_info`.
fn set_cleanup_info(x: &Transaction, ix: &BtIndex, num_delpages: u32) -> Result<()> {
    let c = x.cluster();
    let _vac = c.btree_vacuum.exclusive(ix.loc);
    let mut pool = c.buffers.lock();
    let mut r = rel(x, &mut pool, ix);
    let (mut mp, _) = r.meta()?;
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
fn removable(c: &Cluster, safexid: u64, oldest: crate::TransactionId) -> bool {
    let next = c.next_full_xid();
    let horizon = next - (next as u32).wrapping_sub(oldest) as u64;
    safexid < horizon
}

/// What a scan keeps (`BTVacState`).
struct Vac<'d> {
    dead: Option<&'d HashSet<Tid>>,
    stats: Stats,
    /// Pages this scan deleted, with their safexids (`pendingpages`).
    pending: Vec<(u32, u64)>,
    oldest: crate::TransactionId,
}

/// `btvacuumscan`.
fn vacuum_scan(
    x: &Transaction,
    ix: &BtIndex,
    dead: Option<&HashSet<Tid>>,
    prior: Stats,
) -> Result<Stats> {
    let c = x.cluster();
    // (dropped after the pool: no insert meets a page held here)
    let _vac = c.btree_vacuum.exclusive(ix.loc);
    let mut pool = c.buffers.lock();
    let mut r = rel(x, &mut pool, ix);
    let mut v = Vac {
        dead,
        stats: Stats {
            num_index_tuples: 0.0,
            pages_deleted: 0,
            pages_free: 0,
            ..prior
        },
        pending: Vec::new(),
        oldest: c.oldest_nonremovable(Some(x)),
    };
    let mut blk = BTREE_METAPAGE + 1;
    let mut num_pages;
    loop {
        num_pages = r.pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
        if blk >= num_pages {
            break;
        }
        while blk < num_pages {
            vacuum_page(&mut r, &mut v, blk)?;
            blk += 1;
        }
    }
    v.stats.num_pages = num_pages;
    // _bt_pendingfsm_finalize
    let oldest = c.oldest_nonremovable(Some(x));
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

/// `btvacuumpage`.
fn vacuum_page(r: &mut Rel, v: &mut Vac, blk: u32) -> Result<()> {
    let c = r.c;
    let ix = r.ix;
    let mut raw = new_page();
    r.pool
        .get(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk, &mut raw)?;
    if page::is_new(&raw[..]) || recyclable(c, &raw[..], v.oldest) {
        record_free(r, blk)?;
        v.stats.pages_deleted += 1;
        v.stats.pages_free += 1;
        return Ok(());
    }
    let p = r.read(blk)?;
    let flags = opaque_flags(&p[..]);
    if flags & BTP_DELETED != 0 {
        v.stats.pages_deleted += 1;
        return Ok(());
    }
    if flags & BTP_HALF_DEAD != 0 {
        return pagedel(r, v, blk);
    }
    if !is_leaf(&p[..]) {
        return Ok(());
    }
    let (minoff, maxoff) = (first_data_key(&p[..]), page::max_offset(&p[..]));
    let mut live = 0usize;
    if let Some(dead) = v.dead {
        let mut deletable = Vec::new();
        let mut updatable: Vec<(u16, Vec<u16>, Vec<Tid>)> = Vec::new();
        for off in minoff..=maxoff {
            let it = item(&p[..], off);
            if !is_posting(it) {
                if heap_tid(it).is_some_and(|t| dead.contains(&t)) {
                    deletable.push(off);
                    v.stats.tuples_removed += 1.0;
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
            v.stats.tuples_removed += gone.len() as f64;
            live += keep.len();
            if keep.is_empty() {
                deletable.push(off);
            } else if !gone.is_empty() {
                updatable.push((off, gone, keep));
            }
        }
        if !deletable.is_empty() || !updatable.is_empty() {
            delitems_vacuum(r, blk, &p[..], &deletable, &updatable)?;
        }
    } else {
        live = (minoff..=maxoff).count();
    }
    if minoff > page::max_offset(&r.read(blk)?[..]) {
        pagedel(r, v, blk)?;
    } else {
        v.stats.num_index_tuples += live as f64;
    }
    Ok(())
}

/// `_bt_delitems_vacuum`, as `btree_xlog_vacuum` replays it.
fn delitems_vacuum(
    r: &mut Rel,
    blk: u32,
    p: &[u8],
    deletable: &[u16],
    updatable: &[(u16, Vec<u16>, Vec<Tid>)],
) -> Result<()> {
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
    set_cycleid(&mut np[..], 0);
    r.write(blk, &np[..])?;
    let mut main = Vec::new();
    main.u16(deletable.len() as u16).u16(updatable.len() as u16);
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
    r.log(
        XLOG_BTREE_VACUUM,
        main,
        vec![(0, blk, crate::xlog::REGBUF_STANDARD, d)],
    )
}

/// `_bt_leftsib_splitflag`.
fn leftsib_splitflag(r: &Rel, leftsib: u32, target: u32) -> Result<bool> {
    if leftsib == P_NONE {
        return Ok(false);
    }
    let p = r.read(leftsib)?;
    Ok(opaque_next(&p[..]) == target && opaque_flags(&p[..]) & BTP_INCOMPLETE_SPLIT != 0)
}

/// `_bt_pagedel`: delete the empty leaf `blk` (and the parents it was
/// the only child of), then its right sibling if that is empty too.
fn pagedel(r: &mut Rel, v: &mut Vac, scanblk: u32) -> Result<()> {
    let mut leafblk = scanblk;
    let mut stack: Option<Vec<(u32, u16)>> = None;
    loop {
        let p = r.read(leafblk)?;
        let flags = opaque_flags(&p[..]);
        if !is_leaf(&p[..]) || flags & BTP_DELETED != 0 {
            return Ok(());
        }
        if is_rightmost(&p[..])
            || flags & BTP_ROOT != 0
            || first_data_key(&p[..]) <= page::max_offset(&p[..])
            || flags & BTP_INCOMPLETE_SPLIT != 0
        {
            return Ok(());
        }
        if flags & BTP_HALF_DEAD == 0 {
            let Some(stack) = stack.as_mut() else {
                // The path to the leaf, by its high key.
                if leftsib_splitflag(r, opaque_prev(&p[..]), leafblk)? {
                    return Ok(());
                }
                let (_, m) = r.meta()?;
                let mut key = mkscankey(r.ix, item(&p[..], P_HIKEY), m.allequalimage)?;
                key.nextkey = false;
                key.backward = true;
                let Some((_, _, s)) = r.search(&key, false)? else {
                    return Ok(());
                };
                stack = Some(s);
                continue;
            };
            if !mark_page_halfdead(r, leafblk, stack)? {
                return Ok(());
            }
        }
        let mut rightsib_empty = false;
        while opaque_flags(&r.read(leafblk)?[..]) & BTP_HALF_DEAD != 0 {
            if !unlink_halfdead_page(r, v, leafblk, scanblk, &mut rightsib_empty)? {
                return Ok(());
            }
        }
        let rightsib = opaque_next(&r.read(leafblk)?[..]);
        if !rightsib_empty {
            return Ok(());
        }
        leafblk = rightsib;
    }
}

/// `_bt_getstackbuf`: the parent of `child` at `stack[level]` (moved
/// right if need be) and the offset of its downlink; the entry is updated.
/// A split of these pages a crash left is finished first.
fn getstackbuf(
    r: &mut Rel,
    stack: &mut [(u32, u16)],
    level: usize,
    child: u32,
) -> Result<Option<(u32, u16)>> {
    let (mut blk, mut start) = stack[level];
    loop {
        let p = r.read(blk)?;
        if opaque_flags(&p[..]) & BTP_INCOMPLETE_SPLIT != 0 {
            r.lock(blk)?;
            r.finish_split(blk, &stack[..level])?;
            continue;
        }
        if !ignore(&p[..]) {
            let (minoff, maxoff) = (first_data_key(&p[..]), page::max_offset(&p[..]));
            let start = start.clamp(minoff, maxoff.max(minoff));
            let found = (start..=maxoff)
                .chain(minoff..start)
                .find(|&off| downlink(item(&p[..], off)) == child);
            if let Some(off) = found {
                stack[level] = (blk, off);
                return Ok(Some((blk, off)));
            }
        }
        if is_rightmost(&p[..]) {
            return Ok(None);
        }
        blk = opaque_next(&p[..]);
        start = P_HIKEY;
    }
}

/// `_bt_lock_subtree_parent`: the page and offset of the downlink to
/// remove for deleting `child` (at depth `level + 1` of `stack`), going up
/// while a parent has `child` as its only downlink (`topparent` and
/// `topparentrightsib` follow).
fn lock_subtree_parent(
    r: &mut Rel,
    child: u32,
    stack: &mut [(u32, u16)],
    level: usize,
    topparent: &mut u32,
    topparentrightsib: &mut u32,
) -> Result<Option<(u32, u16)>> {
    let Some((parent, poff)) = getstackbuf(r, stack, level, child)? else {
        return Ok(None);
    };
    let p = r.read(parent)?;
    let maxoff = page::max_offset(&p[..]);
    if poff < maxoff {
        return Ok(Some((parent, poff)));
    }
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
/// holds the leaf and mark the leaf half-dead.
fn mark_page_halfdead(r: &mut Rel, leafblk: u32, stack: &mut [(u32, u16)]) -> Result<bool> {
    let mut lp = r.read(leafblk)?;
    let leafrightsib = opaque_next(&lp[..]);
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
    Ok(true)
}

/// `_bt_unlink_halfdead_page`: unlink the top page of the half-dead
/// leaf's subtree from its siblings and mark it deleted.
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
    let (leafleftsib, leafrightsib) = (opaque_prev(&lp[..]), opaque_next(&lp[..]));
    let (target, mut leftsib, targetlevel) = if top == INVALID_BLOCK {
        (leafblk, leafleftsib, 0)
    } else {
        let tp = r.read(top)?;
        (top, opaque_prev(&tp[..]), opaque_level(&tp[..]))
    };
    let mut lbuf = None;
    if leftsib != P_NONE {
        let mut l = r.read(leftsib)?;
        while opaque_flags(&l[..]) & BTP_DELETED != 0 || opaque_next(&l[..]) != target {
            if is_rightmost(&l[..])
                || opaque_flags(&l[..]) & BTP_DELETED != 0
                || leftsib == opaque_next(&l[..])
            {
                return Ok(false);
            }
            leftsib = opaque_next(&l[..]);
            l = r.read(leftsib)?;
        }
        lbuf = Some(l);
    }
    let mut tp = r.read(target)?;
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
    let mut rp = r.read(rightsib)?;
    if opaque_prev(&rp[..]) != target {
        return Ok(false);
    }
    *rightsib_empty = first_data_key(&rp[..]) > page::max_offset(&rp[..]);
    let mut meta = None;
    if leftsib == P_NONE && is_rightmost(&rp[..]) {
        let (mp, m) = r.meta()?;
        if m.fastlevel <= targetlevel + 1 {
            meta = Some((mp, m));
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
    v.stats.pages_newly_deleted += 1;
    if target <= scanblk {
        v.stats.pages_deleted += 1;
    }
    v.pending.push((target, safexid));
    Ok(true)
}
