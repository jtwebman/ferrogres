//! Inserting one index entry (src/backend/access/nbtree/nbtinsert.c
//! `_bt_doinsert` and what it calls; nbtdedup.c `_bt_dedup_pass`).

use super::splitloc::findsplitloc;
use super::*;
use crate::heap::{self, HEAP_HOT_UPDATED, HEAP_ONLY_TUPLE, HeapTuple};
use crate::xlog::{Put, REGBUF_STANDARD, REGBUF_WILL_INIT};
use crate::{Transaction, TransactionId};
use errors::PgError;

/// nbtinsert.c: the tree height from which inserts cache the rightmost leaf.
const BTREE_FASTPATH_MIN_LEVEL: u32 = 2;

// nbtxlog.h
const XLOG_BTREE_INSERT_LEAF: u8 = 0x00;
const XLOG_BTREE_INSERT_UPPER: u8 = 0x10;
const XLOG_BTREE_INSERT_META: u8 = 0x20;
const XLOG_BTREE_SPLIT_L: u8 = 0x30;
const XLOG_BTREE_SPLIT_R: u8 = 0x40;
const XLOG_BTREE_INSERT_POST: u8 = 0x50;
const XLOG_BTREE_DEDUP: u8 = 0x60;
const XLOG_BTREE_NEWROOT: u8 = 0xA0;

/// `xl_btree_metadata` from a metapage (padded to its 28 bytes).
pub(crate) fn xlmeta(mp: &[u8]) -> Vec<u8> {
    const M: usize = page::HEADER_SIZE;
    let mut d = Vec::new();
    for at in [4, 8, 12, 16, 20, 24] {
        d.u32(u32_at(mp, M + at));
    }
    d.u8(mp[M + 40]).u8(0).u16(0);
    d
}

/// `t`'s first `n` bytes, zero-padded (a MAXALIGNed tuple size).
fn padded(t: &[u8], n: usize) -> Vec<u8> {
    let mut v = t[..n.min(t.len())].to_vec();
    v.resize(n, 0);
    v
}

/// The tuple area of a page (`pd_upper` to `pd_special`), what
/// `_bt_restore_page` rebuilds the page from.
fn tuple_area(p: &[u8]) -> Vec<u8> {
    p[u16_at(p, 14) as usize..u16_at(p, 16) as usize].to_vec()
}

/// `BTInsertStateData`.
struct InsertState {
    itup: Vec<u8>,
    itemsz: usize,
    key: ScanInsert,
    blk: u32,
    /// A copy of page `blk` where it isn't held for change (a unique
    /// check's); `None`: the page held, read in place.
    page: Option<Page>,
    bounds_valid: bool,
    low: u16,
    stricthigh: u16,
    /// 0, the posting list position to split, or -1 (an LP_DEAD posting
    /// list is in the way).
    postingoff: i32,
    /// `check_unique` found a live entry for this heap tuple.
    conflict: Option<Tid>,
    /// `UNIQUE_CHECK_EXISTING`: the entry being rechecked (not a conflict).
    own: Option<Tid>,
    /// A real insert (not an ON CONFLICT probe): a unique violation is
    /// checked for SSI conflicts first, as a write would be.
    writing: bool,
    /// The executor's `indexUnchanged` hint: an UPDATE's new version
    /// whose indexed columns weren't changed (bottom-up deletion first).
    unchanged: bool,
    /// `UNIQUE_CHECK_PARTIAL`: an equal live or in-progress key is noted
    /// in `conflict`, never waited for or an error.
    partial: bool,
    /// The heap the entries point into.
    heap: RelFileLocator,
}

/// `_bt_doinsert`: add `values` pointing at heap tuple `htid` of `heap`.
/// With `check_unique` (a unique index), a live conflicting entry is the
/// error `dup` makes, and nothing is inserted.
pub fn insert(
    x: &Transaction,
    ix: &BtIndex,
    heap: RelFileLocator,
    values: &[Option<Datum>],
    htid: Tid,
    check_unique: bool,
    dup: &dyn Fn() -> PgError,
) -> Result<()> {
    insert_wait(x, None, ix, heap, values, htid, check_unique, false, dup)
}

/// [`insert`]; an equal key of a transaction still running is waited for
/// with `w` (then the search starts over, as `_bt_doinsert`), or without
/// one is an error. `unchanged`: the executor's `indexUnchanged` hint
/// (`index_unchanged_by_update`).
#[allow(clippy::too_many_arguments)]
pub fn insert_wait(
    x: &Transaction,
    w: Option<&crate::lmgr::Wait>,
    ix: &BtIndex,
    heap: RelFileLocator,
    values: &[Option<Datum>],
    htid: Tid,
    check_unique: bool,
    unchanged: bool,
    dup: &dyn Fn() -> PgError,
) -> Result<()> {
    loop {
        let Err((xwait, token, _)) = insert_once(
            x,
            ix,
            heap,
            values,
            htid,
            check_unique,
            false,
            unchanged,
            dup,
        )?
        else {
            return Ok(());
        };
        let Some(w) = w else {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "could not check a unique index against a row a concurrent transaction is changing: waiting for it is not supported yet"
            ));
        };
        // XLTW_InsertIndex names the index and our new heap tuple.
        let w = crate::lmgr::Wait {
            rel: &ix.name,
            ..*w
        };
        wait_for(x, xwait, token, &w, crate::lmgr::Oper::InsertIndex, htid)?;
    }
}

/// `_bt_doinsert` with `UNIQUE_CHECK_PARTIAL` (a speculative insertion's
/// arbiter): the entry goes in whatever else has an equal key; false if
/// a live or in-progress equal key was seen (the caller checks again).
pub fn insert_partial(
    x: &Transaction,
    ix: &BtIndex,
    heap: RelFileLocator,
    values: &[Option<Datum>],
    htid: Tid,
) -> Result<bool> {
    let dup = || error!(sqlstate::UNIQUE_VIOLATION, "conflict");
    match insert_once(x, ix, heap, values, htid, true, true, false, &dup)? {
        Ok(unique) => Ok(unique),
        Err(_) => unreachable!("a partial check doesn't wait"),
    }
}

/// Wait for `xid` to end (`XactLockTableWait`), or only for it to finish
/// the speculative insertion of `token` if not 0 (`SpeculativeInsertionWait`).
fn wait_for(
    x: &Transaction,
    xid: TransactionId,
    token: u32,
    w: &crate::lmgr::Wait,
    oper: crate::lmgr::Oper,
    tid: Tid,
) -> Result<()> {
    if token != 0 {
        x.spec_wait(xid, token)
    } else {
        x.xact_wait(xid, w, oper, tid)
    }
}

/// One `_bt_doinsert` pass: whether no equal key was seen (`partial`),
/// or `Err((xid, speculative token, its heap tid))` when a running
/// transaction's equal key has to be waited for first.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn insert_once(
    x: &Transaction,
    ix: &BtIndex,
    heap: RelFileLocator,
    values: &[Option<Datum>],
    htid: Tid,
    check_unique: bool,
    partial: bool,
    unchanged: bool,
    dup: &dyn Fn() -> PgError,
) -> Result<Result<bool, (TransactionId, u32, Tid)>> {
    let c = x.cluster();
    let itup = ix.form(values, htid)?;
    let xid = x.xid()?;
    // Pages are locked child before parent, left before right, the
    // metapage last (nbtinsert.c).
    let mut pool = c.buffers.write(&c.io);
    let mut r = Rel {
        pool: &mut pool,
        c,
        ix,
        xid,
        top_xid: x.top_xid_if_any().unwrap_or(0),
    };
    // _bt_search_insert's target block, kept with the metapage's
    // allequalimage (stock's rd_amcache) when the tree was high enough for
    // the fast path; else the metapage
    let targets = x.target_blocks();
    let cached = targets.get_with(c, ix.loc);
    let (allequalimage, fastlevel) = match cached {
        Some((_, a)) => (a, BTREE_FASTPATH_MIN_LEVEL),
        None => {
            let m = r.meta()?;
            (m.allequalimage, m.fastlevel)
        }
    };
    let mut key = mkscankey(ix, &itup, allequalimage)?;
    let mut checkingunique = check_unique;
    if checkingunique {
        if key.anynullkeys {
            checkingunique = false;
        } else {
            key.scantid = None;
        }
    }
    let itemsz = maxalign(tuple_size(&itup));
    // _bt_search_insert: the rightmost leaf an earlier insert cached, if
    // the key goes on it, without descending; else forget it
    let mut fast = None;
    if let Some((tb, _)) = cached
        && tb < r.pool.nblocks(&c.smgr, ix.loc, Fork::Main)?
    {
        let p = r.lock_in_place(tb)?;
        if is_rightmost(&p[..])
            && is_leaf(&p[..])
            && !ignore(&p[..])
            && free_space(&p[..]) > itemsz
            && page::max_offset(&p[..]) >= P_HIKEY
            && compare(ix, &key, &p[..], P_HIKEY)? > 0
        {
            fast = Some((tb, None, Vec::new()));
        } else {
            r.unlock(tb)?;
            targets.forget(ix.loc);
        }
    }
    // (a descent's copy of the leaf, if it made one, for a unique check)
    let (blk, copy, stack) = match fast {
        Some(v) => v,
        None => loop {
            if let Some(d) = r.search(&key, true)? {
                break d;
            }
            if let Some(d) = r.new_root()? {
                break d;
            }
        },
    };
    let mut st = InsertState {
        itemsz,
        itup,
        key,
        blk,
        page: None,
        bounds_valid: false,
        low: 0,
        stricthigh: 0,
        postingoff: 0,
        conflict: None,
        own: None,
        writing: true,
        partial,
        unchanged,
        heap,
    };
    if checkingunique {
        // (the held leaf in place, or the copy a descent made)
        st.page = copy;
        if let Some((xwait, token)) = r.check_unique(&mut st, x, heap, dup)? {
            return Ok(Err((xwait, token, st.conflict.unwrap_or(htid))));
        }
        st.page = None;
        st.key.scantid = Some(htid);
    }
    let unique = st.conflict.is_none();
    // The first page the key could go on (only index page locks matter).
    crate::predicate::check_conflict_in(x, &ix.loc, None, Some(st.blk))?;
    let newitemoff = r.findinsertloc(&mut st, checkingunique, &stack)?;
    let InsertState {
        blk,
        itup,
        itemsz,
        postingoff,
        ..
    } = st;
    // _bt_insertonpg caches the rightmost leaf (not the root) it inserts
    // on without a split, once the tree is BTREE_FASTPATH_MIN_LEVEL high
    let p = r.held(blk)?;
    let cache = is_rightmost(p)
        && is_leaf(p)
        && opaque_flags(p) & BTP_ROOT == 0
        && free_space(p) >= itemsz
        && fastlevel >= BTREE_FASTPATH_MIN_LEVEL;
    r.insertonpg(
        blk, None, &stack, itup, itemsz, newitemoff, postingoff, false,
    )?;
    if cache {
        targets.set_with(c, ix.loc, blk, allequalimage);
    }
    Ok(Ok(unique))
}

/// The heap tuple a new entry with `values` would conflict with in a unique
/// index, if any (`check_exclusion_or_unique_constraint`, as ON CONFLICT
/// arbitration needs it): nothing is inserted. Keys with a NULL never
/// conflict unless the index is NULLS NOT DISTINCT.
/// A running transaction's equal key is waited for with `w` (then the
/// search starts over), or without one is an error. `found` sees each
/// row found, before any wait (`FormIndexDatum` of the existing row).
pub fn find_conflict(
    x: &Transaction,
    w: Option<&crate::lmgr::Wait>,
    ix: &BtIndex,
    heap: RelFileLocator,
    values: &[Option<Datum>],
    found: &mut dyn FnMut(Tid) -> Result<()>,
) -> Result<Option<Tid>> {
    find_other_with(x, w, ix, heap, values, None, found)
}

/// [`find_conflict`] for the entry already there for heap tuple `own`
/// (`UNIQUE_CHECK_EXISTING`, a deferred uniqueness check): another live
/// entry with an equal key.
pub fn find_other(
    x: &Transaction,
    w: Option<&crate::lmgr::Wait>,
    ix: &BtIndex,
    heap: RelFileLocator,
    values: &[Option<Datum>],
    own: Option<Tid>,
) -> Result<Option<Tid>> {
    find_other_with(x, w, ix, heap, values, own, &mut |_| Ok(()))
}

fn find_other_with(
    x: &Transaction,
    w: Option<&crate::lmgr::Wait>,
    ix: &BtIndex,
    heap: RelFileLocator,
    values: &[Option<Datum>],
    own: Option<Tid>,
    found: &mut dyn FnMut(Tid) -> Result<()>,
) -> Result<Option<Tid>> {
    loop {
        match find_once(x, ix, heap, values, own)? {
            Ok(hit) => {
                if let Some(t) = hit {
                    found(t)?;
                }
                return Ok(hit);
            }
            Err((xwait, token, htid)) => {
                found(htid)?;
                let Some(w) = w else {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "could not check a unique index against a row a concurrent transaction is changing: waiting for it is not supported yet"
                    ));
                };
                // check_exclusion_or_unique_constraint: XLTW_RecheckExclusionConstr
                let w = crate::lmgr::Wait {
                    rel: &ix.heap_name,
                    ..*w
                };
                wait_for(
                    x,
                    xwait,
                    token,
                    &w,
                    crate::lmgr::Oper::RecheckExclusion,
                    htid,
                )?;
            }
        }
    }
}

/// One [`find_other`] pass: `Err((xid, speculative token, its heap tid))`
/// when a running transaction's equal key has to be waited for first.
#[allow(clippy::type_complexity)]
fn find_once(
    x: &Transaction,
    ix: &BtIndex,
    heap: RelFileLocator,
    values: &[Option<Datum>],
    own: Option<Tid>,
) -> Result<Result<Option<Tid>, (TransactionId, u32, Tid)>> {
    let c = x.cluster();
    let itup = ix.form(values, (0, 0))?;
    let mut pool = c.buffers.share(&c.io);
    let mut r = Rel {
        pool: &mut pool,
        c,
        ix,
        xid: 0,
        top_xid: 0,
    };
    let meta = r.meta()?;
    let mut key = mkscankey(ix, &itup, meta.allequalimage)?;
    if key.anynullkeys {
        return Ok(Ok(None));
    }
    key.scantid = None;
    let Some((blk, page, _)) = r.search(&key, false)? else {
        return Ok(Ok(None));
    };
    let mut st = InsertState {
        itemsz: maxalign(tuple_size(&itup)),
        itup,
        key,
        blk,
        page,
        bounds_valid: false,
        low: 0,
        stricthigh: 0,
        postingoff: 0,
        conflict: None,
        own,
        writing: false,
        partial: false,
        unchanged: false,
        heap,
    };
    match r.check_unique(&mut st, x, heap, &|| {
        error!(sqlstate::UNIQUE_VIOLATION, "conflict")
    }) {
        Ok(None) => Ok(Ok(None)),
        Ok(Some((xwait, token))) => Ok(Err((xwait, token, st.conflict.unwrap_or((0, 0))))),
        Err(e) => st.conflict.map(|t| Ok(Some(t))).ok_or(e),
    }
}

/// `_bt_check_third_page`; `leaf` is also `needheaptidspace` (version 4:
/// only leaf tuples may need room for a pivot's heap TID).
pub(crate) fn check_third_page(ix: &BtIndex, leaf: bool, t: &[u8]) -> Result<()> {
    let itemsz = maxalign(tuple_size(t));
    if itemsz <= MAX_ITEM_SIZE || (!leaf && itemsz <= MAX_ITEM_SIZE_NO_HEAP_TID) {
        return Ok(());
    }
    if !leaf {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "cannot insert oversized tuple of size %zu on internal page of index \"%s\"",
            itemsz,
            &ix.name
        ));
    }
    let tid = heap_tid(t).unwrap_or((0, 0));
    let mut e = error!(
        sqlstate::PROGRAM_LIMIT_EXCEEDED,
        "index row size %zu exceeds btree version %u maximum %zu for index \"%s\"",
        itemsz,
        BTREE_VERSION,
        MAX_ITEM_SIZE,
        &ix.name
    )
    .detail(
        "Index row references tuple (%u,%u) in relation \"%s\".",
        errors::args![tid.0, tid.1 as u32, &ix.heap_name],
    )
    .hint(
        "Values larger than 1/3 of a buffer page cannot be indexed.\nConsider a function index of an MD5 hash of the value, or use full text indexing.",
        vec![],
    );
    e.table = Some(ix.heap_name.clone());
    e.constraint = Some(ix.name.clone());
    Err(e)
}

/// `_bt_swap_posting`: `newitem` takes `oposting`'s place at `postingoff`
/// and gets its max TID; returns the new posting list tuple.
pub(super) fn swap_posting(
    newitem: &mut [u8],
    oposting: &[u8],
    postingoff: usize,
) -> Result<Vec<u8>> {
    let n = nposting(oposting);
    if !(postingoff > 0 && postingoff < n) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "posting list tuple with %d items cannot be split at offset %d",
            n as i32,
            postingoff as i32
        ));
    }
    let mut np = oposting[..tuple_size(oposting)].to_vec();
    let base = posting_offset(&np);
    let at = base + postingoff * TID_SIZE;
    np.copy_within(at..base + (n - 1) * TID_SIZE, at + TID_SIZE);
    write_tid(&mut np, at, read_tid(newitem, 0));
    write_tid(newitem, 0, max_heap_tid(oposting));
    Ok(np)
}

/// `_bt_pgaddtup`: a downlink-only "minus infinity" item if
/// `newfirstdataitem`.
fn pgaddtup(p: &mut [u8], size: usize, t: &[u8], off: u16, newfirstdataitem: bool) -> bool {
    if newfirstdataitem {
        let mut tt = t[..ITUP_HDR].to_vec();
        set_t_info(&mut tt, ITUP_HDR as u16);
        set_natts(&mut tt, 0, false);
        return add_item(p, &tt, ITUP_HDR, off);
    }
    add_item(p, t, size, off)
}

impl Rel<'_> {
    /// `_bt_getroot` on an empty index for writing: a root leaf page,
    /// held for change; `None` if someone made the root meanwhile.
    fn new_root(&mut self) -> Result<Option<Descent>> {
        let mut mp = self.lock(BTREE_METAPAGE)?;
        let mut m = read_meta(&mp[..], &self.ix.name)?;
        if m.root != P_NONE {
            self.unlock(BTREE_METAPAGE)?;
            return Ok(None);
        }
        let (blk, mut p) = self.alloc()?;
        set_prev(&mut p[..], P_NONE);
        set_next(&mut p[..], P_NONE);
        set_flags(&mut p[..], BTP_LEAF | BTP_ROOT);
        set_level(&mut p[..], 0);
        set_cycleid(&mut p[..], 0);
        (m.root, m.level, m.fastroot, m.fastlevel) = (blk, 0, blk, 0);
        write_meta(&mut mp[..], &m);
        mp[META + 24..META + 28].copy_from_slice(&0u32.to_le_bytes());
        mp[META + 32..META + 40].copy_from_slice(&(-1.0f64).to_le_bytes());
        self.write(blk, &p[..])?;
        self.write(BTREE_METAPAGE, &mp[..])?;
        // _bt_getroot's XLOG_BTREE_NEWROOT: xl_btree_newroot {rootblk, level}
        let mut main = Vec::new();
        main.u32(blk).u32(0);
        let meta_flags = REGBUF_WILL_INIT | REGBUF_STANDARD;
        self.log(
            XLOG_BTREE_NEWROOT,
            main,
            vec![
                (0, blk, REGBUF_WILL_INIT, Vec::new()),
                (2, BTREE_METAPAGE, meta_flags, xlmeta(&mp[..])),
            ],
        )?;
        self.unlock(BTREE_METAPAGE)?;
        Ok(Some((blk, None, Vec::new())))
    }

    /// `_bt_binsrch_insert`: where on the leaf the new item goes, also
    /// saving the bounds of the equal keys for reuse.
    fn binsrch_insert(&mut self, st: &mut InsertState) -> Result<u16> {
        let ix = self.ix;
        let p: &[u8] = match &st.page {
            Some(p) => &p[..],
            None => &self.held(st.blk)?[..],
        };
        let (mut low, mut high) = if st.bounds_valid {
            (st.low, st.stricthigh)
        } else {
            (first_data_key(p), page::max_offset(p))
        };
        if high < low {
            st.low = 0;
            st.stricthigh = 0;
            st.bounds_valid = false;
            return Ok(low);
        }
        if !st.bounds_valid {
            // An append (ascending keys: serials, timestamps, COPY of
            // sorted data) goes after the last item: one compare instead of
            // the search, with the bounds the search would leave (no item
            // equal, so no posting list split).
            if compare(ix, &st.key, p, high)? >= 1 {
                st.low = high + 1;
                st.stricthigh = high + 1;
                st.bounds_valid = true;
                return Ok(high + 1);
            }
            high += 1;
        }
        let mut stricthigh = high;
        while high > low {
            let mid = low + (high - low) / 2;
            let result = compare(ix, &st.key, p, mid)?;
            if result >= 1 {
                low = mid + 1;
            } else {
                high = mid;
                if result != 0 {
                    stricthigh = high;
                }
            }
            if result == 0
                && let Some(scantid) = st.key.scantid
            {
                if st.postingoff != 0 {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "table tid from new index tuple (%u,%u) cannot find insert offset between offsets %u and %u of block %u in index \"%s\"",
                        scantid.0,
                        scantid.1 as u32,
                        low as u32,
                        stricthigh as u32,
                        st.blk,
                        &ix.name
                    ));
                }
                st.postingoff = binsrch_posting(&st.key, p, mid);
            }
        }
        st.low = low;
        st.stricthigh = stricthigh;
        st.bounds_valid = true;
        Ok(low)
    }

    /// The heap tuple at `tid` (or in its HOT chain) visible to a dirty
    /// snapshot (`table_index_fetch_tuple_check` with `SnapshotDirty`):
    /// its running inserter and deleter, its own tid, and the inserter's
    /// speculative insertion token if it has one (`speculativeToken`).
    /// None visible: whether every member of the chain is dead to every
    /// transaction (`all_dead`; `horizon` caches `GlobalVisTestFor`'s).
    #[allow(clippy::type_complexity)]
    fn fetch_dirty(
        &mut self,
        x: &Transaction,
        heap: RelFileLocator,
        (blk, off): Tid,
        horizon: &mut Option<TransactionId>,
    ) -> Result<Result<((Option<TransactionId>, Option<TransactionId>), Tid, u32), bool>> {
        let c = self.c;
        if blk >= self.pool.nblocks(&c.smgr, heap, Fork::Main)? {
            return Ok(Err(false));
        }
        // the HOT chain's tuples, read in place (no page copy); their
        // visibility is checked outside the frame's lock (hint bits)
        let chain = self.pool.read_with(&c.smgr, heap, Fork::Main, blk, |p| {
            let mut chain: Vec<(HeapTuple, u16)> = Vec::new();
            let max = if page::is_new(&p[..]) {
                0
            } else {
                page::max_offset(&p[..])
            };
            let mut off = off;
            if off == 0 || off > max {
                return Ok(chain);
            }
            let lp = page::item_id(&p[..], off);
            if lp.flags == page::LP_REDIRECT {
                off = lp.off;
            }
            let mut prev_xmax: Option<TransactionId> = None;
            for _ in 0..=max {
                if off == 0 || off > max {
                    break;
                }
                let lp = page::item_id(&p[..], off);
                let (s, l) = (lp.off as usize, lp.len as usize);
                if lp.flags != page::LP_NORMAL || s + l > BLCKSZ || l < heap::HEADER_LEN {
                    break;
                }
                let t = HeapTuple::parse(p[s..s + l].to_vec(), (blk, off), lp.off)?;
                if let Some(px) = prev_xmax
                    && (t.infomask2 & HEAP_ONLY_TUPLE == 0 || t.xmin != px)
                {
                    break;
                }
                let next = (t.infomask2 & HEAP_HOT_UPDATED != 0 && t.ctid.0 == blk)
                    .then_some((t.xmax, t.ctid.1));
                chain.push((t, off));
                let Some((xmax, o)) = next else { break };
                prev_xmax = Some(xmax);
                off = o;
            }
            Ok::<_, PgError>(chain)
        })??;
        for (t, off) in &chain {
            if let Some(v) = heap::satisfies_dirty(t, x)? {
                let spec = v.0.is_some() && t.ctid.1 == crate::heapam::SPEC_TOKEN_OFFSET;
                let token = if spec { t.ctid.0 } else { 0 };
                return Ok(Ok((v, (blk, *off), token)));
            }
        }
        // heap_hot_search_buffer's all_dead: HeapTupleIsSurelyDead each
        let oldest = *horizon.get_or_insert_with(|| c.removable_horizon(heap, self.top_xid));
        for (t, _) in &chain {
            if heap::satisfies_vacuum(t, c, oldest)? != heap::VacStatus::Dead {
                return Ok(Err(false));
            }
        }
        Ok(Err(true))
    }

    /// `_bt_check_unique` (`UNIQUE_CHECK_YES`): look at every entry with
    /// an equal key, on this page and to the right, for a live heap tuple.
    fn check_unique(
        &mut self,
        st: &mut InsertState,
        x: &Transaction,
        heap: RelFileLocator,
        dup: &dyn Fn() -> PgError,
    ) -> Result<Option<(TransactionId, u32)>> {
        let ix = self.ix;
        let mut offset = self.binsrch_insert(st)?;
        // The page being looked at: the insertion page (held in place, or
        // a copy), or one to its right.
        let mut nbuf: Option<Page> = None;
        macro_rules! page {
            () => {
                match (&nbuf, &st.page) {
                    (Some(n), _) | (None, Some(n)) => &n[..],
                    (None, None) => &self.held(st.blk)?[..],
                }
            };
        }
        let mut maxoff = page::max_offset(page!());
        let mut inposting = false;
        let mut curposti = 0usize;
        let mut curitup: Vec<u8> = Vec::new();
        // entries found dead to all on the insertion page, marked LP_DEAD
        // at the end (stock marks those on later pages too)
        let (mut horizon, mut killed, mut prevalldead) = (None, Vec::new(), true);
        loop {
            if offset <= maxoff {
                let p: &[u8] = page!();
                if nbuf.is_none() && offset == st.stricthigh {
                    break;
                }
                if inposting || !item_is_dead(p, offset) {
                    if !inposting {
                        if compare(ix, &st.key, p, offset)? != 0 {
                            break;
                        }
                        curitup = item(p, offset).to_vec();
                    }
                    let htid = if !is_posting(&curitup) {
                        read_tid(&curitup, 0)
                    } else if !inposting {
                        inposting = true;
                        prevalldead = true;
                        curposti = 0;
                        posting_tid(&curitup, 0)
                    } else {
                        posting_tid(&curitup, curposti)
                    };
                    let found = if Some(htid) == st.own {
                        Err(false)
                    } else {
                        self.fetch_dirty(x, heap, htid, &mut horizon)?
                    };
                    let all_dead = matches!(found, Err(true));
                    if all_dead
                        && nbuf.is_none()
                        && st.writing
                        && (!inposting || (prevalldead && curposti + 1 == nposting(&curitup)))
                    {
                        killed.push(offset);
                    }
                    if !all_dead && inposting {
                        prevalldead = false;
                    }
                    if let Ok(((xmin, xmax), at, token)) = found
                        && Some(at) != st.own
                    {
                        // (the live member of a HOT chain: ON CONFLICT
                        // locks and updates that one)
                        st.conflict = Some(at);
                        if st.partial {
                            // a possible conflict, for the caller to check
                            return Ok(None);
                        }
                        if let Some(xwait) = xmin.or(xmax) {
                            // The caller waits for it and starts over.
                            return Ok(Some((xwait, token)));
                        }
                        // ponytail: no SnapshotSelf recheck of our own new
                        // row (only a trigger could have deleted it).
                        // SSI conflicts this violation would mask come first.
                        if st.writing {
                            crate::predicate::check_conflict_in(
                                x,
                                &self.ix.loc,
                                None,
                                Some(st.blk),
                            )?;
                        }
                        return Err(dup());
                    }
                }
            }
            if inposting && curposti + 1 < nposting(&curitup) {
                curposti += 1;
                continue;
            } else if offset < maxoff {
                curposti = 0;
                inposting = false;
                offset += 1;
            } else {
                let p: &[u8] = page!();
                if is_rightmost(p) || compare(ix, &st.key, p, P_HIKEY)? != 0 {
                    break;
                }
                let mut nblk = opaque_next(p);
                let mut np;
                loop {
                    np = self.read(nblk)?;
                    if !ignore(&np[..]) {
                        break;
                    }
                    if is_rightmost(&np[..]) {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "fell off the end of index \"%s\"", &self.ix.name
                        ));
                    }
                    nblk = opaque_next(&np[..]);
                }
                curposti = 0;
                inposting = false;
                maxoff = page::max_offset(&np[..]);
                offset = first_data_key(&np[..]);
                nbuf = Some(np);
            }
        }
        if !killed.is_empty() {
            // a hint (MarkBufferDirtyHint): no record
            let (c, loc) = (self.c, self.ix.loc);
            (c.buffers).hint_held(self.pool, loc, Fork::Main, st.blk, true, |p| {
                for &off in &killed {
                    set_item_flags(p, off, page::LP_DEAD);
                }
                let f = opaque_flags(p);
                set_flags(p, f | BTP_HAS_GARBAGE);
                true
            })?;
        }
        Ok(None)
    }

    /// `_bt_stepright`: the right sibling locked before the current page
    /// is let go.
    fn stepright(&mut self, st: &mut InsertState, stack: &[(u32, u16)]) -> Result<()> {
        let mut rblk = opaque_next(self.held(st.blk)?);
        loop {
            let p = self.lock_in_place(rblk)?;
            let (flags, rightmost, next) = (opaque_flags(p), is_rightmost(p), opaque_next(p));
            if flags & BTP_INCOMPLETE_SPLIT != 0 {
                self.finish_split(rblk, stack)?;
                continue;
            }
            if !ignore(p) {
                self.unlock(st.blk)?;
                st.blk = rblk;
                st.bounds_valid = false;
                return Ok(());
            }
            if rightmost {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "fell off the end of index \"%s\"", &self.ix.name
                ));
            }
            self.unlock(rblk)?;
            rblk = next;
        }
    }

    /// `_bt_findinsertloc`.
    fn findinsertloc(
        &mut self,
        st: &mut InsertState,
        checkingunique: bool,
        stack: &[(u32, u16)],
    ) -> Result<u16> {
        if st.itemsz > MAX_ITEM_SIZE {
            check_third_page(self.ix, true, &st.itup)?;
        }
        let mut uniquedup = false;
        if checkingunique {
            if st.low < st.stricthigh {
                uniquedup = true;
            }
            let ix = self.ix;
            loop {
                let p = self.held(st.blk)?;
                if st.bounds_valid
                    && st.low <= st.stricthigh
                    && st.stricthigh <= page::max_offset(p)
                {
                    break;
                }
                if is_rightmost(p) || compare(ix, &st.key, p, P_HIKEY)? <= 0 {
                    break;
                }
                self.stepright(st, stack)?;
                uniquedup = true;
            }
        }
        if free_space(self.held(st.blk)?) < st.itemsz {
            self.delete_or_dedup(st, false, checkingunique, uniquedup)?;
        }
        let mut newitemoff = self.binsrch_insert(st)?;
        if st.postingoff == -1 {
            self.delete_or_dedup(st, true, false, false)?;
            st.postingoff = 0;
            newitemoff = self.binsrch_insert(st)?;
        }
        Ok(newitemoff)
    }

    /// `_bt_delete_or_dedup_one_page`: LP_DEAD items go (with other dead
    /// entries of their heap blocks), then old versions (bottom-up), then
    /// deduplication, until the new item fits.
    fn delete_or_dedup(
        &mut self,
        st: &mut InsertState,
        simpleonly: bool,
        checkingunique: bool,
        mut uniquedup: bool,
    ) -> Result<()> {
        let p = self.held(st.blk)?;
        let dead: Vec<u16> = (first_data_key(p)..=page::max_offset(p))
            .filter(|&o| item_is_dead(p, o))
            .collect();
        let (hloc, top) = (st.heap, self.top_xid);
        let heap = |c: &Cluster| super::delete::HeapRef {
            loc: hloc,
            horizon: c.removable_horizon(hloc, top),
        };
        // The deletion passes work on a copy, written back with each
        // pass's record (rare); deduplication alone changes the page in place.
        let mut copy: Option<Page> = None;
        if !dead.is_empty() {
            let page = copy.insert(self.read(st.blk)?);
            let h = heap(self.c);
            super::delete::simpledel_pass(self, st.blk, &mut page[..], &h, &dead, &st.itup)?;
            st.bounds_valid = false;
            if free_space(&page[..]) >= st.itemsz {
                return Ok(());
            }
            uniquedup = true;
        }
        if simpleonly || (checkingunique && !uniquedup) {
            return Ok(());
        }
        st.bounds_valid = false;
        let bottomup = st.unchanged || uniquedup;
        if bottomup {
            let page = match &mut copy {
                Some(p) => p,
                None => copy.insert(self.read(st.blk)?),
            };
            let h = heap(self.c);
            if super::delete::bottomupdel_pass(self, st.blk, &mut page[..], &h, st.itemsz)? {
                return Ok(());
            }
        }
        if !self.ix.deduplicate || !st.key.allequalimage {
            return Ok(());
        }
        let intervals = match &mut copy {
            Some(page) => {
                let iv = dedup_pass(self.ix, &mut page[..], &st.itup, st.itemsz, bottomup)?;
                if iv.is_some() {
                    self.write(st.blk, &page[..])?;
                }
                iv
            }
            None => {
                // in place: an unchanged page is no unlogged change
                let (ix, loc) = (self.ix, self.ix.loc);
                let before = self.pool.has_unlogged(loc, Fork::Main, st.blk);
                let page = self.held_mut(st.blk)?;
                let iv = dedup_pass(ix, &mut page[..], &st.itup, st.itemsz, bottomup)?;
                if iv.is_none() && !before {
                    self.pool.skip_wal(loc, Fork::Main, st.blk);
                }
                iv
            }
        };
        if let Some(intervals) = intervals {
            // xl_btree_dedup {nintervals}; the intervals (baseoff, nitems)
            // on the page's block
            let mut main = Vec::new();
            main.u16(intervals.len() as u16);
            let mut data = Vec::new();
            for (baseoff, nitems) in intervals {
                data.u16(baseoff).u16(nitems);
            }
            let blocks = vec![(0, st.blk, REGBUF_STANDARD, data)];
            self.log(XLOG_BTREE_DEDUP, main, blocks)?;
        }
        Ok(())
    }

    /// `_bt_insertonpg`: put `itup` at `newitemoff` on page `blk`,
    /// splitting it if it doesn't fit. Above the leaves, `cbuf` is the
    /// child whose split this finishes. `blk` and `cbuf` are held for
    /// change, and let go by the end. Without a split the page changes in
    /// place, and the record carries only the new item.
    #[allow(clippy::too_many_arguments)]
    fn insertonpg(
        &mut self,
        blk: u32,
        cbuf: Option<u32>,
        stack: &[(u32, u16)],
        mut itup: Vec<u8>,
        itemsz: usize,
        mut newitemoff: u16,
        postingoff: i32,
        split_only_page: bool,
    ) -> Result<()> {
        let p = self.held(blk)?;
        let isroot = opaque_flags(p) & BTP_ROOT != 0;
        let isonly = is_leftmost(p) && is_rightmost(p);
        let (level, fits) = (opaque_level(p), free_space(p) >= itemsz);
        let mut origitup = None;
        let mut nposting = None;
        if postingoff != 0 {
            let oposting = item(p, newitemoff);
            if !is_posting(oposting) || item_is_dead(p, newitemoff) {
                let t = read_tid(&itup, 0);
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "table tid from new index tuple (%u,%u) overlaps with invalid duplicate tuple at offset %u of block %u in index \"%s\"",
                    t.0,
                    t.1 as u32,
                    newitemoff as u32,
                    blk,
                    &self.ix.name
                ));
            }
            origitup = Some(itup.clone());
            nposting = Some(swap_posting(&mut itup, oposting, postingoff as usize)?);
            newitemoff += 1;
        }
        if !fits {
            // (splits work on a copy)
            let page = self.read(blk)?;
            let rblk = self.split(
                blk,
                &page[..],
                cbuf,
                newitemoff,
                itemsz,
                &itup,
                origitup.as_deref().map(|o| (o, postingoff)),
                nposting.as_deref(),
            )?;
            crate::predicate::page_split(self.c, &self.ix.loc, blk, rblk);
            return self.insert_parent(blk, rblk, stack, isroot, isonly);
        }
        let force = self.unlogged(blk);
        let cforce = cbuf.map(|c| self.unlogged(c));
        let mut meta = None;
        if split_only_page {
            let mut mp = self.lock(BTREE_METAPAGE)?;
            let mut m = read_meta(&mp[..], &self.ix.name)?;
            if m.fastlevel < level {
                m.fastroot = blk;
                m.fastlevel = level;
                write_meta(&mut mp[..], &m);
                self.write(BTREE_METAPAGE, &mp[..])?;
                meta = Some(xlmeta(&mp[..]));
            } else {
                self.unlock(BTREE_METAPAGE)?;
            }
        }
        // START_CRIT_SECTION: the page changes in place, logged below
        let page = self.held_mut(blk)?;
        if let Some(np) = &nposting {
            let id = page::item_id(&page[..], newitemoff - 1);
            let at = id.off as usize;
            page[at..at + np.len()].copy_from_slice(np);
        }
        if !add_item(&mut page[..], &itup, itemsz, newitemoff) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "failed to add new item to block %u in index \"%s\"", blk, &self.ix.name
            ));
        }
        if let Some(c) = cbuf {
            self.clear_incomplete_split(c)?;
        }
        // xl_btree_insert {offnum}; the new item (or postingoff and the
        // original item) on the page's block.
        let main = newitemoff.to_le_bytes().to_vec();
        let (info, data) = match (origitup, cbuf) {
            (Some(o), _) => {
                let mut data = Vec::with_capacity(2 + tuple_size(&o));
                data.u16(postingoff as u16);
                data.extend_from_slice(&o[..tuple_size(&o)]);
                (XLOG_BTREE_INSERT_POST, data)
            }
            (None, c) => {
                let info = match c {
                    None => XLOG_BTREE_INSERT_LEAF,
                    Some(_) if meta.is_some() => XLOG_BTREE_INSERT_META,
                    Some(_) => XLOG_BTREE_INSERT_UPPER,
                };
                // (the item itself is the data: no copy)
                itup.truncate(tuple_size(&itup));
                (info, itup)
            }
        };
        let child = cbuf
            .zip(cforce)
            .map(|(c, f)| (1, c, REGBUF_STANDARD | f, Vec::new()));
        let has_meta = meta.is_some();
        let meta = meta.map(|m| (2, BTREE_METAPAGE, REGBUF_WILL_INIT | REGBUF_STANDARD, m));
        let blocks = std::iter::once((0, blk, REGBUF_STANDARD | force, data));
        self.log(info, main, blocks.chain(child).chain(meta))?;
        if has_meta {
            self.unlock(BTREE_METAPAGE)?;
        }
        if let Some(c) = cbuf {
            self.unlock(c)?;
        }
        self.unlock(blk)
    }

    fn clear_incomplete_split(&mut self, blk: u32) -> Result<()> {
        let mut cp = self.read(blk)?;
        let f = opaque_flags(&cp[..]);
        set_flags(&mut cp[..], f & !BTP_INCOMPLETE_SPLIT);
        self.write(blk, &cp[..])
    }

    /// `_bt_split`: move the upper part of page `blk` (with the new item)
    /// to a new right sibling; returns the new page's block. The old
    /// right sibling is locked after both halves (left to right) and let
    /// go after, with `cbuf`; the two halves stay held.
    #[allow(clippy::too_many_arguments)]
    fn split(
        &mut self,
        origblk: u32,
        origpage: &[u8],
        cbuf: Option<u32>,
        newitemoff: u16,
        newitemsz: usize,
        newitem: &[u8],
        orignewitem: Option<(&[u8], i32)>,
        nposting: Option<&[u8]>,
    ) -> Result<u32> {
        let ix = self.ix;
        let posting_split = orignewitem.is_some();
        let force = self.unlogged(origblk);
        let sforce = if is_rightmost(origpage) {
            0
        } else {
            self.unlogged(opaque_next(origpage))
        };
        let cforce = cbuf.map(|c| self.unlogged(c));
        let isleaf = is_leaf(origpage);
        let isrightmost = is_rightmost(origpage);
        let maxoff = page::max_offset(origpage);
        let oflags = opaque_flags(origpage);
        let (firstrightoff, newitemonleft) =
            findsplitloc(ix, origpage, newitemoff, newitemsz, newitem)?;
        let mut left = new_page();
        pageinit(&mut left[..]);
        set_flags(
            &mut left[..],
            oflags & !(BTP_ROOT | BTP_SPLIT_END | BTP_HAS_GARBAGE) | BTP_INCOMPLETE_SPLIT,
        );
        set_prev(&mut left[..], opaque_prev(origpage));
        set_level(&mut left[..], opaque_level(origpage));
        left[0..8].copy_from_slice(&origpage[0..8]); // PageSetLSN
        let origpagepostingoff = if posting_split { newitemoff - 1 } else { 0 };
        let orig_item = |off: u16| -> &[u8] {
            match nposting {
                Some(np) if off == origpagepostingoff => np,
                _ => item(origpage, off),
            }
        };
        let (firstright, frsz) = if !newitemonleft && newitemoff == firstrightoff {
            (newitem, newitemsz)
        } else {
            let len = page::item_id(origpage, firstrightoff).len as usize;
            (orig_item(firstrightoff), len)
        };
        let (hikey, hisz) = if isleaf {
            let lastleft = if newitemonleft && newitemoff == firstrightoff {
                newitem
            } else {
                orig_item(firstrightoff - 1)
            };
            let h = truncate(ix, lastleft, firstright)?;
            let n = tuple_size(&h);
            (h, n)
        } else {
            (firstright.to_vec(), frsz)
        };
        if !add_item(&mut left[..], &hikey, hisz, P_HIKEY) {
            return Err(self.split_failed("failed to add high key to the left sibling", origblk));
        }
        let mut afterleftoff = P_FIRSTKEY;
        let (rblk, mut right) = self.alloc()?;
        set_next(&mut left[..], rblk);
        let cycleid = self.c.btree_vacuum.cycleid(ix.loc);
        set_cycleid(&mut left[..], cycleid);
        set_flags(
            &mut right[..],
            oflags & !(BTP_ROOT | BTP_SPLIT_END | BTP_HAS_GARBAGE),
        );
        set_prev(&mut right[..], origblk);
        set_next(&mut right[..], opaque_next(origpage));
        set_level(&mut right[..], opaque_level(origpage));
        set_cycleid(&mut right[..], cycleid);
        let mut afterrightoff = P_HIKEY;
        if !isrightmost {
            let id = page::item_id(origpage, P_HIKEY);
            if !add_item(
                &mut right[..],
                item(origpage, P_HIKEY),
                id.len as usize,
                afterrightoff,
            ) {
                return Err(
                    self.split_failed("failed to add high key to the right sibling", origblk)
                );
            }
            afterrightoff += 1;
        }
        let minusinfoff = if isleaf { 0 } else { afterrightoff };
        let mut i = first_data_key(origpage);
        while i <= maxoff {
            let itemsz = page::item_id(origpage, i).len as usize;
            let dataitem = orig_item(i);
            if i == newitemoff {
                if newitemonleft {
                    if !pgaddtup(&mut left[..], newitemsz, newitem, afterleftoff, false) {
                        return Err(self
                            .split_failed("failed to add new item to the left sibling", origblk));
                    }
                    afterleftoff += 1;
                } else {
                    if !pgaddtup(
                        &mut right[..],
                        newitemsz,
                        newitem,
                        afterrightoff,
                        afterrightoff == minusinfoff,
                    ) {
                        return Err(self
                            .split_failed("failed to add new item to the right sibling", origblk));
                    }
                    afterrightoff += 1;
                }
            }
            if i < firstrightoff {
                if !pgaddtup(&mut left[..], itemsz, dataitem, afterleftoff, false) {
                    return Err(
                        self.split_failed("failed to add old item to the left sibling", origblk)
                    );
                }
                afterleftoff += 1;
            } else {
                if !pgaddtup(
                    &mut right[..],
                    itemsz,
                    dataitem,
                    afterrightoff,
                    afterrightoff == minusinfoff,
                ) {
                    return Err(
                        self.split_failed("failed to add old item to the right sibling", origblk)
                    );
                }
                afterrightoff += 1;
            }
            i += 1;
        }
        if i <= newitemoff
            && !pgaddtup(
                &mut right[..],
                newitemsz,
                newitem,
                afterrightoff,
                afterrightoff == minusinfoff,
            )
        {
            return Err(self.split_failed("failed to add new item to the right sibling", origblk));
        }
        let mut sib = None;
        if !isrightmost {
            let sblk = opaque_next(origpage);
            let sp = self.lock(sblk)?;
            if opaque_prev(&sp[..]) != origblk {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "right sibling's left-link doesn't match: block %u links to %u instead of expected %u in index \"%s\"",
                    sblk,
                    opaque_prev(&sp[..]),
                    origblk,
                    &ix.name
                ));
            }
            // A right sibling of another cycle holds nothing that was on
            // the original page when the VACUUM started.
            if cycleid_of(&sp[..]) != cycleid {
                let f = opaque_flags(&right[..]);
                set_flags(&mut right[..], f | BTP_SPLIT_END);
            }
            sib = Some((sblk, sp));
        }
        self.write(origblk, &left[..])?;
        self.write(rblk, &right[..])?;
        let sblk = sib.as_ref().map(|s| s.0);
        if let Some((sblk, mut sp)) = sib {
            set_prev(&mut sp[..], rblk);
            self.write(sblk, &sp[..])?;
        }
        if let Some(c) = cbuf {
            self.clear_incomplete_split(c)?;
        }
        // xl_btree_split {level, firstrightoff, newitemoff, postingoff}
        let postingoff = match orignewitem {
            Some((_, off)) if origpagepostingoff < firstrightoff => off,
            _ => 0,
        };
        let mut main = Vec::new();
        (main.u32(opaque_level(origpage)))
            .u16(firstrightoff)
            .u16(newitemoff)
            .u16(postingoff as u16);
        let mut left_data = Vec::new();
        if newitemonleft && postingoff == 0 {
            left_data.extend_from_slice(&padded(newitem, newitemsz));
        } else if postingoff != 0 {
            left_data.extend_from_slice(&padded(orignewitem.unwrap().0, newitemsz));
        }
        // The left page's new high key, MAXALIGNed.
        let hk = page::item_id(&left[..], P_HIKEY);
        let at = hk.off as usize;
        left_data.extend_from_slice(&left[at..at + maxalign(hk.len as usize)]);
        let mut blocks = vec![
            (0, origblk, REGBUF_STANDARD | force, left_data),
            (1, rblk, REGBUF_WILL_INIT, tuple_area(&right[..])),
        ];
        if let Some(s) = sblk {
            blocks.push((2, s, REGBUF_STANDARD | sforce, Vec::new()));
        }
        if let (Some(c), Some(f)) = (cbuf, cforce) {
            blocks.push((3, c, REGBUF_STANDARD | f, Vec::new()));
        }
        let info = if newitemonleft {
            XLOG_BTREE_SPLIT_L
        } else {
            XLOG_BTREE_SPLIT_R
        };
        self.log(info, main, blocks)?;
        if let Some(s) = sblk {
            self.unlock(s)?;
        }
        if let Some(c) = cbuf {
            self.unlock(c)?;
        }
        Ok(rblk)
    }

    fn split_failed(&self, what: &'static str, blk: u32) -> PgError {
        let _ = what;
        error!(
            sqlstate::INTERNAL_ERROR,
            "failed to add item to the index page while splitting block %u of index \"%s\"",
            blk,
            &self.ix.name
        )
    }

    /// `_bt_insert_parent`: the downlink to the new right page `rblk`.
    /// Both halves are held for change: the parent is locked before they
    /// are let go (the right one first).
    fn insert_parent(
        &mut self,
        lblk: u32,
        rblk: u32,
        stack: &[(u32, u16)],
        isroot: bool,
        isonly: bool,
    ) -> Result<()> {
        if isroot {
            self.newlevel(lblk, rblk)?;
            self.unlock(rblk)?;
            return self.unlock(lblk);
        }
        let lp = self.read(lblk)?;
        let fake;
        let stack = if stack.is_empty() {
            // The fast root split, and it's not the true root.
            fake = [(self.get_endpoint(opaque_level(&lp[..]) + 1)?, 0)];
            &fake[..]
        } else {
            stack
        };
        let mut new_item = item(&lp[..], P_HIKEY).to_vec();
        set_downlink(&mut new_item, rblk);
        let (pblk, poff) = *stack.last().unwrap();
        let parents = &stack[..stack.len() - 1];
        let Some((pblk, poff, pp)) = self.getstackbuf(pblk, poff, lblk, parents)? else {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "failed to re-find parent key in index \"%s\" for split pages %u/%u",
                &self.ix.name,
                lblk,
                rblk
            ));
        };
        self.unlock(rblk)?;
        drop(pp);
        let sz = maxalign(tuple_size(&new_item));
        self.insertonpg(pblk, Some(lblk), parents, new_item, sz, poff + 1, 0, isonly)
    }

    /// `_bt_get_endpoint(rel, level, false)`: the leftmost page on `level`.
    fn get_endpoint(&self, level: u32) -> Result<u32> {
        let m = self.meta()?;
        let mut blk = m.root;
        loop {
            let mut p = self.read(blk)?;
            while ignore(&p[..]) && !is_rightmost(&p[..]) {
                blk = opaque_next(&p[..]);
                p = self.read(blk)?;
            }
            if opaque_level(&p[..]) == level {
                return Ok(blk);
            }
            if is_leaf(&p[..]) || opaque_level(&p[..]) < level {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "btree level %u not found in index \"%s\"", level, &self.ix.name
                ));
            }
            blk = downlink(item(&p[..], first_data_key(&p[..])));
        }
    }

    /// `_bt_finish_split`: insert the missing downlink to the right half
    /// of the split of page `lblk` a crash left (`stack`: the path to
    /// `lblk`'s parent, empty at the top of a descent). `lblk` is held
    /// for change, and let go by the end.
    pub(super) fn finish_split(&mut self, lblk: u32, stack: &[(u32, u16)]) -> Result<()> {
        let lp = self.read(lblk)?;
        let rblk = opaque_next(&lp[..]);
        let rp = self.lock(rblk)?;
        let wasroot = stack.is_empty() && self.meta()?.root == lblk;
        let wasonly = is_leftmost(&lp[..]) && is_rightmost(&rp[..]);
        self.insert_parent(lblk, rblk, stack, wasroot, wasonly)
    }

    /// `_bt_getstackbuf`: the parent page holding the downlink to `child`,
    /// near offset `start` of page `blk` or to its right; splits of these
    /// pages a crash left are finished first (`parents`: the path to
    /// `blk`'s parent). The page found is held for change; the others
    /// are let go before their right siblings are locked.
    pub(super) fn getstackbuf(
        &mut self,
        mut blk: u32,
        mut start: u16,
        child: u32,
        parents: &[(u32, u16)],
    ) -> Result<Option<(u32, u16, Page)>> {
        loop {
            let p = self.lock(blk)?;
            if opaque_flags(&p[..]) & BTP_INCOMPLETE_SPLIT != 0 {
                self.finish_split(blk, parents)?;
                continue;
            }
            if !ignore(&p[..]) {
                let minoff = first_data_key(&p[..]);
                let maxoff = page::max_offset(&p[..]);
                if start < minoff {
                    start = minoff;
                }
                if start > maxoff {
                    start = maxoff + 1;
                }
                for off in start..=maxoff {
                    if downlink(item(&p[..], off)) == child {
                        return Ok(Some((blk, off, p)));
                    }
                }
                let mut off = start;
                while off > minoff {
                    off -= 1;
                    if downlink(item(&p[..], off)) == child {
                        return Ok(Some((blk, off, p)));
                    }
                }
            }
            self.unlock(blk)?;
            if is_rightmost(&p[..]) {
                return Ok(None);
            }
            blk = opaque_next(&p[..]);
            start = 0;
        }
    }

    /// `_bt_newlevel`: a new root above the split pages (held for
    /// change, and kept); the metapage locked last.
    fn newlevel(&mut self, lblk: u32, rblk: u32) -> Result<()> {
        let lforce = self.unlogged(lblk);
        let mut lp = self.read(lblk)?;
        let (rootblk, mut root) = self.alloc()?;
        let mut mp = self.lock(BTREE_METAPAGE)?;
        let mut m = read_meta(&mp[..], &self.ix.name)?;
        let mut left_item = vec![0u8; ITUP_HDR];
        set_t_info(&mut left_item, ITUP_HDR as u16);
        set_downlink(&mut left_item, lblk);
        set_natts(&mut left_item, 0, false);
        let hid = page::item_id(&lp[..], P_HIKEY);
        let mut right_item = item(&lp[..], P_HIKEY).to_vec();
        set_downlink(&mut right_item, rblk);
        let level = opaque_level(&lp[..]) + 1;
        set_prev(&mut root[..], P_NONE);
        set_next(&mut root[..], P_NONE);
        set_flags(&mut root[..], BTP_ROOT);
        set_level(&mut root[..], level);
        set_cycleid(&mut root[..], 0);
        (m.root, m.level, m.fastroot, m.fastlevel) = (rootblk, level, rootblk, level);
        write_meta(&mut mp[..], &m);
        if !add_item(&mut root[..], &left_item, ITUP_HDR, P_HIKEY)
            || !add_item(&mut root[..], &right_item, hid.len as usize, P_FIRSTKEY)
        {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "failed to add leftkey to new root page while splitting block %u of index \"%s\"",
                lblk,
                &self.ix.name
            ));
        }
        let f = opaque_flags(&lp[..]);
        set_flags(&mut lp[..], f & !BTP_INCOMPLETE_SPLIT);
        self.write(lblk, &lp[..])?;
        self.write(rootblk, &root[..])?;
        self.write(BTREE_METAPAGE, &mp[..])?;
        // _bt_newroot's XLOG_BTREE_NEWROOT: xl_btree_newroot {rootblk, level}
        let mut main = Vec::new();
        main.u32(rootblk).u32(level);
        self.log(
            XLOG_BTREE_NEWROOT,
            main,
            vec![
                (0, rootblk, REGBUF_WILL_INIT, tuple_area(&root[..])),
                (1, lblk, REGBUF_STANDARD | lforce, Vec::new()),
                (
                    2,
                    BTREE_METAPAGE,
                    REGBUF_WILL_INIT | REGBUF_STANDARD,
                    xlmeta(&mp[..]),
                ),
            ],
        )?;
        self.unlock(BTREE_METAPAGE)?;
        self.unlock(rootblk)
    }
}

/// `_bt_binsrch_posting`: where `scantid` goes in the posting list at
/// `off` (0 if it isn't one, -1 if it's LP_DEAD).
fn binsrch_posting(key: &ScanInsert, p: &[u8], off: u16) -> i32 {
    let t = item(p, off);
    if !is_posting(t) {
        return 0;
    }
    if item_is_dead(p, off) {
        return -1;
    }
    let scantid = key.scantid.unwrap();
    let (mut low, mut high) = (0usize, nposting(t));
    while high > low {
        let mid = low + (high - low) / 2;
        match scantid.cmp(&posting_tid(t, mid)) {
            std::cmp::Ordering::Greater => low = mid + 1,
            std::cmp::Ordering::Less => high = mid,
            std::cmp::Ordering::Equal => return mid as i32,
        }
    }
    low as i32
}

/// `BTDedupStateData`.
pub(crate) struct Dedup {
    pub deduplicate: bool,
    pub nmaxitems: usize,
    pub maxpostingsize: usize,
    pub base: Vec<u8>,
    pub basetupsize: usize,
    /// The pending heap TIDs as stored (`ItemPointerData`s), copied in and
    /// out of posting lists as they are.
    pub htids: Vec<u8>,
    pub nitems: usize,
    pub phystupsize: usize,
    pub nintervals: usize,
    /// The posting list [`Self::finish_pending`] forms (its room reused).
    posting: Vec<u8>,
}

impl Dedup {
    pub fn new(maxpostingsize: usize) -> Dedup {
        Dedup {
            deduplicate: true,
            nmaxitems: 0,
            maxpostingsize,
            base: Vec::new(),
            basetupsize: 0,
            htids: Vec::new(),
            nitems: 0,
            phystupsize: 0,
            nintervals: 0,
            posting: Vec::new(),
        }
    }

    /// The number of pending heap TIDs.
    pub fn nhtids(&self) -> usize {
        self.htids.len() / TID_SIZE
    }

    /// `_bt_dedup_start_pending`.
    pub fn start_pending(&mut self, base: &[u8]) {
        self.htids.clear();
        push_heap_tid_bytes(base, &mut self.htids);
        self.basetupsize = if is_posting(base) {
            posting_offset(base)
        } else {
            tuple_size(base)
        };
        self.nitems = 1;
        self.base.clear();
        self.base.extend_from_slice(&base[..tuple_size(base)]);
        self.phystupsize = maxalign(tuple_size(base)) + ITEMID;
    }

    /// `_bt_dedup_save_htid`.
    pub fn save_htid(&mut self, t: &[u8]) -> bool {
        let ntids = if is_posting(t) { nposting(t) } else { 1 };
        let merged = maxalign(self.basetupsize + (self.nhtids() + ntids) * TID_SIZE);
        if merged > self.maxpostingsize {
            if self.nhtids() > 50 {
                self.nmaxitems += 1;
            }
            return false;
        }
        self.nitems += 1;
        push_heap_tid_bytes(t, &mut self.htids);
        self.phystupsize += maxalign(tuple_size(t)) + ITEMID;
        true
    }

    /// The pending items as one posting list (`_bt_form_posting`), in a
    /// buffer reused from one call to the next.
    pub(crate) fn form_posting(&mut self) -> &[u8] {
        form_posting_into(&self.base, &self.htids, &mut self.posting);
        &self.posting
    }

    /// `_bt_dedup_finish_pending`: add the pending item to `newpage`.
    pub(crate) fn finish_pending(&mut self, newpage: &mut [u8]) -> Result<usize> {
        let off = page::max_offset(newpage) + 1;
        let saving = if self.nitems == 1 {
            let n = tuple_size(&self.base);
            if !add_item(newpage, &self.base, n, off) {
                return Err(dedup_failed());
            }
            0
        } else {
            let fin = self.form_posting();
            let n = tuple_size(fin);
            if !add_item(newpage, fin, n, off) {
                return Err(dedup_failed());
            }
            self.nintervals += 1;
            self.phystupsize - (n + ITEMID)
        };
        self.htids.clear();
        self.nitems = 0;
        self.phystupsize = 0;
        Ok(saving)
    }
}

fn dedup_failed() -> PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "deduplication failed to add tuple to page"
    )
}

/// `_bt_dedup_pass`: merge duplicates on a full leaf page into posting
/// lists. The merged intervals (`BTDedupInterval` baseoff, nitems) if the
/// page changed.
fn dedup_pass(
    ix: &BtIndex,
    page: &mut [u8],
    newitem: &[u8],
    newitemsz: usize,
    bottomupdedup: bool,
) -> Result<Option<Vec<(u16, u16)>>> {
    let newitemsz = newitemsz + ITEMID;
    let nkeyatts = ix.nkeyatts();
    let mut st = Dedup::new((MAX_ITEM_SIZE / 2).min(INDEX_SIZE_MASK as usize));
    let minoff = first_data_key(page);
    let maxoff = page::max_offset(page);
    let mut singlevalstrat = !bottomupdedup && do_singleval(ix, page, minoff, newitem)?;
    let mut newpage = new_page();
    pageinit(&mut newpage[..]);
    newpage[SPECIAL..].copy_from_slice(&page[SPECIAL..]);
    newpage[0..8].copy_from_slice(&page[0..8]);
    if !is_rightmost(page) {
        let id = page::item_id(page, P_HIKEY);
        if !add_item(
            &mut newpage[..],
            item(page, P_HIKEY),
            id.len as usize,
            P_HIKEY,
        ) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "deduplication failed to add highkey"
            ));
        }
    }
    let mut intervals = Vec::new();
    let mut baseoff = minoff;
    for off in minoff..=maxoff {
        let t = item(page, off);
        if off == minoff {
            st.start_pending(t);
        } else if st.deduplicate && keep_natts_fast(ix, &st.base, t)? > nkeyatts && st.save_htid(t)
        {
        } else {
            if st.nitems > 1 {
                intervals.push((baseoff, st.nitems as u16));
            }
            st.finish_pending(&mut newpage[..])?;
            if singlevalstrat {
                if st.nmaxitems == 5 {
                    singleval_fillfactor(&mut st, newitemsz);
                } else if st.nmaxitems == 6 {
                    st.deduplicate = false;
                    singlevalstrat = false;
                }
            }
            st.start_pending(t);
            baseoff = off;
        }
    }
    if st.nitems > 1 {
        intervals.push((baseoff, st.nitems as u16));
    }
    st.finish_pending(&mut newpage[..])?;
    if intervals.is_empty() {
        return Ok(None);
    }
    let f = opaque_flags(&newpage[..]);
    set_flags(&mut newpage[..], f & !BTP_HAS_GARBAGE);
    page.copy_from_slice(&newpage[..]);
    Ok(Some(intervals))
}

/// `_bt_do_singleval`.
fn do_singleval(ix: &BtIndex, page: &[u8], minoff: u16, newitem: &[u8]) -> Result<bool> {
    let n = ix.nkeyatts();
    Ok(keep_natts_fast(ix, newitem, item(page, minoff))? > n
        && keep_natts_fast(ix, newitem, item(page, page::max_offset(page)))? > n)
}

/// `_bt_singleval_fillfactor`.
fn singleval_fillfactor(st: &mut Dedup, newitemsz: usize) {
    let mut leftfree = BLCKSZ - page::HEADER_SIZE - maxalign(OPAQUE);
    leftfree -= newitemsz + TID_ALIGNED;
    let reduction =
        (leftfree as f64 * ((100 - BTREE_SINGLEVAL_FILLFACTOR) as f64 / 100.0)) as usize;
    st.maxpostingsize = st.maxpostingsize.saturating_sub(reduction);
}
