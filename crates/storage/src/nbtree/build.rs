//! Building an index from a heap (src/backend/access/nbtree/nbtsort.c,
//! the heap side of src/backend/access/heap/heapam_handler.c
//! `heapam_index_build_range_scan`).
//!
//! The caller scans with [`heap_scan`], computes each tuple's index values
//! (expressions, partial index predicate), and hands them to [`build`],
//! which sorts them and writes the pages bottom up, the way stock does, so
//! the same rows give the same file.

use super::insert::{Dedup, check_third_page};
use super::*;
use crate::heap::{self, HEAP_HOT_UPDATED, HEAP_ONLY_TUPLE, HeapTuple, VacStatus};
use crate::{Transaction, TransactionId};
use errors::PgError;

/// One heap tuple's index entry.
#[derive(Clone, Debug)]
pub struct BuildTuple {
    pub tid: Tid,
    pub values: Vec<Option<Datum>>,
    /// Not dead to anyone yet (dead ones are indexed but not unique-checked).
    pub alive: bool,
}

/// What the heap scan of an index build found.
#[derive(Clone, Copy, Debug, Default)]
pub struct ScanStats {
    /// `reltuples` for the heap.
    pub heap_tuples: f64,
    /// A HOT chain had versions an index on new columns can't tell apart
    /// (`ii_BrokenHotChain`: stock then sets `indcheckxmin`).
    pub broken_hot_chain: bool,
}

/// The heap tuples an index build indexes, with the TID index entries
/// point at (a HOT chain's root) and whether they're alive. With `snap`
/// (a concurrent build, `validate_index`) only the rows it sees, else
/// those not dead to everyone (SnapshotAny + HeapTupleSatisfiesVacuum).
pub fn heap_scan(
    x: &Transaction,
    rel: RelFileLocator,
    relname: &str,
    snap: Option<&crate::Snapshot>,
    mut each: impl FnMut(Tid, &HeapTuple, bool) -> Result<()>,
) -> Result<ScanStats> {
    let c = x.cluster();
    let oldest: TransactionId = c.removable_horizon(rel, x.top_xid_if_any().unwrap_or(0));
    let nblocks = c.buffers.nblocks(&c.smgr, rel, Fork::Main)?;
    let mut stats = ScanStats::default();
    let mut p = new_page();
    for blk in 0..nblocks {
        let mut pool = c.buffers.write(&c.io);
        if snap.is_none() {
            // HeapTupleSatisfiesVacuum's SetHintBits on each tuple
            crate::vacuumlazy::set_hints(&mut pool, c, rel, blk)?;
        }
        pool.get(&c.smgr, c.checksums(), rel, Fork::Main, blk, &mut p)?;
        drop(pool);
        if page::is_new(&p[..]) {
            continue;
        }
        let roots = heap::root_offsets(&p[..]);
        for off in 1..=page::max_offset(&p[..]) {
            let lp = page::item_id(&p[..], off);
            let (s, l) = (lp.off as usize, lp.len as usize);
            if lp.flags != page::LP_NORMAL || s + l > BLCKSZ || l < heap::HEADER_LEN {
                continue;
            }
            let mut t = HeapTuple::parse(p[s..s + l].to_vec(), (blk, off), lp.off)?;
            t.rel = Some(rel);
            let hot = t.infomask2 & HEAP_HOT_UPDATED != 0;
            if let Some(snap) = snap {
                if !heap::satisfies_mvcc(&t, snap, x)? {
                    continue;
                }
                stats.heap_tuples += 1.0;
                each((blk, heap_root(&t, &roots, off, blk, relname)?), &t, true)?;
                continue;
            }
            let (index_it, alive) = match heap::satisfies_vacuum(&t, c, oldest)? {
                VacStatus::Dead => (false, false),
                VacStatus::Live => {
                    stats.heap_tuples += 1.0;
                    (true, true)
                }
                VacStatus::RecentlyDead if hot => {
                    stats.broken_hot_chain = true;
                    (false, false)
                }
                VacStatus::RecentlyDead => (true, false),
                VacStatus::InsertInProgress => {
                    // Stock waits for (or warns about) other inserters.
                    if x.is_current(t.xmin) {
                        stats.heap_tuples += 1.0;
                    }
                    (true, true)
                }
                VacStatus::DeleteInProgress => {
                    if !x.is_current(t.xmax) {
                        stats.heap_tuples += 1.0;
                        (true, false)
                    } else if hot {
                        stats.broken_hot_chain = true;
                        (false, false)
                    } else {
                        (true, false)
                    }
                }
            };
            if !index_it {
                continue;
            }
            let root = heap_root(&t, &roots, off, blk, relname)?;
            each((blk, root), &t, alive)?;
        }
    }
    Ok(stats)
}

/// The TID an index entry points at: a HOT chain's root.
fn heap_root(t: &HeapTuple, roots: &[u16], off: u16, blk: u32, relname: &str) -> Result<u16> {
    if t.infomask2 & HEAP_ONLY_TUPLE == 0 {
        return Ok(off);
    }
    match roots[off as usize - 1] {
        0 => Err(error!(
            sqlstate::DATA_CORRUPTED,
            "failed to find parent tuple for heap-only tuple at (%u,%u) in table \"%s\"",
            blk,
            off as u32,
            relname
        )),
        r => Ok(r),
    }
}

/// `BTPageState`: the page being filled on one level.
struct Level {
    page: Page,
    blkno: u32,
    lowkey: Option<Vec<u8>>,
    lastoff: u16,
    lastextra: usize,
    full: usize,
}

struct Writer<'a> {
    ix: &'a BtIndex,
    pages: Vec<Option<Page>>,
    alloced: u32,
    levels: Vec<Level>,
}

/// `btbuild` + `_bt_load`: sort `tuples` and write the index (into an
/// empty relation, or one holding just a metapage); returns the number
/// of index tuples. `dup` makes the error for a duplicate key of a unique
/// index (`Key %s is duplicated.`).
pub fn build(
    c: &Cluster,
    ix: &BtIndex,
    allequalimage: bool,
    mut tuples: Vec<BuildTuple>,
    dup: &dyn Fn(&[Option<Datum>]) -> PgError,
) -> Result<f64> {
    let mut err = None;
    let keycmp = |a: &BuildTuple, b: &BuildTuple, err: &mut Option<PgError>| -> i32 {
        for (i, k) in ix.keys.iter().enumerate() {
            match sort_cmp(k, a.values[i].as_ref(), b.values[i].as_ref()) {
                Ok(0) => {}
                Ok(r) => return r,
                Err(e) => {
                    err.get_or_insert(e);
                    return 0;
                }
            }
        }
        0
    };
    tuples.sort_by(|a, b| match keycmp(a, b, &mut err) {
        0 => a.tid.cmp(&b.tid),
        r => r.cmp(&0),
    });
    if let Some(e) = err {
        return Err(e);
    }
    if ix.unique {
        let mut prev: Option<&BuildTuple> = None;
        for t in tuples.iter().filter(|t| t.alive) {
            if let Some(p) = prev {
                let mut e = None;
                let equal = keycmp(p, t, &mut e) == 0;
                if let Some(e) = e {
                    return Err(e);
                }
                let hasnull = t.values[..ix.nkeyatts()].iter().any(Option::is_none);
                if equal && (ix.nulls_not_distinct || !hasnull) {
                    // comparetup_index_btree reports its first tuple: the earlier
                    return Err(dup(&p.values));
                }
            }
            prev = Some(t);
        }
    }
    let mut w = Writer {
        ix,
        pages: vec![None],
        alloced: 1,
        levels: Vec::new(),
    };
    let deduplicate = allequalimage && !ix.unique && ix.deduplicate;
    let n = tuples.len();
    if deduplicate {
        let mut d = Dedup::new(maxalign_down(BLCKSZ * 10 / 100) - ITEMID);
        for (i, t) in tuples.into_iter().enumerate() {
            let itup = ix.form(&t.values, t.tid)?;
            if i == 0 {
                w.start();
                d.start_pending(&itup);
            } else if keep_natts_fast(ix, &d.base, &itup)? > ix.nkeyatts() && d.save_htid(&itup) {
            } else {
                w.dedup_finish_pending(&mut d)?;
                d.start_pending(&itup);
            }
        }
        if n > 0 {
            w.dedup_finish_pending(&mut d)?;
        }
    } else {
        for (i, t) in tuples.into_iter().enumerate() {
            let itup = ix.form(&t.values, t.tid)?;
            if i == 0 {
                w.start();
            }
            w.buildadd(0, &itup, 0)?;
        }
    }
    let pages = w.uppershutdown(allequalimage)?;
    // (a new file no one else reads or writes yet)
    let mut pool = c.buffers.write(&c.io);
    let have = pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    for (blk, p) in pages.iter().enumerate() {
        let p = p.as_ref().expect("every block written");
        if (blk as u32) < have {
            pool.page(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk as u32)?
                .copy_from_slice(&p[..]);
        } else {
            pool.extend(&c.smgr, ix.loc, Fork::Main, |d| d.copy_from_slice(&p[..]))?;
        }
    }
    Ok(n as f64)
}

impl Writer<'_> {
    /// The first level's page, at the first tuple.
    fn start(&mut self) {
        let l = self.pagestate(0);
        self.levels.push(l);
    }

    /// `_bt_blnewpage`.
    fn blnewpage(level: u32) -> Page {
        let mut p = new_page();
        pageinit(&mut p[..]);
        set_level(&mut p[..], level);
        set_flags(&mut p[..], if level > 0 { 0 } else { BTP_LEAF });
        let lower = page::HEADER_SIZE + ITEMID; // P_HIKEY's line pointer
        p[12..14].copy_from_slice(&(lower as u16).to_le_bytes());
        p
    }

    /// `_bt_pagestate`.
    fn pagestate(&mut self, level: u32) -> Level {
        let blkno = self.alloced;
        self.alloced += 1;
        self.pages.push(None);
        Level {
            page: Self::blnewpage(level),
            blkno,
            lowkey: None,
            lastoff: P_HIKEY,
            lastextra: 0,
            full: if level > 0 {
                BLCKSZ * (100 - BTREE_NONLEAF_FILLFACTOR) / 100
            } else {
                BLCKSZ * (100 - self.ix.fillfactor) / 100
            },
        }
    }

    /// `_bt_sortaddtup`.
    fn sortaddtup(
        p: &mut [u8],
        size: usize,
        t: &[u8],
        off: u16,
        newfirstdataitem: bool,
    ) -> Result<()> {
        let ok = if newfirstdataitem {
            let mut tt = t[..ITUP_HDR].to_vec();
            set_t_info(&mut tt, ITUP_HDR as u16);
            set_natts(&mut tt, 0, false);
            add_item(p, &tt, ITUP_HDR, off)
        } else {
            add_item(p, t, size, off)
        };
        if !ok {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "failed to add item to the index page"
            ));
        }
        Ok(())
    }

    /// `_bt_buildadd`.
    fn buildadd(&mut self, lvl: usize, itup: &[u8], truncextra: usize) -> Result<()> {
        let isleaf = lvl == 0;
        let ix = self.ix;
        let st = &mut self.levels[lvl];
        let mut last_off = st.lastoff;
        let last_truncextra = st.lastextra;
        st.lastextra = truncextra;
        let pgspc = free_space(&st.page[..]);
        let itupsz = maxalign(tuple_size(itup));
        if itupsz > MAX_ITEM_SIZE {
            check_third_page(ix, isleaf, itup)?;
        }
        if pgspc < itupsz + if isleaf { TID_ALIGNED } else { 0 }
            || (pgspc + last_truncextra < st.full && last_off > P_FIRSTKEY)
        {
            let level = lvl as u32;
            let mut npage = Self::blnewpage(level);
            let nblkno = self.alloced;
            self.alloced += 1;
            self.pages.push(None);
            let st = &mut self.levels[lvl];
            let mut opage = std::mem::replace(&mut st.page, npage.clone());
            let oblkno = st.blkno;
            let ii = page::item_id(&opage[..], last_off);
            let mut oitup = item(&opage[..], last_off).to_vec();
            Self::sortaddtup(&mut npage[..], ii.len as usize, &oitup, P_FIRSTKEY, !isleaf)?;
            // The last item becomes the high key: move its line pointer.
            let at = |n: u16| page::HEADER_SIZE + (n as usize - 1) * ITEMID;
            let (hi, lo) = (at(P_HIKEY), at(last_off));
            opage.copy_within(lo..lo + ITEMID, hi);
            opage[lo..lo + ITEMID].fill(0);
            let lower = u16_at(&opage[..], 12) - ITEMID as u16;
            opage[12..14].copy_from_slice(&lower.to_le_bytes());
            if isleaf {
                let lastleft = item(&opage[..], last_off - 1).to_vec();
                let truncated = truncate(ix, &lastleft, &oitup)?;
                if !overwrite_item(&mut opage[..], P_HIKEY, &truncated) {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "failed to add high key to the index page"
                    ));
                }
                oitup = item(&opage[..], P_HIKEY).to_vec();
            }
            if self.levels.len() == lvl + 1 {
                let l = self.pagestate(level + 1);
                self.levels.push(l);
            }
            let mut lowkey = self.levels[lvl].lowkey.take().expect("low key");
            set_downlink(&mut lowkey, oblkno);
            self.buildadd(lvl + 1, &lowkey, 0)?;
            let st = &mut self.levels[lvl];
            st.lowkey = Some(oitup);
            set_next(&mut opage[..], nblkno);
            set_prev(&mut npage[..], oblkno);
            set_next(&mut npage[..], P_NONE);
            st.page = npage;
            st.blkno = nblkno;
            self.pages[oblkno as usize] = Some(opage);
            last_off = P_FIRSTKEY;
        }
        let st = &mut self.levels[lvl];
        if last_off == P_HIKEY {
            let mut lk = vec![0u8; ITUP_HDR];
            set_t_info(&mut lk, ITUP_HDR as u16);
            set_natts(&mut lk, 0, false);
            st.lowkey = Some(lk);
        }
        last_off += 1;
        Self::sortaddtup(
            &mut st.page[..],
            itupsz,
            itup,
            last_off,
            !isleaf && last_off == P_FIRSTKEY,
        )?;
        st.lastoff = last_off;
        Ok(())
    }

    /// `_bt_sort_dedup_finish_pending`.
    fn dedup_finish_pending(&mut self, d: &mut Dedup) -> Result<()> {
        if d.nitems == 1 {
            let base = std::mem::take(&mut d.base);
            self.buildadd(0, &base, 0)?;
        } else {
            let posting = form_posting(&d.base, &d.htids);
            let truncextra = tuple_size(&posting) - posting_offset(&posting);
            self.buildadd(0, &posting, truncextra)?;
        }
        d.nmaxitems = 0;
        d.htids.clear();
        d.nitems = 0;
        d.phystupsize = 0;
        Ok(())
    }

    /// `_bt_slideleft`: a rightmost page has no high key.
    fn slideleft(p: &mut [u8]) {
        let maxoff = page::max_offset(p) as usize;
        let at = |n: usize| page::HEADER_SIZE + (n - 1) * ITEMID;
        p.copy_within(at(2)..at(maxoff + 1), at(1));
        let lower = u16_at(p, 12) - ITEMID as u16;
        p[12..14].copy_from_slice(&lower.to_le_bytes());
    }

    /// `_bt_uppershutdown`: finish each level's last page, link it into
    /// its parent, and write the metapage.
    fn uppershutdown(mut self, allequalimage: bool) -> Result<Vec<Option<Page>>> {
        let (mut rootblk, mut rootlevel) = (P_NONE, 0);
        let mut lvl = 0;
        while lvl < self.levels.len() {
            let blkno = self.levels[lvl].blkno;
            if lvl + 1 == self.levels.len() {
                let p = &mut self.levels[lvl].page;
                let f = opaque_flags(&p[..]);
                set_flags(&mut p[..], f | BTP_ROOT);
                rootblk = blkno;
                rootlevel = lvl as u32;
            } else {
                let mut lowkey = self.levels[lvl].lowkey.take().expect("low key");
                set_downlink(&mut lowkey, blkno);
                self.buildadd(lvl + 1, &lowkey, 0)?;
            }
            let mut p = std::mem::replace(&mut self.levels[lvl].page, new_page());
            Self::slideleft(&mut p[..]);
            self.pages[blkno as usize] = Some(p);
            lvl += 1;
        }
        let mut meta = new_page();
        init_metapage(&mut meta[..], rootblk, rootlevel, allequalimage);
        self.pages[0] = Some(meta);
        Ok(self.pages)
    }
}
