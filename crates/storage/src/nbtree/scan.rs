//! Index scans (src/backend/access/nbtree/nbtsearch.c `_bt_first`,
//! `_bt_next`, `_bt_readpage`; nbtutils.c `_bt_checkkeys`), for the
//! planner's index scans: the heap TIDs whose index entries satisfy the
//! scan keys, in index order (or backward). Heap visibility is the
//! caller's.
//!
//! Simplified preprocessing (nbtpreprocesskeys.c): the caller passes at
//! most one key per column and strategy, already deduplicated; no array
//! keys (`= ANY`), skip scans, or cross-type redundancy checks.

use super::*;
use std::sync::Arc;

pub const BT_LESS: u16 = 1;
pub const BT_LESS_EQUAL: u16 = 2;
pub const BT_EQUAL: u16 = 3;
pub const BT_GREATER_EQUAL: u16 = 4;
pub const BT_GREATER: u16 = 5;

/// `ScanKeyData` for a btree: `column <op> arg`. `cmp` compares the index
/// value (left) with `arg` (right), like the operator's opfamily's
/// cross-type `BTORDER_PROC`. `arg: None` is `IS NULL`.
#[derive(Clone, Debug)]
pub struct ScanKey {
    /// 1-based index column.
    pub attno: usize,
    pub strategy: u16,
    pub arg: Option<Datum>,
    pub cmp: types::Support,
}

#[derive(Clone, Debug)]
struct Key {
    k: ScanKey,
    /// The strategy in index order (commuted for DESC columns).
    eff: u16,
    /// `k.cmp` resolved.
    fast: Fast,
    req_fwd: bool,
    req_bkwd: bool,
}

/// An index tuple a scan matched ([`BtScan`]): a piece of the copy of
/// its leaf page that the page's matches share (one copy per page read,
/// not one per match). `None`: empty (a TIDs-only scan's; not
/// `Arc::default()`, whose one static count every thread would bump).
#[derive(Clone, Debug, Default)]
pub struct Itup {
    page: Option<Arc<[u8]>>,
    at: u16,
    len: u16,
}

impl std::ops::Deref for Itup {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match &self.page {
            Some(p) => &p[self.at as usize..][..self.len as usize],
            None => &[],
        }
    }
}

/// A match of the current page: heap TID, where its index tuple is in
/// [`BtScan::spare`] and how long (0: a TIDs-only scan's), its offset.
type Match = (Tid, u16, u16, u16);

/// The current page's matches still to return (a page is read into an
/// empty one): a Vec and the next one's place.
#[derive(Default)]
struct Queue {
    v: Vec<Match>,
    pos: usize,
}

impl Queue {
    #[inline]
    fn push_back(&mut self, m: Match) {
        self.v.push(m);
    }

    #[inline]
    fn pop_front(&mut self) -> Option<Match> {
        match self.v.get(self.pos) {
            Some(&m) => {
                self.pos += 1;
                Some(m)
            }
            None => {
                self.clear();
                None
            }
        }
    }

    fn clear(&mut self) {
        self.v.clear();
        self.pos = 0;
    }
}

/// An open scan. Iterating gives each matching heap TID with its index
/// tuple (for index-only scans: [`deform`] it with [`BtIndex::atts`]).
pub struct BtScan<'a> {
    c: crate::ClusterRef<'a>,
    ix: IxRef<'a>,
    keys: Vec<Key>,
    backward: bool,
    /// Matches of the current page (`so->currPos.items`).
    buf: Queue,
    /// The item last returned, and those [`BtScan::kill_prior`] marked
    /// (`kill_prior_tuple`, `killedItems`), on page `cur`.
    last: Option<(u16, Tid)>,
    killed: Vec<(u16, Tid)>,
    cur: u32,
    /// Page `cur`'s LSN when read (`currPos.lsn`): no pin is held, so
    /// items are only killed if it hasn't changed since.
    lsn: u64,
    next: u32,
    started: bool,
    done: bool,
    /// A serializable transaction's SSI id: leaf pages read get SIREAD
    /// locks ([`BtScan::predicate`]).
    ssi: Option<u64>,
    /// A parallel scan's shared position ([`BtScan::parallel`]).
    par: Option<Par>,
    /// Descents of the tree not yet taken by [`BtScan::take_descents`].
    descents: u32,
    /// [`BtScan::tids_only`]: every match gets an empty tuple.
    tids_only: bool,
    /// Where the last match's tuple is in [`Self::spare`], and how long
    /// ([`Self::last_tuple`]).
    last_at: (u16, u16),
    /// [`crate::bufmgr::Buffers::tids_recycled`] as of before the page
    /// the matches in `buf` come from was read ([`BtScan::tids_stable`]).
    recycled: u64,
    /// [`Self::checkkeys`]' deformed columns, reused.
    vals: std::cell::RefCell<Vec<Option<Datum>>>,
    /// Pages read since [`BtScan::take_pages`]: buffer hits, reads.
    pages: std::cell::Cell<(u32, u32)>,
    /// [`BtScan::near`]: a leaf to try starting on before descending.
    hint: Option<u32>,
    /// The room the current page's matched tuples are copied into
    /// (`so->currTuples`), reused for the next page once no [`Itup`] holds
    /// it any more.
    spare: std::cell::Cell<Option<Arc<[u8]>>>,
    /// [`Self::first`]'s insertion key columns, reused.
    ins_keys: Vec<Option<Datum>>,
    /// The key columns' comparisons resolved ([`key_fast`]), for the
    /// insertion keys.
    fast: Vec<Fast>,
    /// The highest column a key is on, and whether the columns up to it
    /// are fixed-width ones every key compares in place
    /// ([`Self::checkkeys`] reads them from the tuple's bytes).
    maxatt: usize,
    inline: bool,
    /// The leading fixed-width columns' offsets ([`cache_offsets`]), and
    /// the insertion key's inline columns, reused.
    offs: Vec<usize>,
    ins_inline: Vec<InlineKey>,
}

/// One participant's view of a parallel scan: the shared position, the
/// primitive scan (key set) this scan runs, how many there are, and
/// whether this participant is advancing the scan now.
struct Par {
    shared: Arc<BtParallel>,
    set: usize,
    nsets: usize,
    seized: bool,
}

/// A parallel btree scan's shared position (`BTParallelScanDescData`):
/// the primitive scan running (one per key set, as array keys run) and
/// where it is. Participants take leaf pages one at a time.
#[derive(Debug, Default)]
pub struct BtParallel {
    st: std::sync::Mutex<PState>,
    cv: std::sync::Condvar,
}

#[derive(Debug, Default)]
struct PState {
    set: usize,
    page: PageStatus,
}

/// `btps_pageStatus`, with `btps_nextScanPage` and `btps_lastCurrPage`.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum PageStatus {
    /// The primitive scan `set` has not descended yet (`NOT_INITIALIZED`,
    /// `NEED_PRIMSCAN`).
    #[default]
    NotInit,
    Advancing,
    Idle {
        next: u32,
        curr: u32,
    },
    Done,
}

/// What [`BtScan::seize`] got.
enum Seized {
    /// Descend the tree: this primitive scan starts here.
    First,
    /// Read page `next`, reached from `curr`.
    Page { next: u32, curr: u32 },
}

/// What `_bt_readpage` saw of a leaf besides its matches: its LSN, the
/// next page in scan order, and whether the scan ends there.
struct PageRead {
    lsn: u64,
    next: u32,
    done: bool,
}

impl BtParallel {
    fn lock(&self) -> std::sync::MutexGuard<'_, PState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The primitive scan to run next (an index into the caller's key
    /// sets), `None` when the whole scan is done.
    pub fn set(&self) -> Option<usize> {
        let st = self.lock();
        (st.page != PageStatus::Done).then_some(st.set)
    }
}

/// `_bt_getrootheight`: the level of the fast root (0 with no root yet),
/// for the planner's descent costs. Cached per index (stock's
/// `rd_amcache`) until a metapage write or a change of the index's size
/// (`nblocks`: an in-place rebuild); not during recovery.
// matches src/backend/access/nbtree/nbtpage.c _bt_getrootheight
pub fn tree_height(c: &Cluster, ix: &BtIndex, nblocks: u32) -> Result<u32> {
    use std::sync::atomic::Ordering;
    let cache = !c.in_recovery();
    let generation = c.bt_meta_gen.load(Ordering::Acquire);
    let read = || c.bt_heights.read().unwrap_or_else(|e| e.into_inner());
    if cache
        && let Some(&(g, n, h)) = read().get(&ix.loc)
        && (g, n) == (generation, nblocks)
    {
        return Ok(h);
    }
    let p = read_page(&c.buffers.share(&c.io), c, ix, BTREE_METAPAGE)?;
    let m = read_meta(&p[..], &ix.name)?;
    let h = if m.root == P_NONE { 0 } else { m.fastlevel };
    if cache {
        let mut w = c.bt_heights.write().unwrap_or_else(|e| e.into_inner());
        // ponytail: dropped indexes' entries go only when it fills
        if w.len() >= 4096 {
            w.clear();
        }
        w.insert(ix.loc, (generation, nblocks, h));
    }
    Ok(h)
}

fn commute(s: u16) -> u16 {
    6 - s
}

impl<'a> BtScan<'a> {
    pub fn new(c: &'a Cluster, ix: &'a BtIndex, keys: Vec<ScanKey>, backward: bool) -> BtScan<'a> {
        Self::with(
            crate::ClusterRef::Borrowed(c),
            IxRef::Borrowed(ix),
            keys,
            backward,
        )
    }

    /// [`BtScan::new`] over an index descriptor the scan owns.
    pub fn owned(c: &'a Cluster, ix: BtIndex, keys: Vec<ScanKey>, backward: bool) -> BtScan<'a> {
        Self::with(
            crate::ClusterRef::Borrowed(c),
            IxRef::Owned(Box::new(ix)),
            keys,
            backward,
        )
    }

    fn with(
        c: crate::ClusterRef<'a>,
        ix: IxRef<'a>,
        keys: Vec<ScanKey>,
        backward: bool,
    ) -> BtScan<'a> {
        let mut s = BtScan {
            c,
            ix,
            keys: Vec::new(),
            backward,
            buf: Queue::default(),
            last: None,
            killed: Vec::new(),
            cur: P_NONE,
            lsn: 0,
            next: P_NONE,
            started: false,
            done: false,
            ssi: None,
            par: None,
            descents: 0,
            tids_only: false,
            last_at: (0, 0),
            recycled: 0,
            vals: Default::default(),
            pages: Default::default(),
            hint: None,
            spare: Default::default(),
            ins_keys: Vec::new(),
            fast: Vec::new(),
            maxatt: 0,
            inline: false,
            offs: Vec::new(),
            ins_inline: Vec::new(),
        };
        s.fast = key_fast(&s.ix);
        s.offs = cache_offsets(&s.ix.atts);
        s.set_keys(keys);
        s
    }

    /// `btrescan`: start over with new keys (a nested loop's next probe),
    /// keeping the scan's room; first the killed items of the page it
    /// was on are marked. Not for parallel scans.
    // matches src/backend/access/nbtree/nbtree.c btrescan
    pub fn rescan(&mut self, keys: Vec<ScanKey>, near: Option<u32>) -> Result<()> {
        debug_assert!(self.par.is_none());
        let killed = self.killitems();
        self.buf.clear();
        self.killed.clear();
        self.started = false;
        self.done = false;
        self.hint = near;
        self.set_keys(keys);
        killed
    }

    /// [`Self::rescan`] with the keys it has, given new arguments: key `i`
    /// gets `args[i]` where that is `Some` (an `IS NULL` key's stays
    /// `None`). No new keys built, no comparison resolved again.
    pub fn rescan_args(&mut self, args: &[Option<Datum>], near: Option<u32>) -> Result<()> {
        debug_assert!(self.par.is_none());
        let killed = self.killitems();
        self.buf.clear();
        self.killed.clear();
        self.started = false;
        self.done = false;
        self.hint = near;
        for (k, a) in self.keys.iter_mut().zip(args) {
            if a.is_some() {
                k.k.arg.clone_from(a);
            }
        }
        self.set_inline();
        killed
    }

    /// `_bt_preprocess_keys`, the little of it there is.
    fn set_keys(&mut self, keys: Vec<ScanKey>) {
        let ix = &self.ix;
        // Leading columns with an = (or IS NULL) key: all their keys are
        // required; on the next column, the inequality bounding each
        // direction is (`_bt_mark_scankey_required`).
        let has_eq = |a: usize| {
            keys.iter()
                .any(|k| k.attno == a && (k.strategy == BT_EQUAL || k.arg.is_none()))
        };
        let mut neq = 0;
        while neq < ix.nkeyatts() && has_eq(neq + 1) {
            neq += 1;
        }
        // (a rescan's keys mostly have the comparisons the last ones had)
        let old = std::mem::take(&mut self.keys);
        let fast_of = |j: usize, k: &ScanKey| match old.get(j) {
            Some(o) if o.k.cmp.same(&k.cmp) => o.fast,
            _ => Fast::of(&k.cmp),
        };
        self.keys.extend(keys.into_iter().enumerate().map(|(j, k)| {
            let fast = fast_of(j, &k);
            let desc = ix.keys.get(k.attno - 1).is_some_and(|c| c.desc);
            let eff = if desc && k.strategy != BT_EQUAL {
                commute(k.strategy)
            } else {
                k.strategy
            };
            let (req_fwd, req_bkwd) = if k.attno <= neq {
                (true, true)
            } else if k.attno == neq + 1 {
                (eff <= BT_LESS_EQUAL, eff >= BT_GREATER_EQUAL)
            } else {
                (false, false)
            };
            Key {
                k,
                eff,
                fast,
                req_fwd,
                req_bkwd,
            }
        }));
        self.set_inline();
    }

    /// [`Self::checkkeys`]' `maxatt` and `inline` for the keys.
    fn set_inline(&mut self) {
        let ix = &self.ix;
        self.maxatt = self.keys.iter().map(|k| k.k.attno).max().unwrap_or(0);
        self.inline = self.maxatt <= self.offs.len()
            && self.keys.iter().all(|k| match &k.k.arg {
                None => true,
                Some(Datum::ByVal(_)) => k.fast.inline_for(&ix.atts[k.k.attno - 1]),
                Some(_) => false,
            });
    }

    /// Try starting on leaf `blk` (where an earlier scan of the index got
    /// to, [`Self::leaf`]) before descending from the root: a nested
    /// loop's rescans in key order mostly start on the leaf the last one
    /// ended on. Not in stock, whose `_bt_first` always descends.
    pub fn near(mut self, blk: Option<u32>) -> Self {
        self.hint = blk;
        self
    }

    /// The leaf the scan read last, if any.
    pub fn leaf(&self) -> Option<u32> {
        (self.cur != P_NONE).then_some(self.cur)
    }

    /// Give each match's heap TID with an empty index tuple (no copy per
    /// match): for callers that only want the TIDs.
    pub fn tids_only(mut self) -> Self {
        self.tids_only = true;
        self
    }

    /// Make this scan a participant of parallel scan `shared`, running its
    /// primitive scan `set` of `nsets` (`btparallelrescan`): pages come
    /// from the shared position, one at a time.
    pub fn parallel(mut self, shared: Arc<BtParallel>, set: usize, nsets: usize) -> Self {
        self.par = Some(Par {
            shared,
            set,
            nsets,
            seized: false,
        });
        self
    }

    /// No heap TID was recycled since the page the last match came from
    /// was read: its TID still names the row its index tuple was made for,
    /// so an index-only scan may trust the visibility map for it (stock
    /// holds the leaf's pin instead, `so->dropPin` false). Ask after
    /// reading the map.
    pub fn tids_stable(&self) -> bool {
        self.c.buffers.tids_recycled() == self.recycled
    }

    /// Before reading a page whose matches go into `buf` (it is empty).
    fn note_recycled(&mut self) {
        self.recycled = self.c.buffers.tids_recycled();
    }

    /// The pages read since last asked, buffer hits and reads
    /// (`pgstat_count_buffer_hit` / `_read`; EXPLAIN's Buffers). Not the
    /// metapage: stock reads it once per relcache entry (`rd_amcache`).
    pub fn take_pages(&mut self) -> (u32, u32) {
        self.pages.take()
    }

    /// `f` reads page `blk`: count it for [`Self::take_pages`] (a read if
    /// the session read a block meanwhile, else a hit).
    fn counted<R>(&self, blk: u32, f: impl FnOnce() -> R) -> R {
        if blk == BTREE_METAPAGE {
            return f();
        }
        let before = self.c.io.buffer_usage().reads;
        let r = f();
        let (h, rd) = self.pages.get();
        self.pages
            .set(match self.c.io.buffer_usage().reads > before {
                true => (h, rd + 1),
                false => (h + 1, rd),
            });
        r
    }

    /// How many times the scan descended the tree since last asked
    /// (Index Searches).
    pub fn take_descents(&mut self) -> u32 {
        std::mem::take(&mut self.descents)
    }

    /// `_bt_parallel_seize`: wait until no participant is advancing the
    /// scan, then advance it ourselves; `None` when our primitive scan is
    /// over.
    // matches src/backend/access/nbtree/nbtree.c _bt_parallel_seize
    fn seize(&mut self) -> Option<Seized> {
        let par = self.par.as_mut().unwrap();
        let mut st = par.shared.lock();
        loop {
            if st.set != par.set {
                return None;
            }
            match st.page {
                PageStatus::Done => return None,
                PageStatus::Advancing => {
                    st = (par.shared.cv.wait(st)).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                PageStatus::NotInit => {
                    st.page = PageStatus::Advancing;
                    par.seized = true;
                    return Some(Seized::First);
                }
                PageStatus::Idle { next, curr } => {
                    st.page = PageStatus::Advancing;
                    par.seized = true;
                    return Some(Seized::Page { next, curr });
                }
            }
        }
    }

    /// `_bt_parallel_release` (the next page is known) or, at the end of
    /// the primitive scan, on to the next one (`_bt_parallel_done` after
    /// the last).
    // matches src/backend/access/nbtree/nbtree.c _bt_parallel_release, _bt_parallel_done
    fn release(&mut self) {
        let Some(par) = self.par.as_mut() else { return };
        if !std::mem::take(&mut par.seized) {
            return;
        }
        let mut st = par.shared.lock();
        if !self.done {
            st.page = PageStatus::Idle {
                next: self.next,
                curr: self.cur,
            };
        } else if st.set == par.set && st.set + 1 < par.nsets {
            st.set += 1;
            st.page = PageStatus::NotInit;
        } else {
            st.page = PageStatus::Done;
        }
        drop(st);
        par.shared.cv.notify_all();
    }

    /// Take SIREAD locks for `x` on what the scan reads, if it is
    /// serializable (an MVCC scan's index pages, `PredicateLockPage`).
    pub fn predicate(mut self, x: &crate::Transaction) -> Self {
        self.ssi = crate::predicate::sxact(x);
        self
    }

    /// Page `blk`; a serializable scan's leaf gets its SIREAD lock with
    /// the page locked, so no insert into it slips in between (stock
    /// holds the leaf's share lock meanwhile; ours is the exclusive one).
    fn page(&self, blk: u32) -> Result<Page> {
        self.counted(blk, || self.page_uncounted(blk))
    }

    fn page_uncounted(&self, blk: u32) -> Result<Page> {
        let mut pool = match self.ssi {
            Some(_) => self.c.buffers.write(&self.c.io),
            None => self.c.buffers.share(&self.c.io),
        };
        if self.ssi.is_some() {
            pool.lock_page(&self.c.smgr, self.ix.loc, Fork::Main, blk)?;
        }
        let p = read_page(&pool, &self.c, &self.ix, blk)?;
        if self.ssi.is_some() && blk != BTREE_METAPAGE && is_leaf(&p[..]) {
            crate::predicate::lock_page(&self.c, self.ssi, &self.ix.loc, Some(blk));
        }
        Ok(p)
    }

    /// [`Self::page`] `blk` handed to `f` in place, under its frame's share
    /// lock (`_bt_getbuf(BT_READ)`): `f` must not touch the buffer pool.
    /// (The key comparisons `f` makes call support functions, as stock's
    /// `_bt_compare` does under the lock.) A serializable scan (its leaf's
    /// SIREAD lock taken with the page locked) and a temporary index (the
    /// session's local buffers) read a copy.
    fn in_place<R>(&self, blk: u32, f: impl FnOnce(&[u8]) -> Result<R>) -> Result<R> {
        if self.ssi.is_some() || self.ix.loc.backend.is_some() {
            return f(&self.page(blk)?[..]);
        }
        let (c, ix) = (&self.c, &self.ix);
        let g = |p: &[u8]| check_page(ix, blk, p).and_then(|()| f(p));
        self.counted(blk, || {
            (c.buffers).read_with(&c.io, &c.smgr, ix.loc, Fork::Main, blk, g)
        })?
    }

    /// `_bt_search` for a reader from root `root` (`_bt_moveright` follows
    /// right-links; incomplete splits are left alone) and `_bt_readpage`
    /// of the leaf it finds, from `key`'s position on: each page read in
    /// place, its matches copied out.
    // matches src/backend/access/nbtree/nbtsearch.c _bt_search, _bt_moveright
    fn search(&mut self, key: &ScanInsert, root: u32) -> Result<()> {
        enum Step {
            /// The right sibling; still looking for a live root.
            Right(u32, bool),
            Down(u32),
            Leaf(PageRead),
        }
        let cmpval = if key.nextkey { 0 } else { 1 };
        let (mut blk, mut at_root) = (root, true);
        let mut buf = std::mem::take(&mut self.buf);
        let read = loop {
            let step = self.in_place(blk, |p| {
                if at_root && ignore(p) {
                    if is_rightmost(p) {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "no live root page found in index \"%s\"", &self.ix.name
                        ));
                    }
                    return Ok(Step::Right(opaque_next(p), true));
                }
                if !is_rightmost(p) && (ignore(p) || compare(&self.ix, key, p, P_HIKEY)? >= cmpval)
                {
                    return Ok(Step::Right(opaque_next(p), false));
                }
                if ignore(p) {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "fell off the end of index \"%s\"", &self.ix.name
                    ));
                }
                let off = binsrch(&self.ix, key, p)?;
                if is_leaf(p) {
                    return Ok(Step::Leaf(self.read_items(p, off, &mut buf)?));
                }
                Ok(Step::Down(downlink(item(p, off))))
            });
            match step {
                Ok(Step::Right(next, root)) => (blk, at_root) = (next, root),
                Ok(Step::Down(child)) => (blk, at_root) = (child, false),
                Ok(Step::Leaf(r)) => break Ok(r),
                Err(e) => break Err(e),
            }
        };
        self.buf = buf;
        self.at_page(blk, read?);
        Ok(())
    }

    /// `_bt_first`: position on the first leaf page and read it.
    fn first(&mut self) -> Result<()> {
        self.descents += 1;
        // The start key per column, in order, while each is = (or the
        // last one is a bound in the scan's direction).
        let mut start = std::mem::take(&mut self.ins_keys);
        start.clear();
        let mut strat_total = BT_EQUAL;
        // Cross-type keys compare index value against arg; the insertion
        // key compares the same way, so only same-type cmp procs work in
        // _bt_compare. ponytail: a key with another cmp than the column's
        // can't position the scan; start from the end instead.
        let mut same = true;
        for a in 1..=self.ix.nkeyatts() {
            let eq = self
                .keys
                .iter()
                .find(|k| k.k.attno == a && (k.eff == BT_EQUAL || k.k.arg.is_none()));
            let bound = || {
                self.keys.iter().find(|k| {
                    k.k.attno == a
                        && k.k.arg.is_some()
                        && if self.backward {
                            k.eff <= BT_LESS_EQUAL
                        } else {
                            k.eff >= BT_GREATER_EQUAL
                        }
                })
            };
            let Some(k) = eq.or_else(bound) else { break };
            start.push(k.k.arg.clone());
            same &= k.k.cmp.same(&self.ix.keys[a - 1].cmp);
            if eq.is_none() {
                strat_total = k.eff;
                break;
            }
        }
        let positions = !start.is_empty() && same;
        let (nextkey, goback) = match (self.backward, strat_total) {
            (false, BT_EQUAL | BT_GREATER_EQUAL) => (false, false),
            (false, _) => (true, false),
            (true, BT_LESS) => (false, true),
            (true, _) => (true, true),
        };
        let mut key = ScanInsert {
            keys: start,
            scantid: None,
            nextkey,
            backward: goback,
            allequalimage: false,
            anynullkeys: false,
            fast: std::mem::take(&mut self.fast),
            inline: std::mem::take(&mut self.ins_inline),
        };
        key.prepare(&self.ix, &self.offs);
        let r = self.first_from(&mut key, positions);
        self.ins_keys = key.keys;
        self.fast = key.fast;
        self.ins_inline = key.inline;
        r
    }

    /// [`Self::first`] from the insertion key it built.
    fn first_from(&mut self, key: &mut ScanInsert, positions: bool) -> Result<()> {
        if let Some(blk) = self.hint.take().filter(|_| positions && self.ssi.is_none())
            && self.start_on(key, blk)
        {
            return Ok(());
        }
        let meta = self.in_place(BTREE_METAPAGE, |p| read_meta(p, &self.ix.name))?;
        if meta.root == P_NONE {
            // an empty index: lock it all
            crate::predicate::lock_page(&self.c, self.ssi, &self.ix.loc, None);
            self.done = true;
            return Ok(());
        }
        if !positions {
            return self.endpoint(meta);
        }
        key.allequalimage = meta.allequalimage;
        self.search(key, meta.fastroot)
    }

    /// [`Self::first`] on leaf `blk` ([`Self::near`]) when `key`'s start is
    /// surely there: a live leaf whose first item `key` sorts after (so no
    /// page to its left holds the start) and that `_bt_moveright` wouldn't
    /// leave (`key` not past its high key). Read in place, so a split or
    /// deletion since is seen; anything else (an error too) and the caller
    /// descends.
    fn start_on(&mut self, key: &ScanInsert, blk: u32) -> bool {
        let cmpval = if key.nextkey { 0 } else { 1 };
        let mut buf = std::mem::take(&mut self.buf);
        let read = self.in_place(blk, |p| {
            let first = first_data_key(p);
            if !is_leaf(p) || ignore(p) || first > page::max_offset(p) {
                return Ok(None);
            }
            if !is_rightmost(p) && compare(&self.ix, key, p, P_HIKEY)? >= cmpval {
                return Ok(None);
            }
            // (binsrch's low past the first item: `key` sorts after it)
            let off = binsrch(&self.ix, key, p)?;
            if off + key.backward as u16 <= first {
                return Ok(None);
            }
            self.read_items(p, off, &mut buf).map(Some)
        });
        let read = read.ok().flatten();
        if read.is_none() {
            buf.clear();
        }
        self.buf = buf;
        read.map(|r| self.at_page(blk, r)).is_some()
    }

    /// `_bt_endpoint`: the first (or last) leaf page.
    fn endpoint(&mut self, meta: Meta) -> Result<()> {
        let mut blk = meta.fastroot;
        loop {
            let mut p = self.page(blk)?;
            while ignore(&p[..]) && !is_rightmost(&p[..]) {
                blk = opaque_next(&p[..]);
                p = self.page(blk)?;
            }
            if self.backward {
                while !is_rightmost(&p[..]) {
                    blk = opaque_next(&p[..]);
                    p = self.page(blk)?;
                }
            }
            if is_leaf(&p[..]) {
                let off = if self.backward {
                    page::max_offset(&p[..])
                } else {
                    first_data_key(&p[..])
                };
                return self.readpage(blk, &p[..], off);
            }
            let off = if self.backward {
                page::max_offset(&p[..])
            } else {
                first_data_key(&p[..])
            };
            blk = downlink(item(&p[..], off));
        }
    }

    /// `_bt_checkkeys` for one tuple of `natts` columns (fewer in a
    /// truncated high key, whose missing columns pass):
    /// `(matches, continue the scan)`.
    fn checkkeys(&self, t: &[u8], natts: usize) -> Result<(bool, bool)> {
        if self.keys.is_empty() {
            return Ok((true, true));
        }
        let n = self.maxatt.min(natts);
        // the fixed-width columns' bytes (`index_getattr`): at their
        // offsets (attcacheoff) when there are no NULLs, else walked to;
        // or the values
        let mut walked = None;
        let mut vals = None;
        let tp = &t[ITUP_HDR.min(t.len())..];
        let at_offs = self.inline && !has_nulls(t);
        if self.inline && !at_offs {
            let raw = walked.insert([None; INDEX_MAX_KEYS]);
            let mut cur = AttCursor::new(t)?;
            for (i, a) in self.ix.atts[..n].iter().enumerate() {
                raw[i] = cur.next_fixed(a)?;
            }
        } else if !self.inline {
            let v = vals.insert(self.vals.borrow_mut());
            self.ix.deform_into(t, n, v)?;
        }
        let raw = |i: usize| -> Result<Option<&[u8]>> {
            Ok(match &walked {
                Some(w) => w[i],
                None => {
                    let (off, len) = (self.offs[i], self.ix.atts[i].len as usize);
                    Some(tp.get(off..off + len).ok_or_else(|| corrupted(t))?)
                }
            })
        };
        for k in &self.keys {
            if k.k.attno > natts {
                continue;
            }
            let i = k.k.attno - 1;
            let col = &self.ix.keys[i];
            let req = if self.backward { k.req_bkwd } else { k.req_fwd };
            // the column against the key's argument: None if it is NULL
            let c = match (&vals, &k.k.arg) {
                (None, None) => raw(i)?.map(|_| 0),
                (None, Some(arg)) => raw(i)?.map(|b| k.fast.raw(b, arg.word())),
                (Some(v), None) => v[i].as_ref().map(|_| 0),
                // (call_cmp with the key's comparison)
                (Some(v), Some(arg)) => match &v[i] {
                    Some(d) => Some(k.fast.cmp(&k.k.cmp, d, arg)?),
                    None => None,
                },
            };
            let pass = match (&k.k.arg, c) {
                (None, c) => c.is_none(),
                (Some(_), None) => {
                    // NULLs sort at one end: past them nothing matches;
                    // before them, the scan goes on (it may have started
                    // at that end of the index).
                    let stop = (k.req_fwd || k.req_bkwd) && (col.nulls_first == self.backward);
                    return Ok((false, !stop));
                }
                (Some(_), Some(c)) => match k.k.strategy {
                    BT_LESS => c < 0,
                    BT_LESS_EQUAL => c <= 0,
                    BT_EQUAL => c == 0,
                    BT_GREATER_EQUAL => c >= 0,
                    _ => c > 0,
                },
            };
            if !pass {
                return Ok((false, !req));
            }
        }
        Ok((true, true))
    }

    /// `_bt_readpage`: the matching items of leaf page `blk` from `off`
    /// on, in scan order.
    fn readpage(&mut self, blk: u32, p: &[u8], off: u16) -> Result<()> {
        let mut buf = std::mem::take(&mut self.buf);
        let read = self.read_items(p, off, &mut buf);
        self.buf = buf;
        self.at_page(blk, read?);
        Ok(())
    }

    /// The scan is on leaf `blk` now, which [`Self::read_items`] read.
    fn at_page(&mut self, blk: u32, r: PageRead) {
        self.cur = blk;
        self.lsn = r.lsn;
        self.next = r.next;
        if r.done {
            self.done = true;
        }
    }

    /// [`Self::readpage`]'s reading of the page: its matches into `buf`.
    fn read_items(&self, p: &[u8], off: u16, buf: &mut Queue) -> Result<PageRead> {
        let next = if self.backward {
            opaque_prev(p)
        } else {
            opaque_next(p)
        };
        let minoff = first_data_key(p);
        let maxoff = page::max_offset(p);
        let natts = self.ix.natts();
        let mut cont = true;
        // Matched tuples go into `room` (`so->currTuples`).
        let mut room = None;
        let mut used = 0;
        let (mut o, end) = match self.backward {
            true => (off.min(maxoff) as i32, minoff as i32),
            false => (off.max(minoff) as i32, maxoff as i32),
        };
        let step = if self.backward { -1 } else { 1 };
        // All keys required: the matches are a range of the index, so when
        // the first and the last item to read match, all between do
        // (_bt_readpage's precheck, _bt_set_startikey).
        let all = (o - end) * step < 0
            && !self.keys.is_empty()
            && self.keys.iter().all(|k| k.req_fwd || k.req_bkwd)
            && self.checkkeys(item(p, o as u16), natts)?.0
            && self.checkkeys(item(p, end as u16), natts)?.0;
        while (o - end) * step <= 0 {
            let at = o as u16;
            o += step;
            // ignore_killed_tuples
            if page::item_id(p, at).flags == page::LP_DEAD {
                continue;
            }
            let t = item(p, at);
            let (ok, c) = match all {
                true => (true, true),
                false => self.checkkeys(t, natts)?,
            };
            if ok {
                let posting = is_posting(t);
                let (at_room, len) = match self.tids_only {
                    true => (0, 0),
                    false => {
                        let room = room.get_or_insert_with(|| self.room());
                        // A posting list tuple without its TIDs (the base
                        // tuple, its size set to match).
                        // matches nbtreadpage.c _bt_setuppostingitems
                        let len = match posting {
                            true => posting_offset(t),
                            false => tuple_size(t),
                        };
                        // (unique: no Itup has it until the page is read)
                        let dst = &mut Arc::get_mut(room).unwrap()[used..used + len];
                        dst.copy_from_slice(&t[..len]);
                        if posting {
                            set_size(dst, len);
                        }
                        used += len;
                        ((used - len) as u16, len as u16)
                    }
                };
                // (heap_tids, without a Vec per tuple)
                let n = if posting { nposting(t) } else { 1 };
                for i in 0..n {
                    let i = if self.backward { n - 1 - i } else { i };
                    let tid = if posting {
                        posting_tid(t, i)
                    } else {
                        read_tid(t, 0)
                    };
                    buf.push_back((tid, at_room, len, at));
                }
            }
            if !c {
                cont = false;
                break;
            }
        }
        if room.is_some() {
            self.spare.set(room);
        }
        // No page to the right when its high key shows no match can be
        // there (`_bt_readpage`'s `_bt_checkkeys` of P_HIKEY).
        if cont && !self.backward && !is_rightmost(p) {
            let hk = item(p, P_HIKEY);
            cont = self.checkkeys(hk, tuple_natts(hk, &self.ix))?.1;
        }
        Ok(PageRead {
            lsn: crate::xlog::page_lsn(p),
            next,
            done: !cont || next == P_NONE,
        })
    }

    /// [`Self::spare`] if no [`Itup`] holds it any more, else new room.
    fn room(&self) -> Arc<[u8]> {
        if let Some(mut r) = self.spare.take()
            && Arc::get_mut(&mut r).is_some()
        {
            return r;
        }
        vec![0; crate::BLCKSZ].into()
    }

    /// The heap tuple last returned is dead to every transaction
    /// (`kill_prior_tuple`): its index entry gets LP_DEAD once the scan
    /// leaves the page.
    pub fn kill_prior(&mut self) {
        if let Some(l) = self.last {
            self.killed.push(l);
        }
    }

    /// `_bt_killitems`: mark the killed items of page `cur` LP_DEAD (and
    /// the page BTP_HAS_GARBAGE), if they are still there: an item counts
    /// when it still points at the TIDs we saw (a posting list only when
    /// all of its TIDs were killed). A hint (`MarkBufferDirtyHint`).
    fn killitems(&mut self) -> Result<()> {
        self.last = None;
        if self.killed.is_empty() {
            return Ok(());
        }
        let killed = std::mem::take(&mut self.killed);
        let (c, ix) = (&self.c, &self.ix);
        let mut pool = c.buffers.write(&c.io);
        pool.lock_page(&c.smgr, ix.loc, Fork::Main, self.cur)?;
        let p = read_page(&pool, c, ix, self.cur)?;
        // (so->dropPin: changed since we read it, or deleted)
        if crate::xlog::page_lsn(&p[..]) != self.lsn || ignore(&p[..]) {
            return Ok(());
        }
        let maxoff = page::max_offset(&p[..]);
        let mut dead = Vec::new();
        for &(off, _) in &killed {
            if off > maxoff || dead.contains(&off) || item_is_dead(&p[..], off) {
                continue;
            }
            let tids = heap_tids(item(&p[..], off));
            if tids.iter().all(|t| killed.contains(&(off, *t))) {
                dead.push(off);
            }
        }
        if dead.is_empty() {
            return Ok(());
        }
        let hint = |dst: &mut [u8; crate::BLCKSZ]| {
            for &off in &dead {
                set_item_flags(dst, off, page::LP_DEAD);
            }
            let f = opaque_flags(dst);
            set_flags(dst, f | BTP_HAS_GARBAGE);
            true
        };
        (c.buffers)
            .hint_held(&mut pool, ix.loc, Fork::Main, self.cur, true, hint)
            .map(drop)
    }

    /// `_bt_lock_and_validate_left`: the page left of `lastcurr`, which
    /// was `blk` when `lastcurr` was read: since then `blk` may have split
    /// (its right halves are passed) or been deleted, and so may
    /// `lastcurr` (its live right sibling's left page is the one). `None`
    /// at the left end.
    fn lock_and_validate_left(
        &self,
        mut blk: u32,
        mut lastcurr: u32,
    ) -> Result<Option<(u32, Page)>> {
        let deleted = |p: &[u8]| opaque_flags(p) & BTP_DELETED != 0;
        let mut orig = blk;
        loop {
            let mut p = self.page(blk)?;
            let mut tries = 0;
            loop {
                if !deleted(&p[..]) && opaque_next(&p[..]) == lastcurr {
                    return Ok(Some((blk, p)));
                }
                tries += 1;
                if is_rightmost(&p[..]) || tries > 4 {
                    break;
                }
                blk = opaque_next(&p[..]);
                p = self.page(blk)?;
            }
            // back to the page we came from: deleted, or split again
            let mut p = self.page(lastcurr)?;
            if deleted(&p[..]) {
                while deleted(&p[..]) {
                    if is_rightmost(&p[..]) {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "fell off the end of index \"%s\"", &self.ix.name
                        ));
                    }
                    lastcurr = opaque_next(&p[..]);
                    p = self.page(lastcurr)?;
                }
            } else if opaque_prev(&p[..]) == orig {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not find left sibling of block %u in index \"%s\"",
                    lastcurr,
                    &self.ix.name
                ));
            }
            if is_leftmost(&p[..]) {
                return Ok(None);
            }
            blk = opaque_prev(&p[..]);
            orig = blk;
        }
    }

    /// `_bt_steppage`: read the next page in scan order.
    fn steppage(&mut self) -> Result<()> {
        self.killitems()?;
        self.readnextpage()
    }

    /// `_bt_readnextpage`: read page `next`, reached from `cur`.
    fn readnextpage(&mut self) -> Result<()> {
        if self.backward {
            let Some((blk, p)) = self.lock_and_validate_left(self.next, self.cur)? else {
                self.done = true;
                return Ok(());
            };
            if ignore(&p[..]) {
                self.cur = blk;
                self.next = opaque_prev(&p[..]);
                self.done = self.next == P_NONE;
                return Ok(());
            }
            let max = page::max_offset(&p[..]);
            self.readpage(blk, &p[..], max)
        } else {
            let blk = self.next;
            let mut buf = std::mem::take(&mut self.buf);
            let read = self.in_place(blk, |p| {
                Ok(match ignore(p) {
                    true => Err(opaque_next(p)),
                    false => Ok(self.read_items(p, first_data_key(p), &mut buf)?),
                })
            });
            self.buf = buf;
            match read? {
                Ok(r) => self.at_page(blk, r),
                Err(next) => {
                    self.cur = blk;
                    self.next = next;
                    self.done = next == P_NONE;
                }
            }
            Ok(())
        }
    }

    /// Return match `m`.
    #[inline]
    fn give(&mut self, m: Match) -> Match {
        let (tid, at, len, off) = m;
        self.last = Some((off, tid));
        self.last_at = (at, len);
        m
    }

    /// Match `m`'s heap TID and index tuple.
    fn itup(&mut self, (tid, at, len, _): Match) -> (Tid, Itup) {
        let t = match len {
            0 => Itup::default(),
            _ => Itup {
                page: self.spare.get_mut().clone(),
                at,
                len,
            },
        };
        (tid, t)
    }

    /// The next match's heap TID, its index tuple left in place for
    /// [`Self::last_tuple`] (no handle on the page copy per match).
    #[inline]
    pub fn next_tid(&mut self) -> Option<Result<Tid>> {
        // (the usual case in line: the next match of the page read)
        if self.started
            && self.par.is_none()
            && let Some(m) = self.buf.pop_front()
        {
            return Some(Ok(self.give(m).0));
        }
        Some(self.next_match()?.map(|m| m.0))
    }

    /// The index tuple of the match [`Self::next_tid`] returned last.
    pub fn last_tuple(&mut self) -> &[u8] {
        let (at, len) = self.last_at;
        match self.spare.get_mut() {
            Some(p) if len > 0 => &p[at as usize..][..len as usize],
            _ => &[],
        }
    }

    fn step(&mut self) -> Result<Option<Match>> {
        if self.par.is_some() {
            return self.parallel_step();
        }
        if !self.started {
            self.started = true;
            self.note_recycled();
            self.first()?;
        }
        loop {
            if let Some(m) = self.buf.pop_front() {
                return Ok(Some(self.give(m)));
            }
            if self.done {
                self.killitems()?;
                return Ok(None);
            }
            self.note_recycled();
            self.steppage()?;
        }
    }
}

impl BtScan<'_> {
    /// [`Self::step`] of a parallel scan: the matches of the pages this
    /// participant seized, a page at a time.
    fn parallel_step(&mut self) -> Result<Option<Match>> {
        loop {
            if let Some(m) = self.buf.pop_front() {
                return Ok(Some(self.give(m)));
            }
            self.killitems()?;
            self.done = false;
            self.note_recycled();
            match self.seize() {
                None => return Ok(None),
                Some(Seized::First) => self.first()?,
                Some(Seized::Page { next, curr }) => {
                    self.cur = curr;
                    self.next = next;
                    self.readnextpage()?;
                }
            }
            self.release();
        }
    }
}

impl Drop for BtScan<'_> {
    /// A participant that fails while advancing the scan ends it, so the
    /// others don't wait for it.
    fn drop(&mut self) {
        if self.par.as_ref().is_some_and(|p| p.seized) {
            self.done = true;
            if let Some(p) = &mut self.par {
                p.nsets = 0;
            }
            self.release();
        }
    }
}

impl BtScan<'static> {
    /// [`BtScan::owned`] holding a share of the cluster and of the index
    /// descriptor (no copy per scan), so the scan can live across calls
    /// (a portal's executor).
    pub fn shared(c: Arc<Cluster>, ix: Arc<BtIndex>, keys: Vec<ScanKey>, backward: bool) -> Self {
        Self::with(
            crate::ClusterRef::Shared(c),
            IxRef::Shared(ix),
            keys,
            backward,
        )
    }
}

/// The index descriptor a [`BtScan`] reads.
enum IxRef<'a> {
    Borrowed(&'a BtIndex),
    Owned(Box<BtIndex>),
    Shared(Arc<BtIndex>),
}

impl std::ops::Deref for IxRef<'_> {
    type Target = BtIndex;
    fn deref(&self) -> &BtIndex {
        match self {
            IxRef::Borrowed(b) => b,
            IxRef::Owned(b) => b,
            IxRef::Shared(b) => b,
        }
    }
}

impl Iterator for BtScan<'_> {
    type Item = Result<(Tid, Itup)>;

    fn next(&mut self) -> Option<Self::Item> {
        Some(self.next_match()?.map(|m| self.itup(m)))
    }
}

impl BtScan<'_> {
    /// [`Self::step`], ending the scan on an error.
    #[inline]
    fn next_match(&mut self) -> Option<Result<Match>> {
        match self.step() {
            Ok(v) => v.map(Ok),
            Err(e) => {
                self.done = true;
                self.buf.clear();
                Some(Err(e))
            }
        }
    }
}
