//! Removing hash index entries: VACUUM's `hashbulkdelete` and
//! `hashbucketcleanup` (hash.c), which also drops the tuples a split
//! copied away, `_hash_squeezebucket` and `_hash_freeovflpage`
//! (hashovfl.c), and `_hash_vacuum_one_page` (hashinsert.c).

use super::insert::pgaddmultitup;
use super::xlog::*;
use super::*;
use crate::Transaction;
use crate::heap::{self, HeapTuple, VacStatus};
use crate::xlog::{Put, REGBUF_NO_CHANGE, REGBUF_NO_IMAGE, REGBUF_STANDARD};
use std::collections::HashSet;

/// `IndexBulkDeleteResult`'s counts.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub tuples_removed: f64,
    pub num_index_tuples: f64,
}

fn offsets(offs: &[u16]) -> Vec<u8> {
    offs.iter().flat_map(|o| o.to_le_bytes()).collect()
}

/// The heap TIDs index entries may be removed for: dead line pointers and
/// tuples whose inserter aborted. Deleted tuples stay: with no record of
/// the oldest running snapshot, one might still see them.
// ponytail: aborted inserts only; real dead-tuple collection is VACUUM's
// heap pass (P2-9).
pub fn dead_heap_tids(c: &Cluster, rel: RelFileLocator) -> Result<HashSet<Tid>> {
    let nblocks = c.buffers.nblocks(&c.smgr, rel, Fork::Main)?;
    let mut out = HashSet::new();
    let mut p = new_page();
    for blk in 0..nblocks {
        c.buffers
            .share(&c.io)
            .get(&c.smgr, c.checksums(), rel, Fork::Main, blk, &mut p)?;
        if page::is_new(&p[..]) {
            continue;
        }
        for off in 1..=page::max_offset(&p[..]) {
            let lp = page::item_id(&p[..], off);
            let (s, l) = (lp.off as usize, lp.len as usize);
            if lp.flags == page::LP_DEAD {
                out.insert((blk, off));
                continue;
            }
            if lp.flags != page::LP_NORMAL || s + l > BLCKSZ || l < heap::HEADER_LEN {
                continue;
            }
            let t = HeapTuple::parse(p[s..s + l].to_vec(), (blk, off), lp.off)?;
            if heap::satisfies_vacuum(&t, c, 0)? == VacStatus::Dead {
                out.insert((blk, off));
            }
        }
    }
    Ok(out)
}

/// `hashbulkdelete` + `hashvacuumcleanup`: drop the entries of `dead`
/// heap rows and those splits left behind, squeezing the buckets.
pub fn bulk_delete(x: &Transaction, ix: &HashIndex, dead: &HashSet<Tid>) -> Result<Stats> {
    bulk_delete_by(x, ix, &|t| dead.contains(&t))
}

/// [`bulk_delete`] of the entries whose heap TID `dead` picks (index.c
/// `validate_index` passes one that picks none and keeps them all).
pub fn bulk_delete_by(
    x: &Transaction,
    ix: &HashIndex,
    dead: &dyn Fn(Tid) -> bool,
) -> Result<Stats> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let mut r = Rel {
        pool: &mut pool,
        c,
        loc: ix.loc,
        fork: Fork::Main,
        name: &ix.name,
        xid: x.xid_if_any().unwrap_or(0),
    };
    let (_, mut cm) = r.meta()?;
    let (orig_maxbucket, orig_ntuples) = (cm.maxbucket, cm.ntuples);
    let mut stats = Stats::default();
    let mut cur_bucket = 0;
    let mut cur_maxbucket = orig_maxbucket;
    let mut cb = |t: Tid| dead(t);
    let (mut mp, mut m) = loop {
        while cur_bucket <= cur_maxbucket {
            let blk = cm.bucket_to_blkno(cur_bucket);
            // out-wait the scans of the bucket
            let pin = r.pin(blk)?;
            let p = r.cleanup_lock(blk, LH_BUCKET_PAGE, &pin)?;
            let f = flag(&p[..]);
            let split_cleanup =
                f & LH_BUCKET_BEING_SPLIT == 0 && f & LH_BUCKET_NEEDS_SPLIT_CLEANUP != 0;
            // split since our copy of the metapage: its masks are needed
            // to tell which tuples the split moved
            if split_cleanup && prev(&p[..]) > cm.maxbucket {
                cm = r.meta()?.1;
            }
            bucketcleanup(
                &mut r,
                cur_bucket,
                blk,
                (cm.maxbucket, cm.highmask, cm.lowmask),
                Some(&mut stats),
                split_cleanup,
                Some(&mut cb),
            )?;
            drop(pin);
            cur_bucket += 1;
        }
        let (mp, m) = r.meta_lock()?;
        if cur_maxbucket != m.maxbucket {
            cur_maxbucket = m.maxbucket;
            cm = m;
            r.unlock(HASH_METAPAGE)?;
            continue;
        }
        break (mp, m);
    };
    if orig_maxbucket == m.maxbucket && orig_ntuples == m.ntuples {
        m.ntuples = stats.num_index_tuples;
    } else {
        m.ntuples = (m.ntuples - stats.tuples_removed).max(0.0);
        stats.num_index_tuples = m.ntuples;
    }
    r.put_meta(&mut mp, &m)?;
    r.log(
        XLOG_HASH_UPDATE_META_PAGE,
        m.ntuples.to_le_bytes().to_vec(),
        vec![(0, HASH_METAPAGE, REGBUF_STANDARD, vec![])],
    )?;
    r.unlock(HASH_METAPAGE)?;
    Ok(stats)
}

/// `hashbucketcleanup`: drop the tuples of bucket `cur_bucket` (primary
/// page `bucket_blk`) the callback names and, with `split_cleanup`, those
/// a split copied to another bucket; then squeeze the bucket if anything
/// went and no one else has it pinned. Called with the primary page
/// cleanup-locked (and pinned by the caller till the end), which it lets
/// go. The chain's pages are locked in turn, the next before the last
/// one goes, so a scan that started behind us never gets ahead.
pub(crate) fn bucketcleanup(
    r: &mut Rel,
    cur_bucket: u32,
    bucket_blk: u32,
    (maxbucket, highmask, lowmask): (u32, u32, u32),
    mut stats: Option<&mut Stats>,
    split_cleanup: bool,
    mut callback: Option<&mut dyn FnMut(Tid) -> bool>,
) -> Result<()> {
    let mut blk = bucket_blk;
    let mut bucket_dirty = false;
    let mut p = r.read(bucket_blk, LH_BUCKET_PAGE)?;
    loop {
        let mut deletable = Vec::new();
        for off in 1..=page::max_offset(&p[..]) {
            let t = item(&p[..], off);
            let mut kill = false;
            if callback.as_mut().is_some_and(|cb| cb(tuple_tid(t))) {
                kill = true;
                if let Some(s) = stats.as_mut() {
                    s.tuples_removed += 1.0;
                }
            } else if split_cleanup
                && hashkey2bucket(tuple_hash(t), maxbucket, highmask, lowmask) != cur_bucket
            {
                kill = true;
            }
            if kill {
                deletable.push(off);
            } else if let Some(s) = stats.as_mut() {
                s.num_index_tuples += 1.0;
            }
        }
        let nextblk = next(&p[..]);
        if !deletable.is_empty() {
            multi_delete(&mut p[..], &deletable);
            bucket_dirty = true;
            let mut clear_dead = false;
            if stats.as_ref().is_some_and(|s| s.tuples_removed > 0.0)
                && flag(&p[..]) & LH_PAGE_HAS_DEAD_TUPLES != 0
            {
                clear_flag(&mut p[..], LH_PAGE_HAS_DEAD_TUPLES);
                clear_dead = true;
            }
            r.put(blk, &p[..])?;
            let primary = blk == bucket_blk;
            let mut main = Vec::new();
            main.u8(clear_dead as u8).u8(primary as u8);
            let mut blocks = Vec::new();
            if !primary {
                let f = REGBUF_STANDARD | REGBUF_NO_IMAGE | REGBUF_NO_CHANGE;
                blocks.push((0, bucket_blk, f, vec![]));
            }
            blocks.push((1, blk, REGBUF_STANDARD, offsets(&deletable)));
            r.log(XLOG_HASH_DELETE, main, blocks)?;
        }
        if nextblk == INVALID_BLOCK {
            break;
        }
        let np = r.lock(nextblk, LH_OVERFLOW_PAGE)?;
        r.unlock(blk)?;
        (blk, p) = (nextblk, np);
    }
    if blk != bucket_blk {
        r.unlock(blk)?;
        r.lock(bucket_blk, LH_BUCKET_PAGE)?;
    }
    if split_cleanup {
        let mut p = r.read(bucket_blk, LH_BUCKET_PAGE)?;
        clear_flag(&mut p[..], LH_BUCKET_NEEDS_SPLIT_CLEANUP);
        r.put(bucket_blk, &p[..])?;
        r.log(
            XLOG_HASH_SPLIT_CLEANUP,
            vec![],
            vec![(0, bucket_blk, REGBUF_STANDARD, vec![])],
        )?;
    }
    // squeezing reorders the chain's tuples: not under a scan
    if bucket_dirty && r.cleanup_ok(bucket_blk, 1) {
        squeezebucket(r, cur_bucket, bucket_blk)
    } else {
        r.unlock(bucket_blk)
    }
}

/// `_hash_squeezebucket`: move tuples from the end of the bucket chain to
/// the free space nearer its start, freeing the overflow pages emptied.
/// Called with the primary page cleanup-locked, which it lets go. The
/// write page is locked all along (the next one before the last goes),
/// so inserts and scans that came after stay behind it; the read page
/// is past it.
fn squeezebucket(r: &mut Rel, bucket: u32, bucket_blk: u32) -> Result<()> {
    let _ = bucket;
    let mut wblk = bucket_blk;
    let mut wp = r.read(wblk, LH_BUCKET_PAGE)?;
    if next(&wp[..]) == INVALID_BLOCK {
        return r.unlock(wblk);
    }
    let mut rblk = INVALID_BLOCK;
    let mut rp = wp.clone();
    loop {
        let n = next(&rp[..]);
        if rblk != INVALID_BLOCK {
            r.unlock(rblk)?;
        }
        rblk = n;
        rp = r.lock(rblk, LH_OVERFLOW_PAGE)?;
        if next(&rp[..]) == INVALID_BLOCK {
            break;
        }
    }
    loop {
        let (itups, _) = 'readpage: loop {
            let mut deletable: Vec<u16> = Vec::new();
            let mut itups: Vec<Vec<u8>> = Vec::new();
            let mut all_tups_size = 0;
            for roff in 1..=page::max_offset(&rp[..]) {
                if item_dead(&rp[..], roff) {
                    continue;
                }
                let t = item(&rp[..], roff).to_vec();
                let itemsz = t.len().next_multiple_of(8);
                while free_space_multi(&wp[..], itups.len() + 1) < all_tups_size + itemsz {
                    let next_w = next(&wp[..]);
                    let next_wp = if next_w != rblk {
                        Some(r.lock(next_w, LH_OVERFLOW_PAGE)?)
                    } else {
                        None
                    };
                    let mut moved = false;
                    if !itups.is_empty() {
                        let offs = pgaddmultitup(r, &mut wp[..], &itups)?;
                        multi_delete(&mut rp[..], &deletable);
                        r.put(wblk, &wp[..])?;
                        r.put(rblk, &rp[..])?;
                        let prim = wblk == bucket_blk;
                        let mut main = Vec::new();
                        main.u16(itups.len() as u16).u8(prim as u8);
                        let mut blocks = Vec::new();
                        if !prim {
                            let f = REGBUF_STANDARD | REGBUF_NO_IMAGE | REGBUF_NO_CHANGE;
                            blocks.push((0, bucket_blk, f, vec![]));
                        }
                        let mut data = offsets(&offs);
                        for t in &itups {
                            data.extend_from_slice(t);
                        }
                        blocks.push((1, wblk, REGBUF_STANDARD, data));
                        blocks.push((2, rblk, REGBUF_STANDARD, offsets(&deletable)));
                        r.log(XLOG_HASH_MOVE_PAGE_CONTENTS, main, blocks)?;
                        moved = true;
                    }
                    r.unlock(wblk)?;
                    let Some(nwp) = next_wp else {
                        return r.unlock(rblk);
                    };
                    wblk = next_w;
                    wp = nwp;
                    itups.clear();
                    deletable.clear();
                    all_tups_size = 0;
                    if moved {
                        rp = r.read(rblk, LH_OVERFLOW_PAGE)?;
                        continue 'readpage;
                    }
                }
                deletable.push(roff);
                itups.push(t);
                all_tups_size += itemsz;
            }
            break (itups, deletable);
        };
        let prev_r = prev(&rp[..]);
        freeovflpage(r, bucket_blk, rblk, wblk, &itups)?;
        if prev_r == wblk {
            return r.unlock(wblk);
        }
        rblk = prev_r;
        rp = r.lock(rblk, LH_OVERFLOW_PAGE)?;
        wp = r.read(wblk, LH_BUCKET_PAGE | LH_OVERFLOW_PAGE)?;
    }
}

/// `_hash_freeovflpage`: unchain overflow page `ovflblk`, put `itups` on
/// the write page `wblk`, mark the page free in its bitmap; returns the
/// block that followed it. Called with `ovflblk` and `wblk` locked (the
/// bucket cleanup-locked before); lets go of all it locked and
/// `ovflblk`, keeps `wblk`. Locks: the chain's pages, a bitmap page,
/// the metapage.
fn freeovflpage(
    r: &mut Rel,
    bucket_blk: u32,
    ovflblk: u32,
    wblk: u32,
    itups: &[Vec<u8>],
) -> Result<u32> {
    let op = r.read(ovflblk, LH_OVERFLOW_PAGE)?;
    let (nextblk, prevblk) = (next(&op[..]), prev(&op[..]));
    let mut prevp = if prevblk != INVALID_BLOCK && prevblk != wblk {
        Some(r.lock(prevblk, LH_BUCKET_PAGE | LH_OVERFLOW_PAGE)?)
    } else {
        None
    };
    let mut nextp = if nextblk != INVALID_BLOCK {
        Some(r.lock(nextblk, LH_OVERFLOW_PAGE)?)
    } else {
        None
    };
    let (_, m) = r.meta()?;
    let ovflbitno = m.ovflblkno_to_bitno(ovflblk)?;
    let bitmappage = ovflbitno >> m.bmpg_shift();
    let bitmapbit = ovflbitno & m.bmpg_mask();
    if bitmappage >= m.nmaps {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "invalid overflow bit number %u", ovflbitno
        ));
    }
    let mapblk = m.mapp[bitmappage as usize];
    let mut mapp = r.lock(mapblk, LH_BITMAP_PAGE)?;
    let (mut mp, mut m) = r.meta_lock()?;
    let mut wp = r.read(wblk, LH_BUCKET_PAGE | LH_OVERFLOW_PAGE)?;
    let offs = pgaddmultitup(r, &mut wp[..], itups)?;
    let mut op = new_page();
    unused_page(&mut op[..]);
    let is_prev = prevblk == wblk;
    if is_prev {
        set_next(&mut wp[..], nextblk);
    }
    if let Some(p) = prevp.as_mut() {
        set_next(&mut p[..], nextblk);
    }
    if let Some(p) = nextp.as_mut() {
        set_prev(&mut p[..], prevblk);
    }
    set_bit(&mut mapp[..], bitmapbit, false);
    let update_metap = ovflbitno < m.firstfree;
    if update_metap {
        m.firstfree = ovflbitno;
    }
    let is_prim = wblk == bucket_blk;
    let mod_wbuf = !itups.is_empty() || is_prev;
    if mod_wbuf {
        r.put(wblk, &wp[..])?;
    }
    r.put_new(ovflblk, &op[..])?;
    if let Some(p) = &prevp {
        r.put(prevblk, &p[..])?;
    }
    if let Some(p) = &nextp {
        r.put(nextblk, &p[..])?;
    }
    r.put(mapblk, &mapp[..])?;
    if update_metap {
        r.put_meta(&mut mp, &m)?;
    }
    let mut main = Vec::new();
    main.u32(prevblk)
        .u32(nextblk)
        .u16(itups.len() as u16)
        .u8(is_prim as u8)
        .u8(is_prev as u8);
    let mut blocks = Vec::new();
    if !is_prim {
        let f = REGBUF_STANDARD | REGBUF_NO_IMAGE | REGBUF_NO_CHANGE;
        blocks.push((0, bucket_blk, f, vec![]));
    }
    if !itups.is_empty() {
        let mut data = offsets(&offs);
        for t in itups {
            data.extend_from_slice(t);
        }
        blocks.push((1, wblk, REGBUF_STANDARD, data));
    } else if is_prim || is_prev {
        let f = REGBUF_STANDARD | if is_prev { 0 } else { REGBUF_NO_CHANGE };
        blocks.push((1, wblk, f, vec![]));
    }
    blocks.push((2, ovflblk, REGBUF_STANDARD, vec![]));
    if prevp.is_some() {
        blocks.push((3, prevblk, REGBUF_STANDARD, vec![]));
    }
    if nextp.is_some() {
        blocks.push((4, nextblk, REGBUF_STANDARD, vec![]));
    }
    blocks.push((5, mapblk, REGBUF_STANDARD, bitmapbit.to_le_bytes().to_vec()));
    if update_metap {
        blocks.push((
            6,
            HASH_METAPAGE,
            REGBUF_STANDARD,
            m.firstfree.to_le_bytes().to_vec(),
        ));
    }
    r.log(XLOG_HASH_SQUEEZE_PAGE, main, blocks)?;
    if prevp.is_some() {
        r.unlock(prevblk)?;
    }
    r.unlock(ovflblk)?;
    if nextp.is_some() {
        r.unlock(nextblk)?;
    }
    r.unlock(mapblk)?;
    r.unlock(HASH_METAPAGE)?;
    Ok(nextblk)
}

/// `_hash_vacuum_one_page`: drop the LP_DEAD items of page `blk` (an
/// insert looking for room, with it locked and cleanup-OK).
pub(crate) fn vacuum_one_page(r: &mut Rel, blk: u32, p: &mut Page) -> Result<()> {
    let deletable: Vec<u16> = (1..=page::max_offset(&p[..]))
        .filter(|&o| item_dead(&p[..], o))
        .collect();
    if deletable.is_empty() {
        return Ok(());
    }
    let (mut mp, mut m) = r.meta_lock()?;
    multi_delete(&mut p[..], &deletable);
    clear_flag(&mut p[..], LH_PAGE_HAS_DEAD_TUPLES);
    m.ntuples -= deletable.len() as f64;
    r.put(blk, &p[..])?;
    r.put_meta(&mut mp, &m)?;
    // ponytail: snapshotConflictHorizon 0 (only hot standby reads it:
    // index_compute_xid_horizon_for_tuples), isCatalogRel false
    let mut main = Vec::new();
    main.u32(0).u16(deletable.len() as u16).u8(0).u8(0);
    main.extend(offsets(&deletable));
    r.log(
        XLOG_HASH_VACUUM_ONE_PAGE,
        main,
        vec![
            (0, blk, REGBUF_STANDARD, vec![]),
            (1, HASH_METAPAGE, REGBUF_STANDARD, vec![]),
        ],
    )?;
    r.unlock(HASH_METAPAGE)
}
