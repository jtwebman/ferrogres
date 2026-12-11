//! Making and growing a hash index: `_hash_init` (hashpage.c), the build
//! (hash.c `hashbuild`, hashsort.c's bucket-order sort), `_hash_doinsert`
//! (hashinsert.c), overflow pages (hashovfl.c `_hash_addovflpage`) and
//! bucket splits (hashpage.c `_hash_expandtable`, `_hash_alloc_buckets`,
//! `_hash_splitbucket`), each change logged with stock's hash record.

use super::xlog::*;
use super::*;
use crate::Transaction;
use crate::xlog::{Put, REGBUF_FORCE_IMAGE, REGBUF_STANDARD, REGBUF_WILL_INIT};

/// `HASH_MAX_BITMAPS`.
const MAX_BITMAPS: u32 = HASH_MAX_BITMAPS as u32;
const ALL_SET: u32 = u32::MAX;

fn out_of_overflow_pages(name: &str) -> errors::PgError {
    error!(
        sqlstate::PROGRAM_LIMIT_EXCEEDED,
        "out of overflow pages in hash index \"%s\"", name
    )
}

/// `_hash_init`: the metapage, the first buckets and the first bitmap page
/// of an empty fork for `num_tuples` rows; returns the number of buckets.
pub(crate) fn init(r: &mut Rel, num_tuples: f64, procid: Oid, fillfactor: usize) -> Result<u32> {
    // a new relfilenode (REINDEX) starts as an empty index: built over
    let fresh = r.nblocks()? == 0
        || r.meta()
            .is_ok_and(|(_, m)| m.ntuples == 0.0 && m.maxbucket == 1);
    if !fresh {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "cannot initialize non-empty hash index \"%s\"", r.name
        ));
    }
    // item_width: MAXALIGN(sizeof(IndexTupleData)) + MAXALIGN(uint32) + ItemIdData
    let ffactor = (BLCKSZ * fillfactor / 100 / (8 + 8 + 4)).max(10) as u16;
    let mut mp = r.newbuf(HASH_METAPAGE)?;
    init_metapage(&mut mp[..], num_tuples, procid, ffactor, false);
    r.put(HASH_METAPAGE, &mp[..])?;
    let mut main = num_tuples.to_le_bytes().to_vec();
    main.u32(procid).u16(ffactor);
    r.log(
        XLOG_HASH_INIT_META_PAGE,
        main,
        vec![(0, HASH_METAPAGE, REGBUF_WILL_INIT | REGBUF_STANDARD, vec![])],
    )?;
    let mut m = Meta::read(&mp[..]);
    let num_buckets = m.maxbucket + 1;
    for i in 0..num_buckets {
        let blk = m.bucket_to_blkno(i);
        let mut p = r.newbuf(blk)?;
        initbuf(&mut p[..], m.maxbucket, i, LH_BUCKET_PAGE, false);
        r.put(blk, &p[..])?;
        r.log_newpage(blk)?;
        r.unlock(blk)?;
    }
    let bm = num_buckets + 1;
    let mut p = r.newbuf(bm)?;
    init_bitmap(&mut p[..], m.bmsize, false);
    r.put(bm, &p[..])?;
    if m.nmaps >= MAX_BITMAPS {
        return Err(out_of_overflow_pages(r.name));
    }
    m.mapp[m.nmaps as usize] = bm;
    m.nmaps += 1;
    r.put_meta(&mut mp, &m)?;
    let mut main = Vec::new();
    main.u16(m.bmsize);
    r.log(
        XLOG_HASH_INIT_BITMAP_PAGE,
        main,
        vec![
            (0, bm, REGBUF_WILL_INIT, vec![]),
            (1, HASH_METAPAGE, REGBUF_STANDARD, vec![]),
        ],
    )?;
    Ok(num_buckets)
}

fn rel<'a>(pool: &'a mut Pool, c: &'a Cluster, ix: &'a HashIndex, fork: Fork, xid: u32) -> Rel<'a> {
    Rel {
        pool,
        c,
        loc: ix.loc,
        fork,
        name: &ix.name,
        xid,
    }
}

/// `hashbuildempty` (or a TRUNCATEd index's new file): `_hash_init` for
/// no rows in `fork`.
pub fn build_empty(x: &Transaction, ix: &HashIndex, fork: Fork) -> Result<()> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let mut r = rel(&mut pool, c, ix, fork, x.xid_if_any().unwrap_or(0));
    init(&mut r, 0.0, ix.procid, ix.fillfactor).map(drop)
}

/// `hashbuild`: an index for `est_tuples` estimated rows (the heap's
/// `estimate_rel_size`), filled with `rows` (hash code, heap TID) in heap
/// order; sorted by bucket first when it starts with at least
/// `sort_threshold` buckets (`maintenance_work_mem` or the buffer count
/// in pages). Returns the number of index tuples.
pub fn build(
    x: &Transaction,
    ix: &HashIndex,
    mut rows: Vec<(u32, Tid)>,
    est_tuples: f64,
    sort_threshold: u64,
) -> Result<f64> {
    let c = x.cluster();
    let xid = x.xid_if_any().unwrap_or(0);
    let num_buckets = {
        let mut pool = c.buffers.write(&c.io);
        let mut r = rel(&mut pool, c, ix, Fork::Main, xid);
        init(&mut r, est_tuples, ix.procid, ix.fillfactor)?
    };
    let sorted = num_buckets as u64 >= sort_threshold;
    if sorted {
        // _h_spoolinit's masks, comparetup_index_hash's order
        let high = (num_buckets + 1).next_power_of_two() - 1;
        let key = |h: u32| hashkey2bucket(h, num_buckets - 1, high, high >> 1);
        rows.sort_by_key(|a| (key(a.0), a.0, a.1));
    }
    let n = rows.len() as f64;
    for (hash, tid) in rows {
        let mut pool = c.buffers.write(&c.io);
        let mut r = rel(&mut pool, c, ix, Fork::Main, xid);
        doinsert(&mut r, &form_tuple(hash, tid), sorted, None)?;
    }
    Ok(n)
}

/// `hashinsert`: index heap row `tid` under hash code `hash`.
pub fn insert(x: &Transaction, ix: &HashIndex, hash: u32, tid: Tid) -> Result<()> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    let mut r = rel(&mut pool, c, ix, Fork::Main, x.xid_if_any().unwrap_or(0));
    doinsert(&mut r, &form_tuple(hash, tid), false, Some(x))
}

/// `_hash_pgaddtup`: put `itup` on `p` in hash order (at the end if
/// `append`); its offset.
fn pgaddtup(r: &Rel, p: &mut [u8], itup: &[u8], append: bool) -> Result<u16> {
    let off = if append {
        page::max_offset(p) + 1
    } else {
        binsearch(p, tuple_hash(itup))
    };
    if !add_item(p, itup, off) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "failed to add index item to \"%s\"", r.name
        ));
    }
    Ok(off)
}

/// `_hash_pgaddmultitup`: the offsets the tuples went to.
pub(crate) fn pgaddmultitup(r: &Rel, p: &mut [u8], itups: &[Vec<u8>]) -> Result<Vec<u16>> {
    itups.iter().map(|t| pgaddtup(r, p, t, false)).collect()
}

/// `_hash_doinsert`: the primary bucket page locked (and pinned until
/// the end), then the chain's pages one at a time (none locked while
/// waiting for the next), the metapage last; `ssi`'s conflict check on
/// the bucket once it is locked.
pub(crate) fn doinsert(
    r: &mut Rel,
    itup: &[u8],
    sorted: bool,
    ssi: Option<&Transaction>,
) -> Result<()> {
    let hashkey = tuple_hash(itup);
    let (_, bucket_blk, bucket_pin, mut p, _) = r.bucket_page(hashkey, true)?;
    if let Some(x) = ssi {
        crate::predicate::check_conflict_in(x, &r.loc, None, Some(bucket_blk))?;
    }
    let mut blk = bucket_blk;
    // ponytail: a bucket stock left half split isn't finished first
    // (_hash_finish_split); the insert still goes to the right bucket.
    while free_space(&p[..]) < TUPLE_SIZE {
        if flag(&p[..]) & LH_PAGE_HAS_DEAD_TUPLES != 0
            && r.cleanup_ok(blk, (blk == bucket_blk) as u32)
        {
            super::vacuum::vacuum_one_page(r, blk, &mut p)?;
            if free_space(&p[..]) >= TUPLE_SIZE {
                break;
            }
        }
        let nextblk = next(&p[..]);
        r.unlock(blk)?;
        if nextblk != INVALID_BLOCK {
            blk = nextblk;
            p = r.lock(blk, LH_OVERFLOW_PAGE)?;
        } else {
            (blk, p) = addovflpage(r, blk)?;
        }
    }
    let (mut mp, mut m) = r.meta_lock()?;
    let off = pgaddtup(r, &mut p[..], itup, sorted)?;
    r.put(blk, &p[..])?;
    m.ntuples += 1.0;
    let do_expand = m.ntuples > m.ffactor as f64 * (m.maxbucket as f64 + 1.0);
    r.put_meta(&mut mp, &m)?;
    r.log(
        XLOG_HASH_INSERT,
        off.to_le_bytes().to_vec(),
        vec![
            (0, blk, REGBUF_STANDARD, itup.to_vec()),
            (1, HASH_METAPAGE, REGBUF_STANDARD, vec![]),
        ],
    )?;
    r.unlock(HASH_METAPAGE)?;
    r.unlock(blk)?;
    drop(bucket_pin);
    if do_expand {
        expandtable(r)?;
    }
    Ok(())
}

/// `_hash_firstfreebit`.
fn firstfreebit(map: u32) -> u32 {
    (!map).trailing_zeros()
}

/// `_hash_addovflpage`: a new overflow page chained after the last page
/// of the bucket chain that `blk` (not locked) is on; its block and
/// (empty) page, locked. Locks: the chain's last page, then a bitmap
/// page, then the metapage (let go while a bitmap page is locked).
pub(crate) fn addovflpage(r: &mut Rel, mut blk: u32) -> Result<(u32, Page)> {
    let mut p = r.lock(blk, LH_BUCKET_PAGE | LH_OVERFLOW_PAGE)?;
    while next(&p[..]) != INVALID_BLOCK {
        let n = next(&p[..]);
        r.unlock(blk)?;
        blk = n;
        p = r.lock(blk, LH_OVERFLOW_PAGE)?;
    }
    let (mut mp, mut m) = r.meta_lock()?;
    let orig_firstfree = m.firstfree;
    let shift = m.bmpg_shift();
    let mut i = orig_firstfree >> shift;
    let mut bit = orig_firstfree & m.bmpg_mask();
    let mut j = (bit / 32) as usize;
    bit &= !31;
    let mut splitnum;
    let mut found = None;
    let mut last_bit;
    'pages: loop {
        splitnum = m.ovflpoint as usize;
        let max_ovflpg = m.spares[splitnum].wrapping_sub(1);
        let last_page = max_ovflpg >> shift;
        last_bit = max_ovflpg & m.bmpg_mask();
        if i > last_page {
            break;
        }
        let mapblk = m.mapp[i as usize];
        let last_inpage = if i == last_page {
            last_bit
        } else {
            m.bmpg_mask()
        };
        // not the metapage while reading a bitmap page
        r.unlock(HASH_METAPAGE)?;
        let mappage = r.lock(mapblk, LH_BITMAP_PAGE)?;
        while bit <= last_inpage {
            let w = bitmap_word(&mappage[..], j);
            if w != ALL_SET {
                (mp, m) = r.meta_lock()?;
                bit += firstfreebit(w);
                let bmbit = bit;
                bit += i << shift;
                found = Some((mapblk, mappage, bmbit));
                break 'pages;
            }
            j += 1;
            bit += 32;
        }
        r.unlock(mapblk)?;
        i += 1;
        j = 0;
        bit = 0;
        (mp, m) = r.meta_lock()?;
    }
    let mut newmap = None;
    let ovflblk = if found.is_some() {
        m.bitno_to_blkno(bit)
    } else {
        if last_bit == m.bmpg_mask() {
            let b = m.spares[splitnum];
            if m.nmaps >= MAX_BITMAPS {
                return Err(out_of_overflow_pages(r.name));
            }
            let nb = m.bitno_to_blkno(b);
            newmap = Some((nb, r.newbuf(nb)?));
        }
        bit = m.spares[splitnum] + newmap.is_some() as u32;
        m.bitno_to_blkno(bit)
    };
    // _hash_getinitbuf (a recycled page) or _hash_getnewbuf
    let mut op = r.newbuf(ovflblk)?;
    let mut blocks = Vec::new();
    let mut map_block = None;
    let mut map_unlock = None;
    let bmpage_found = found.is_some();
    if let Some((mapblk, mut mappage, bmbit)) = found {
        map_unlock = Some(mapblk);
        set_bit(&mut mappage[..], bmbit, true);
        r.put(mapblk, &mappage[..])?;
        map_block = Some((2, mapblk, REGBUF_STANDARD, bmbit.to_le_bytes().to_vec()));
    } else {
        m.spares[splitnum] += 1;
        if let Some((nb, mut np)) = newmap.take() {
            init_bitmap(&mut np[..], m.bmsize, false);
            r.put(nb, &np[..])?;
            m.mapp[m.nmaps as usize] = nb;
            m.nmaps += 1;
            m.spares[splitnum] += 1;
            newmap = Some((nb, np));
        }
    }
    if m.firstfree == orig_firstfree {
        m.firstfree = bit + 1;
    }
    set_opaque(
        &mut op[..],
        blk,
        INVALID_BLOCK,
        bucket(&p[..]),
        LH_OVERFLOW_PAGE,
    );
    r.put(ovflblk, &op[..])?;
    set_next(&mut p[..], ovflblk);
    r.put(blk, &p[..])?;
    r.put_meta(&mut mp, &m)?;
    let mut main = Vec::new();
    main.u16(m.bmsize).u8(bmpage_found as u8);
    blocks.push((
        0,
        ovflblk,
        REGBUF_WILL_INIT,
        bucket(&p[..]).to_le_bytes().to_vec(),
    ));
    blocks.push((1, blk, REGBUF_STANDARD, vec![]));
    blocks.extend(map_block);
    if let Some((nb, _)) = newmap {
        blocks.push((3, nb, REGBUF_WILL_INIT, vec![]));
    }
    blocks.push((
        4,
        HASH_METAPAGE,
        REGBUF_STANDARD,
        m.firstfree.to_le_bytes().to_vec(),
    ));
    r.log(XLOG_HASH_ADD_OVFL_PAGE, main, blocks)?;
    r.unlock(blk)?;
    if let Some(mapblk) = map_unlock {
        r.unlock(mapblk)?;
    }
    r.unlock(HASH_METAPAGE)?;
    if let Some((nb, _)) = newmap {
        r.unlock(nb)?;
    }
    Ok((ovflblk, op))
}

/// `_hash_expandtable`: split one bucket if the fill factor says so.
/// The metapage first, then a cleanup lock on the old bucket taken only
/// if free (a scan or insert there: no split this time), then the new
/// bucket's page, which no one can be using.
fn expandtable(r: &mut Rel) -> Result<()> {
    loop {
        let (mut mp, mut m) = r.meta_lock()?;
        if m.ntuples <= m.ffactor as f64 * (m.maxbucket as f64 + 1.0) || m.maxbucket >= 0x7FFFFFFE {
            return r.unlock(HASH_METAPAGE);
        }
        let new_bucket = m.maxbucket + 1;
        let old_bucket = new_bucket & m.lowmask;
        let start_oblk = m.bucket_to_blkno(old_bucket);
        // _hash_getbuf_with_condlock_cleanup
        let opin = r.pin(start_oblk)?;
        let Some(mut op) = r.try_lock(start_oblk, LH_BUCKET_PAGE)? else {
            return r.unlock(HASH_METAPAGE);
        };
        if !r.cleanup_ok(start_oblk, 1) || flag(&op[..]) & LH_BUCKET_BEING_SPLIT != 0 {
            // ponytail: no _hash_finish_split of a split a crash left
            // half done; the index stops growing from that bucket (scans
            // and inserts stay right)
            r.unlock(start_oblk)?;
            return r.unlock(HASH_METAPAGE);
        }
        let masks = (m.maxbucket, m.highmask, m.lowmask);
        if flag(&op[..]) & LH_BUCKET_NEEDS_SPLIT_CLEANUP != 0 {
            r.unlock(HASH_METAPAGE)?;
            super::vacuum::bucketcleanup(r, old_bucket, start_oblk, masks, None, true, None)?;
            drop(opin);
            continue;
        }
        let start_nblk = m.bucket_to_blkno(new_bucket);
        let spare_ndx = spareindex(new_bucket + 1);
        if spare_ndx > m.ovflpoint {
            let to_add = get_totalbuckets(spare_ndx) - new_bucket;
            if !alloc_buckets(r, start_nblk, to_add)? {
                r.unlock(start_oblk)?;
                return r.unlock(HASH_METAPAGE);
            }
        }
        let mut np = r.newbuf(start_nblk)?;
        let npin = r.pin(start_nblk)?;
        if !r.cleanup_ok(start_nblk, 1) {
            r.unlock(start_oblk)?;
            r.unlock(start_nblk)?;
            return r.unlock(HASH_METAPAGE);
        }
        m.maxbucket = new_bucket;
        let mut meta_data = Vec::new();
        let mut flags = 0u8;
        if new_bucket > m.highmask {
            m.lowmask = m.highmask;
            m.highmask = new_bucket | m.lowmask;
            flags |= XLH_SPLIT_META_UPDATE_MASKS;
            meta_data.u32(m.lowmask).u32(m.highmask);
        }
        if spare_ndx > m.ovflpoint {
            m.spares[spare_ndx as usize] = m.spares[m.ovflpoint as usize];
            m.ovflpoint = spare_ndx;
            flags |= XLH_SPLIT_META_UPDATE_SPLITPOINT;
            meta_data
                .u32(m.ovflpoint)
                .u32(m.spares[m.ovflpoint as usize]);
        }
        r.put_meta(&mut mp, &m)?;
        let masks = (m.maxbucket, m.highmask, m.lowmask);
        let oflag = flag(&op[..]) | LH_BUCKET_BEING_SPLIT;
        set_flag(&mut op[..], oflag);
        set_prev(&mut op[..], m.maxbucket);
        r.put(start_oblk, &op[..])?;
        let nflag = LH_BUCKET_PAGE | LH_BUCKET_BEING_POPULATED;
        set_opaque(&mut np[..], m.maxbucket, INVALID_BLOCK, new_bucket, nflag);
        r.put(start_nblk, &np[..])?;
        let mut main = Vec::new();
        main.u32(m.maxbucket).u16(oflag).u16(nflag).u8(flags);
        r.log(
            XLOG_HASH_SPLIT_ALLOCATE_PAGE,
            main,
            vec![
                (0, start_oblk, REGBUF_STANDARD, vec![]),
                (1, start_nblk, REGBUF_WILL_INIT, vec![]),
                (2, HASH_METAPAGE, REGBUF_STANDARD, meta_data),
            ],
        )?;
        r.unlock(HASH_METAPAGE)?;
        splitbucket(r, old_bucket, new_bucket, start_oblk, start_nblk, masks)?;
        drop((opin, npin));
        return Ok(());
    }
}

/// `_hash_alloc_buckets`: extend the file to the end of a new split
/// point's bucket pages (the last one a valid, unused page); `false` if
/// block numbers would overflow.
fn alloc_buckets(r: &mut Rel, first: u32, n: u32) -> Result<bool> {
    let last = first.wrapping_add(n).wrapping_sub(1);
    if last < first || last == INVALID_BLOCK {
        return Ok(false);
    }
    let mut p = new_page();
    unused_page(&mut p[..]);
    if r.nblocks()? > last {
        (r.pool).lock_page(&r.c.smgr, r.loc, r.fork, last)?;
        r.put(last, &p[..])?;
    } else {
        r.extend_to(last, &p[..])?;
    }
    r.log_newpage(last)?;
    r.unlock(last)?;
    Ok(true)
}

/// `log_split_page`: the image of a page tuples were copied to.
fn log_split_page(r: &mut Rel, blk: u32) -> Result<()> {
    r.log(
        XLOG_HASH_SPLIT_PAGE,
        vec![],
        vec![(0, blk, REGBUF_FORCE_IMAGE | REGBUF_STANDARD, vec![])],
    )
}

/// `_hash_splitbucket`: copy the tuples of bucket `obucket` that now map
/// to `nbucket` there (marked moved by split), finish the split and clean
/// the old bucket if no one else has it pinned. Called with both primary
/// pages locked and pinned (pins the caller keeps till the end, so no
/// cleanup runs in either meanwhile). The old bucket's pages are read
/// one by one (inserts there go on: they only add tuples that stay);
/// the new bucket's current page stays locked until full.
fn splitbucket(
    r: &mut Rel,
    obucket: u32,
    nbucket: u32,
    bucket_oblk: u32,
    bucket_nblk: u32,
    (maxbucket, highmask, lowmask): (u32, u32, u32),
) -> Result<()> {
    // the old bucket's SIREAD locks cover the new one
    crate::predicate::page_split(r.c, &r.loc, bucket_oblk, bucket_nblk);
    let mut op = r.read(bucket_oblk, LH_BUCKET_PAGE)?;
    r.unlock(bucket_oblk)?;
    let mut nblk = bucket_nblk;
    let mut np = r.read(nblk, LH_BUCKET_PAGE)?;
    let mut itups: Vec<Vec<u8>> = Vec::new();
    let mut all_tups_size = 0;
    loop {
        for off in 1..=page::max_offset(&op[..]) {
            if item_dead(&op[..], off) {
                continue;
            }
            let t = item(&op[..], off);
            if hashkey2bucket(tuple_hash(t), maxbucket, highmask, lowmask) != nbucket {
                continue;
            }
            let mut nt = t.to_vec();
            let info = u16_at(&nt, 6) | INDEX_MOVED_BY_SPLIT_MASK;
            nt[6..8].copy_from_slice(&info.to_le_bytes());
            let itemsz = nt.len().next_multiple_of(8);
            if free_space_multi(&np[..], itups.len() + 1) < all_tups_size + itemsz {
                pgaddmultitup(r, &mut np[..], &itups)?;
                r.put(nblk, &np[..])?;
                log_split_page(r, nblk)?;
                r.unlock(nblk)?;
                itups.clear();
                all_tups_size = 0;
                (nblk, np) = addovflpage(r, nblk)?;
            }
            itups.push(nt);
            all_tups_size += itemsz;
        }
        let oblk = next(&op[..]);
        if oblk == INVALID_BLOCK {
            pgaddmultitup(r, &mut np[..], &itups)?;
            r.put(nblk, &np[..])?;
            log_split_page(r, nblk)?;
            r.unlock(nblk)?;
            break;
        }
        op = r.read(oblk, LH_OVERFLOW_PAGE)?;
    }
    // the lower-numbered bucket first
    let mut op = r.lock(bucket_oblk, LH_BUCKET_PAGE)?;
    let mut np = r.lock(bucket_nblk, LH_BUCKET_PAGE)?;
    let oflag = flag(&op[..]) & !LH_BUCKET_BEING_SPLIT | LH_BUCKET_NEEDS_SPLIT_CLEANUP;
    let nflag = flag(&np[..]) & !LH_BUCKET_BEING_POPULATED;
    set_flag(&mut op[..], oflag);
    set_flag(&mut np[..], nflag);
    r.put(bucket_oblk, &op[..])?;
    r.put(bucket_nblk, &np[..])?;
    let mut main = Vec::new();
    main.u16(oflag).u16(nflag);
    r.log(
        XLOG_HASH_SPLIT_COMPLETE,
        main,
        vec![
            (0, bucket_oblk, REGBUF_STANDARD, vec![]),
            (1, bucket_nblk, REGBUF_STANDARD, vec![]),
        ],
    )?;
    r.unlock(bucket_nblk)?;
    if !r.cleanup_ok(bucket_oblk, 1) {
        return r.unlock(bucket_oblk);
    }
    super::vacuum::bucketcleanup(
        r,
        obucket,
        bucket_oblk,
        (maxbucket, highmask, lowmask),
        None,
        true,
        None,
    )
}
