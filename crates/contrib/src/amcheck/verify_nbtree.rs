//! verify_nbtree.c: `bt_index_check`, `bt_index_parent_check`, with the
//! btree layout (nbtree.h, itup.h) and the key comparisons they need
//! (`_bt_mkscankey`, `_bt_compare`, `_bt_binsrch`, `_bt_check_natts`).
//!
//! ponytail: no heavyweight locks (a check sees whatever pages are on disk
//! at each read; bt_index_parent_check under concurrent writes can report a
//! false positive); heapallindexed fingerprints in a HashSet, not a Bloom
//! filter (lib/bloomfilter.c): exact, 8 bytes per index tuple.

use super::open_index;
use crate::inspect::{
    BtOpaque, HEADER_SIZE, LP_DEAD, LP_REDIRECT, LP_UNUSED, bt_opaque, is_new, item_id, max_off,
    page_lsn, u16_at, u32_at,
};
use ext::storage::{Attribute, BLCKSZ, Fork, KeyOrder, Page, Relation, Storage};
use ext::{Cx, Datum, Result, args, error, sqlstate};
use std::collections::HashSet;

type Tid = (u32, u16);

const BTREE_AM_OID: u32 = 403;
const BTREE_MAGIC: u32 = 0x053162;
const BTP_LEAF: u16 = 1;
const BTP_ROOT: u16 = 2;
const BTP_DELETED: u16 = 4;
const BTP_META: u16 = 8;
const BTP_HALF_DEAD: u16 = 16;
const BTP_HAS_GARBAGE: u16 = 64;
const BTP_INCOMPLETE_SPLIT: u16 = 128;
const BTP_HAS_FULLXID: u16 = 256;
const INVALID_BLOCK: u32 = u32::MAX;
const P_NONE: u32 = 0;
const P_HIKEY: u16 = 1;
const BT_SPECIAL: usize = BLCKSZ - 16;
/// `MaxIndexTuplesPerPage`.
pub(super) const MAX_INDEX_TUPLES_PER_PAGE: u16 = ((BLCKSZ - HEADER_SIZE) / (8 + 4)) as u16;
/// `BTMaxItemSizeNoHeapTid` and `BTMaxItemSize` for 8 kB pages.
const MAX_ITEM_SIZE_NO_HEAP_TID: usize =
    ((BLCKSZ - (HEADER_SIZE + 12).next_multiple_of(8) - 16) / 3) & !7;
const MAX_ITEM_SIZE: usize = MAX_ITEM_SIZE_NO_HEAP_TID - 8;

// ---- itup.h, nbtree.h ----

const INDEX_SIZE_MASK: u16 = 0x1FFF;
const INDEX_ALT_TID_MASK: u16 = 0x2000;
const BT_OFFSET_MASK: u16 = 0x0FFF;
const BT_PIVOT_HEAP_TID_ATTR: u16 = 0x1000;
const BT_IS_POSTING: u16 = 0x2000;

/// The `ItemPointerData` at `b[at..]`.
fn read_tid(b: &[u8], at: usize) -> Tid {
    (
        (u16_at(b, at) as u32) << 16 | u16_at(b, at + 2) as u32,
        u16_at(b, at + 4),
    )
}
fn t_info(t: &[u8]) -> u16 {
    u16_at(t, 6)
}
/// `IndexTupleSize`.
fn tuple_size(t: &[u8]) -> usize {
    (t_info(t) & INDEX_SIZE_MASK) as usize
}
fn tid_off(t: &[u8]) -> u16 {
    u16_at(t, 4)
}
/// `BTreeTupleIsPivot`.
fn is_pivot(t: &[u8]) -> bool {
    t_info(t) & INDEX_ALT_TID_MASK != 0 && tid_off(t) & BT_IS_POSTING == 0
}
/// `BTreeTupleIsPosting`.
fn is_posting(t: &[u8]) -> bool {
    t_info(t) & INDEX_ALT_TID_MASK != 0 && tid_off(t) & BT_IS_POSTING != 0
}
/// `BTreeTupleGetNPosting`.
fn nposting(t: &[u8]) -> usize {
    (tid_off(t) & BT_OFFSET_MASK) as usize
}
/// `BTreeTupleGetPostingN`.
fn posting_tid(t: &[u8], n: usize) -> Tid {
    read_tid(t, read_tid(t, 0).0 as usize + n * 6)
}
/// `BTreeTupleGetHeapTID`.
fn heap_tid(t: &[u8]) -> Option<Tid> {
    if is_pivot(t) {
        (tid_off(t) & BT_PIVOT_HEAP_TID_ATTR != 0).then(|| read_tid(t, tuple_size(t) - 6))
    } else if is_posting(t) {
        Some(posting_tid(t, 0))
    } else {
        Some(read_tid(t, 0))
    }
}
/// `BTreeTupleGetMaxHeapTID`.
fn max_heap_tid(t: &[u8]) -> Tid {
    if is_posting(t) {
        posting_tid(t, nposting(t) - 1)
    } else {
        read_tid(t, 0)
    }
}
/// The heap TIDs of a leaf tuple.
fn heap_tids(t: &[u8]) -> Vec<Tid> {
    if is_posting(t) {
        (0..nposting(t)).map(|n| posting_tid(t, n)).collect()
    } else {
        vec![read_tid(t, 0)]
    }
}
/// `BTreeTupleGetDownLink`.
fn downlink(t: &[u8]) -> u32 {
    read_tid(t, 0).0
}
/// `PageGetItem` (`lp_len` bytes).
fn item(p: &[u8], off: u16) -> &[u8] {
    let id = item_id(p, off);
    &p[id.off as usize..id.off as usize + id.len as usize]
}

fn first_data_key(o: &BtOpaque) -> u16 {
    if o.next == P_NONE { 1 } else { 2 }
}
fn is_leaf(o: &BtOpaque) -> bool {
    o.flags & BTP_LEAF != 0
}
fn is_deleted(o: &BtOpaque) -> bool {
    o.flags & BTP_DELETED != 0
}
fn is_half_dead(o: &BtOpaque) -> bool {
    o.flags & BTP_HALF_DEAD != 0
}
fn p_ignore(o: &BtOpaque) -> bool {
    o.flags & (BTP_DELETED | BTP_HALF_DEAD) != 0
}
/// `offset_is_negative_infinity`.
fn neg_inf(o: &BtOpaque, off: u16) -> bool {
    !is_leaf(o) && off == first_data_key(o)
}
fn lsn(p: &[u8]) -> (u32, u32) {
    let l = page_lsn(p);
    ((l >> 32) as u32, l as u32)
}
/// The raw `t_tid` (`BTreeTupleGetPointsToTID` of a pivot tuple).
fn raw_tid(t: &[u8]) -> (u32, u16) {
    read_tid(t, 0)
}
/// `BTreeTupleGetPointsToTID`, formatted.
fn points_to(t: &[u8]) -> String {
    let (b, o) = if is_pivot(t) {
        raw_tid(t)
    } else {
        heap_tid(t).unwrap()
    };
    format!("({b},{o})")
}
fn heap_or_index(o: &BtOpaque) -> &'static str {
    if is_leaf(o) { "heap" } else { "index" }
}

/// The metapage fields (`BTMetaPageData`).
struct Meta {
    root: u32,
    level: u32,
    fastroot: u32,
    allequalimage: bool,
}

/// `_bt_getmeta` (version 4 only).
fn read_meta(p: &[u8], name: &str) -> Result<Meta> {
    const META: usize = HEADER_SIZE;
    if bt_opaque(p).flags & BTP_META == 0 || u32_at(p, META) != BTREE_MAGIC {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" is not a btree", name
        ));
    }
    let version = u32_at(p, META + 4);
    if version != 4 {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "version mismatch in index \"%s\": file version %d, current version %d, minimal supported version %d",
            name,
            version as i32,
            4,
            4
        ));
    }
    Ok(Meta {
        root: u32_at(p, META + 8),
        level: u32_at(p, META + 12),
        fastroot: u32_at(p, META + 16),
        allequalimage: p[META + 40] != 0,
    })
}

// ---- insertion scan keys and comparisons (nbtsearch.c, nbtutils.c) ----

/// `BTScanInsertData`: one value per key column (`None` = NULL).
#[derive(Clone)]
struct ScanInsert {
    keys: Vec<Option<Datum>>,
    scantid: Option<Tid>,
    backward: bool,
    anynullkeys: bool,
}

/// What comparisons need of the index (its relcache entry).
struct BtIndex<'a> {
    st: &'a dyn Storage,
    rel: Relation,
    /// All columns, key columns first.
    atts: Vec<Attribute>,
    keys: Vec<KeyOrder>,
    nulls_not_distinct: bool,
}

impl BtIndex<'_> {
    /// `BTreeTupleGetNAtts`.
    fn natts(&self, t: &[u8]) -> usize {
        if is_pivot(t) {
            (tid_off(t) & BT_OFFSET_MASK) as usize
        } else {
            self.atts.len()
        }
    }

    /// `index_deform_tuple` of the first `n` columns.
    fn deform(&self, t: &[u8], n: usize) -> Result<Vec<Option<Datum>>> {
        self.st.index_deform(&self.rel, t, &self.atts[..n])
    }

    /// `_bt_mkscankey` for an index tuple.
    fn mkscankey(&self, t: &[u8]) -> Result<ScanInsert> {
        let n = self.keys.len().min(self.natts(t));
        let keys = self.deform(t, n)?;
        let anynullkeys = keys.iter().any(Option::is_none) && !self.nulls_not_distinct;
        Ok(ScanInsert {
            keys,
            scantid: heap_tid(t),
            backward: false,
            anynullkeys,
        })
    }

    /// `_bt_compare`: the key against the item at `off` (< 0, 0, > 0).
    fn compare(&self, key: &ScanInsert, p: &[u8], off: u16) -> Result<i32> {
        let o = bt_opaque(p);
        if !is_leaf(&o) && off == first_data_key(&o) {
            return Ok(1); // minus infinity
        }
        let t = item(p, off);
        let ntupatts = self.natts(t);
        let ncmp = ntupatts.min(key.keys.len());
        let vals = self.deform(t, ncmp)?;
        for (i, (k, v)) in self.keys.iter().zip(&vals).enumerate().take(ncmp) {
            let r = match (&key.keys[i], v) {
                (None, None) => 0,
                (None, Some(_)) => {
                    if k.nulls_first {
                        -1
                    } else {
                        1
                    }
                }
                (Some(_), None) => {
                    if k.nulls_first {
                        1
                    } else {
                        -1
                    }
                }
                (Some(arg), Some(d)) => {
                    let r = k.cmp.compare(d, arg)?;
                    if k.desc { r.signum() } else { -r.signum() }
                }
            };
            if r != 0 {
                return Ok(r);
            }
        }
        if key.keys.len() > ntupatts {
            return Ok(1);
        }
        let htid = heap_tid(t);
        let Some(scantid) = key.scantid else {
            if !key.backward && key.keys.len() == ntupatts && htid.is_none() {
                return Ok(1);
            }
            return Ok(0);
        };
        let Some(htid) = htid else { return Ok(1) };
        let r = scantid.cmp(&htid) as i32;
        if r <= 0 || !is_posting(t) {
            return Ok(r);
        }
        Ok(if scantid > max_heap_tid(t) { 1 } else { 0 })
    }

    /// `_bt_binsrch` (not `nextkey`).
    fn binsrch(&self, key: &ScanInsert, p: &[u8]) -> Result<u16> {
        let o = bt_opaque(p);
        let mut low = first_data_key(&o);
        let mut high = max_off(p);
        if high < low {
            return Ok(low);
        }
        high += 1;
        while high > low {
            let mid = low + (high - low) / 2;
            if self.compare(key, p, mid)? >= 1 {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if is_leaf(&o) {
            return Ok(if key.backward { low - 1 } else { low });
        }
        Ok(low - 1)
    }
}

// ---- verify_nbtree.c ----

/// `BtreeLastVisibleEntry`.
struct LastVisible {
    blkno: u32,
    offset: u16,
    posting: i32,
    tid: Option<Tid>,
}

impl LastVisible {
    fn new() -> Self {
        LastVisible {
            blkno: INVALID_BLOCK,
            offset: 0,
            posting: -1,
            tid: None,
        }
    }
}

/// `BtreeCheckState`.
struct BtCheck<'a> {
    ix: BtIndex<'a>,
    heap_name: String,
    allequalimage: bool,
    readonly: bool,
    heapallindexed: bool,
    rootdescend: bool,
    /// `checkunique` on a unique index: the heap.
    unique: Option<Relation>,
    filter: HashSet<u64>,
    target: Page,
    targetblock: u32,
    targetlsn: (u32, u32),
    prevrightlink: u32,
    previncompletesplit: bool,
    lowkey: Option<Vec<u8>>,
}

fn flag(a: &[Option<Datum>], i: usize) -> bool {
    a.get(i)
        .and_then(|d| d.as_ref())
        .is_some_and(|d| d.as_bool())
}

pub(super) fn bt_index_check(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    bt_check(cx, a, false, flag(a, 1), false, flag(a, 2))
}

pub(super) fn bt_index_parent_check(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    bt_check(cx, a, true, flag(a, 1), flag(a, 2), flag(a, 3))
}

/// `bt_index_check_callback` + `bt_check_every_level`.
// matches contrib/amcheck/verify_nbtree.c bt_index_check_callback
fn bt_check(
    cx: &dyn Cx,
    a: &[Option<Datum>],
    readonly: bool,
    heapallindexed: bool,
    rootdescend: bool,
    checkunique: bool,
) -> Result<Option<Datum>> {
    let (st, r) = open_index(cx, a, BTREE_AM_OID)?;
    let ind = r.index.unwrap();
    if st.nblocks(&r, Fork::Main)? == 0 {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" lacks a main relation fork",
            r.name.as_str()
        ));
    }
    let heap = st.relation(ind.heap)?;
    let ix = BtIndex {
        st,
        atts: st.attributes(&r)?,
        keys: st.index_key_order(&r)?,
        nulls_not_distinct: ind.nulls_not_distinct,
        rel: r,
    };
    let mut c = BtCheck {
        ix,
        heap_name: heap.name.clone(),
        allequalimage: false,
        readonly,
        heapallindexed,
        rootdescend,
        unique: (checkunique && ind.unique).then(|| heap.clone()),
        filter: HashSet::new(),
        target: Box::new([0; BLCKSZ]),
        targetblock: 0,
        targetlsn: (0, 0),
        prevrightlink: INVALID_BLOCK,
        previncompletesplit: false,
        lowkey: None,
    };
    let metapage = c.page(0)?;
    let meta = read_meta(&metapage[..], c.name())?;
    c.allequalimage = meta.allequalimage;
    if meta.allequalimage && !st.btree_allequalimage(&c.ix.rel)? {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" metapage incorrectly indicates that deduplication is safe",
            c.name()
        ));
    }
    // Start from the true root, not the fast root.
    let mut previouslevel = INVALID_BLOCK;
    let (mut leftmost, mut level, mut istrueroot) = (meta.root, meta.level, true);
    while leftmost != P_NONE {
        (leftmost, level) = c.check_level_from_leftmost(leftmost, level, istrueroot)?;
        if leftmost == INVALID_BLOCK {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "index \"%s\" has no valid pages on level below %u or first level",
                c.name(),
                previouslevel
            ));
        }
        previouslevel = level;
        istrueroot = false;
    }
    if heapallindexed {
        for (tid, values) in st.index_build_scan(&c.ix.rel)? {
            if !c.filter.contains(&fingerprint(&c.ix.atts, tid, &values)) {
                let mut e = error!(
                    sqlstate::DATA_CORRUPTED,
                    "heap tuple (%u,%u) from table \"%s\" lacks matching index tuple within index \"%s\"",
                    tid.0,
                    tid.1 as u32,
                    c.heap_name.as_str(),
                    c.name()
                );
                if !c.readonly {
                    e = e.hint(
                        "Retrying verification using the function bt_index_parent_check() might provide a more specific error.",
                        vec![],
                    );
                }
                return Err(e);
            }
        }
    }
    Ok(Some(Datum::from_word(0))) // PG_RETURN_VOID, not NULL
}

/// The fingerprint `bt_normalize_tuple` + `bloom_add_element` take of a
/// plain index tuple: its heap TID and its detoasted values, so the
/// compressed/short-header representation doesn't matter.
fn fingerprint(atts: &[Attribute], tid: Tid, values: &[Option<Datum>]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    tid.hash(&mut h);
    for (a, v) in atts.iter().zip(values) {
        match v.as_ref().map(|d| (d, d.as_arc())) {
            None => 0u8.hash(&mut h),
            Some((d, None)) => {
                let bits = 8 * (a.len.clamp(1, 8) as u32);
                let mask = if bits == 64 { !0 } else { (1u64 << bits) - 1 };
                (1u8, d.word() & mask).hash(&mut h)
            }
            Some((_, Some(b))) => {
                let mut b = &b[..];
                if a.len == -2 {
                    // a cstring key (name_ops) is the name up to its NUL
                    b = &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())];
                }
                (2u8, b).hash(&mut h)
            }
        }
    }
    h.finish()
}

impl BtCheck<'_> {
    fn name(&self) -> &str {
        self.ix.rel.name.as_str()
    }

    /// `ReadBufferExtended` + `_bt_checkpage`.
    fn read(&self, blk: u32) -> Result<Page> {
        let p = self.ix.st.read_page(&self.ix.rel, Fork::Main, blk)?;
        if is_new(&p[..]) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "index \"%s\" contains unexpected zero page at block %u",
                self.name(),
                blk
            )
            .hint("Please REINDEX it.", vec![]));
        }
        if u16_at(&p[..], 16) as usize != BT_SPECIAL {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "index \"%s\" contains corrupted page at block %u",
                self.name(),
                blk
            )
            .hint("Please REINDEX it.", vec![]));
        }
        Ok(p)
    }

    /// `palloc_btree_page`.
    fn page(&self, blk: u32) -> Result<Page> {
        let p = self.read(blk)?;
        let o = bt_opaque(&p[..]);
        let name = self.name();
        if o.flags & BTP_META != 0 && blk != 0 {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "invalid meta page found at block %u in index \"%s\"", blk, name
            ));
        }
        if blk == 0 {
            let version = u32_at(&p[..], 28);
            if o.flags & BTP_META == 0 || u32_at(&p[..], 24) != BTREE_MAGIC {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\" meta page is corrupt", name
                ));
            }
            if !(2..=4).contains(&version) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "version mismatch in index \"%s\": file version %d, current version %d, minimum supported version %d",
                    name,
                    version as i32,
                    4,
                    2
                ));
            }
            return Ok(p);
        }
        if !is_deleted(&o) || o.flags & BTP_HAS_FULLXID != 0 {
            if is_leaf(&o) && o.level != 0 {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "invalid leaf page level %u for block %u in index \"%s\"", o.level, blk, name
                ));
            }
            if !is_leaf(&o) && o.level == 0 {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "invalid internal page level 0 for block %u in index \"%s\"", blk, name
                ));
            }
        }
        let maxoff = max_off(&p[..]);
        if maxoff > MAX_INDEX_TUPLES_PER_PAGE {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "Number of items on block %u of index \"%s\" exceeds MaxIndexTuplesPerPage (%u)",
                blk,
                name,
                MAX_INDEX_TUPLES_PER_PAGE as u32
            ));
        }
        if !is_leaf(&o) && !is_deleted(&o) && maxoff < first_data_key(&o) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "internal block %u in index \"%s\" lacks high key and/or at least one downlink",
                blk,
                name
            ));
        }
        if is_leaf(&o) && !is_deleted(&o) && o.next != P_NONE && maxoff < P_HIKEY {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "non-rightmost leaf block %u in index \"%s\" lacks high key item", blk, name
            ));
        }
        if !is_leaf(&o) && is_half_dead(&o) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "internal page block %u in index \"%s\" is half-dead",
                blk,
                name
            )
            .hint(
                "This can be caused by an interrupted VACUUM in version 9.3 or older, before upgrade. Please REINDEX it.",
                vec![],
            ));
        }
        if !is_leaf(&o) && o.flags & BTP_HAS_GARBAGE != 0 {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "internal page block %u in index \"%s\" has garbage items", blk, name
            ));
        }
        if o.flags & BTP_HAS_FULLXID != 0 && !is_deleted(&o) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "full transaction id page flag appears in non-deleted block %u in index \"%s\"",
                blk,
                name
            ));
        }
        if is_deleted(&o) && is_half_dead(&o) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "deleted page block %u in index \"%s\" is half-dead", blk, name
            ));
        }
        Ok(p)
    }

    /// `PageGetItemIdCareful` + `PageGetItem`.
    fn item<'p>(&self, blk: u32, p: &'p [u8], off: u16) -> Result<&'p [u8]> {
        let id = item_id(p, off);
        let bad = |msg| {
            let e = match msg {
                0 => error!(
                    sqlstate::INDEX_CORRUPTED,
                    "line pointer points past end of tuple space in index \"%s\"",
                    self.name()
                ),
                _ => error!(
                    sqlstate::INDEX_CORRUPTED,
                    "invalid line pointer storage in index \"%s\"",
                    self.name()
                ),
            };
            Err(e.detail(
                "Index tid=(%u,%u) lp_off=%u, lp_len=%u lp_flags=%u.",
                args![
                    blk,
                    off as u32,
                    id.off as u32,
                    id.len as u32,
                    id.flags as u32
                ],
            ))
        };
        if id.off as usize + id.len as usize > BT_SPECIAL {
            return bad(0);
        }
        if id.flags == LP_REDIRECT || id.flags == LP_UNUSED || id.len == 0 {
            return bad(1);
        }
        Ok(&p[id.off as usize..id.off as usize + id.len as usize])
    }

    /// `bt_check_level_from_leftmost`: the leftmost block and level of the
    /// next level down.
    fn check_level_from_leftmost(
        &mut self,
        leftmost: u32,
        level: u32,
        istrueroot: bool,
    ) -> Result<(u32, u32)> {
        let (mut leftcurrent, mut current) = (P_NONE, leftmost);
        let mut next = (INVALID_BLOCK, INVALID_BLOCK);
        self.prevrightlink = INVALID_BLOCK;
        self.previncompletesplit = false;
        loop {
            self.targetblock = current;
            self.target = self.page(current)?;
            self.targetlsn = lsn(&self.target[..]);
            let o = bt_opaque(&self.target[..]);
            if p_ignore(&o) {
                if self.readonly && is_deleted(&o) {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "downlink or sibling link points to deleted block in index \"%s\"",
                        self.name()
                    )
                    .detail(
                        "Block=%u left block=%u left link from block=%u.",
                        args![current, leftcurrent, o.prev],
                    ));
                }
                if o.next == P_NONE {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "block %u fell off the end of index \"%s\"",
                        current,
                        self.name()
                    ));
                }
            } else {
                if next.0 == INVALID_BLOCK {
                    if self.readonly {
                        if !self.leftmost_ignoring_half_dead(current, &o)? {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "block %u is not leftmost in index \"%s\"",
                                current,
                                self.name()
                            ));
                        }
                        if istrueroot && o.flags & (BTP_ROOT | BTP_INCOMPLETE_SPLIT) == 0 {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "block %u is not true root in index \"%s\"",
                                current,
                                self.name()
                            ));
                        }
                    }
                    next = if is_leaf(&o) {
                        (P_NONE, INVALID_BLOCK)
                    } else {
                        let t = self.item(current, &self.target[..], first_data_key(&o))?;
                        (downlink(t), o.level.wrapping_sub(1))
                    };
                }
                if o.prev != leftcurrent && leftcurrent != P_NONE {
                    self.recheck_sibling_links(o.prev, leftcurrent)?;
                }
                if level != o.level {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "leftmost down link for level points to block in index \"%s\" whose level is not one level down",
                        self.name()
                    )
                    .detail(
                        "Block pointed to=%u expected level=%u level in pointed to block=%u.",
                        args![current, level, o.level],
                    ));
                }
                self.target_page_check()?;
            }
            if current == leftcurrent || current == o.prev {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "circular link chain found in block %u of index \"%s\"",
                    current,
                    self.name()
                ));
            }
            leftcurrent = current;
            current = o.next;
            self.lowkey = None;
            if self.readonly && o.next != P_NONE {
                let t = self.item(self.targetblock, &self.target[..], P_HIKEY)?;
                self.lowkey = Some(t.to_vec());
            }
            if current == P_NONE {
                break;
            }
        }
        self.lowkey = None;
        Ok(next)
    }

    /// `bt_leftmost_ignoring_half_dead`.
    fn leftmost_ignoring_half_dead(&self, start: u32, o: &BtOpaque) -> Result<bool> {
        let (mut reached, mut from) = (o.prev, start);
        let mut all_half_dead = true;
        while reached != P_NONE && all_half_dead {
            let p = self.page(reached)?;
            let ro = bt_opaque(&p[..]);
            all_half_dead =
                is_half_dead(&ro) && reached != start && reached != from && ro.next == from;
            if all_half_dead {
                from = reached;
                reached = ro.prev;
            }
        }
        Ok(all_half_dead)
    }

    /// `bt_recheck_sibling_links`.
    fn recheck_sibling_links(&mut self, mut prev_from_target: u32, leftcurrent: u32) -> Result<()> {
        if !self.readonly {
            let lp = self.read(leftcurrent)?;
            let lo = bt_opaque(&lp[..]);
            if is_deleted(&lo) {
                return Ok(());
            }
            let newtarget = lo.next;
            prev_from_target = if newtarget != leftcurrent {
                bt_opaque(&self.read(newtarget)?[..]).prev
            } else {
                INVALID_BLOCK
            };
            if prev_from_target == leftcurrent {
                return Ok(()); // harmless concurrent page split
            }
            self.targetblock = newtarget;
        }
        Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "left link/right link pair in index \"%s\" not in agreement",
            self.name()
        )
        .detail(
            "Block=%u left block=%u left link from block=%u.",
            args![self.targetblock, leftcurrent, prev_from_target],
        ))
    }

    /// `_bt_check_natts` (nbtutils.c), heapkeyspace.
    fn check_natts(&self, p: &[u8], off: u16) -> bool {
        let o = bt_opaque(p);
        if p_ignore(&o) {
            return true;
        }
        let (natts, nkeyatts) = (self.ix.atts.len(), self.ix.keys.len());
        let t = item(p, off);
        let tupnatts = self.ix.natts(t);
        let posting = is_posting(t);
        if posting && raw_tid(t).1 & BT_PIVOT_HEAP_TID_ATTR != 0 {
            return false;
        }
        if natts != nkeyatts && posting {
            return false;
        }
        if is_leaf(&o) {
            if off >= first_data_key(&o) {
                return !is_pivot(t) && tupnatts == natts;
            }
        } else if off == first_data_key(&o) {
            return tupnatts == 0;
        }
        if !is_pivot(t) || posting {
            return false;
        }
        if heap_tid(t).is_some() && tupnatts != nkeyatts {
            return false;
        }
        tupnatts > 0 && tupnatts <= nkeyatts
    }

    /// `bt_mkscankey_pivotsearch`.
    fn scankey(&self, t: &[u8]) -> Result<ScanInsert> {
        let mut k = self.ix.mkscankey(t)?;
        k.backward = true;
        Ok(k)
    }

    /// `BTreeTupleGetHeapTIDCareful`.
    fn heap_tid_careful(&self, t: &[u8], nonpivot: bool) -> Result<Option<Tid>> {
        let pivot = is_pivot(t);
        if pivot && nonpivot {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "block %u or its right sibling block or child block in index \"%s\" has unexpected pivot tuple",
                self.targetblock,
                self.name()
            ));
        }
        if !pivot && !nonpivot {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "block %u or its right sibling block or child block in index \"%s\" has unexpected non-pivot tuple",
                self.targetblock,
                self.name()
            ));
        }
        let htid = heap_tid(t);
        if nonpivot && htid.is_none_or(|t| t.1 == 0) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "block %u or its right sibling block or child block in index \"%s\" contains non-pivot tuple that lacks a heap TID",
                self.targetblock,
                self.name()
            ));
        }
        Ok(htid)
    }

    /// `invariant_l_offset` / `invariant_l_nontarget_offset`: `key` is
    /// strictly less than the item at `upper` of `p`.
    fn invariant_l(&self, key: &ScanInsert, blk: u32, p: &[u8], upper: u16) -> Result<bool> {
        let t = self.item(blk, p, upper)?;
        let cmp = self.ix.compare(key, p, upper)?;
        if cmp == 0 {
            let o = bt_opaque(p);
            let nonpivot = is_leaf(&o) && upper >= first_data_key(&o);
            let uppnkeyatts = self.ix.keys.len().min(self.ix.natts(t));
            let rheaptid = self.heap_tid_careful(t, nonpivot)?;
            if key.keys.len() == uppnkeyatts {
                return Ok(key.scantid.is_none() && rheaptid.is_some());
            }
            return Ok(key.keys.len() < uppnkeyatts);
        }
        Ok(cmp < 0)
    }

    /// `bt_target_page_check`.
    fn target_page_check(&mut self) -> Result<()> {
        let target = self.target.clone();
        let p = &target[..];
        let tb = self.targetblock;
        let (lh, ll) = self.targetlsn;
        let mut o = bt_opaque(p);
        let max = max_off(p);
        if o.next != P_NONE {
            let t = self.item(tb, p, P_HIKEY)?;
            if !self.check_natts(p, P_HIKEY) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "wrong number of high key index tuple attributes in index \"%s\"",
                    self.name()
                )
                .detail(
                    "Index block=%u natts=%u block type=%s page lsn=%X/%08X.",
                    args![tb, self.ix.natts(t) as u32, heap_or_index(&o), lh, ll],
                ));
            }
        }
        let mut lvis = LastVisible::new();
        let mut off = first_data_key(&o);
        while off <= max {
            let id = item_id(p, off);
            let t = self.item(tb, p, off)?;
            let tupsize = tuple_size(t);
            let itid = format!("({tb},{off})");
            let mut unique_checked = false;
            if tupsize != id.len as usize {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index tuple size does not equal lp_len in index \"%s\"",
                    self.name()
                )
                .detail(
                    "Index tid=(%u,%u) tuple size=%zu lp_len=%u page lsn=%X/%08X.",
                    args![tb, off as u32, tupsize, id.len as u32, lh, ll],
                )
                .hint("This could be a torn page problem.", vec![]));
            }
            if !self.check_natts(p, off) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "wrong number of index tuple attributes in index \"%s\"",
                    self.name()
                )
                .detail(
                    "Index tid=%s natts=%u points to %s tid=%s page lsn=%X/%08X.",
                    args![
                        itid,
                        self.ix.natts(t) as u32,
                        heap_or_index(&o),
                        points_to(t),
                        lh,
                        ll
                    ],
                ));
            }
            if neg_inf(&o, off) {
                if self.readonly {
                    self.child_highkey_check(Some(off), None, o.level)?;
                }
                off += 1;
                continue;
            }
            if self.rootdescend && is_leaf(&o) && !self.root_descend(t)? {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "could not find tuple using search from root page in index \"%s\"",
                    self.name()
                )
                .detail(
                    "Index tid=%s points to heap tid=%s page lsn=%X/%08X.",
                    args![itid, points_to(t), lh, ll],
                ));
            }
            if is_posting(t) {
                let tids = heap_tids(t);
                for i in 1..tids.len() {
                    if tids[i] <= tids[i - 1] {
                        return Err(error!(
                            sqlstate::INDEX_CORRUPTED,
                            "posting list contains misplaced TID in index \"%s\"",
                            self.name()
                        )
                        .detail(
                            "Index tid=%s posting list offset=%d page lsn=%X/%08X.",
                            args![itid, i as i32, lh, ll],
                        ));
                    }
                }
            }
            let mut skey = self.scankey(t)?;
            let lowersizelimit = is_leaf(&o) || heap_tid(t).is_none();
            let limit = if lowersizelimit {
                MAX_ITEM_SIZE
            } else {
                MAX_ITEM_SIZE_NO_HEAP_TID
            };
            if tupsize > limit {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index row size %zu exceeds maximum for index \"%s\"",
                    tupsize,
                    self.name()
                )
                .detail(
                    "Index tid=%s points to %s tid=%s page lsn=%X/%08X.",
                    args![itid, heap_or_index(&o), points_to(t), lh, ll],
                ));
            }
            // Fingerprint leaf page tuples (those that point to the heap).
            if self.heapallindexed && is_leaf(&o) && id.flags != LP_DEAD {
                let vals = self.ix.deform(t, self.ix.atts.len())?;
                for tid in heap_tids(t) {
                    self.filter.insert(fingerprint(&self.ix.atts, tid, &vals));
                }
            }
            // High key check.
            let scantid = skey.scantid;
            if is_posting(t) {
                skey.scantid = Some(max_heap_tid(t));
            }
            if o.next != P_NONE
                && !(if is_leaf(&o) {
                    self.item(tb, p, P_HIKEY)?;
                    self.ix.compare(&skey, p, P_HIKEY)? <= 0
                } else {
                    self.invariant_l(&skey, tb, p, P_HIKEY)?
                })
            {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "high key invariant violated for index \"%s\"",
                    self.name()
                )
                .detail(
                    "Index tid=%s points to %s tid=%s page lsn=%X/%08X.",
                    args![itid, heap_or_index(&o), points_to(t), lh, ll],
                ));
            }
            skey.scantid = scantid;
            // Item order check.
            if off < max && !self.invariant_l(&skey, tb, p, off + 1)? {
                let nt = self.item(tb, p, off + 1)?;
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "item order invariant violated for index \"%s\"",
                    self.name()
                )
                .detail(
                    "Lower index tid=%s (points to %s tid=%s) higher index tid=%s (points to %s tid=%s) page lsn=%X/%08X.",
                    args![
                        itid.as_str(),
                        heap_or_index(&o),
                        points_to(t),
                        format!("({},{})", tb, off + 1),
                        heap_or_index(&o),
                        points_to(nt),
                        lh,
                        ll
                    ],
                ));
            }
            let unique = self.unique.is_some() && is_leaf(&o);
            if unique && !skey.anynullkeys && (is_posting(t) || lvis.tid.is_some()) {
                self.entry_unique_check(t, tb, off, &mut lvis)?;
                unique_checked = true;
            }
            if unique && off < max {
                let scantid = skey.scantid.take();
                if self.ix.compare(&skey, p, off + 1)? != 0 || skey.anynullkeys {
                    lvis = LastVisible::new();
                } else if !unique_checked {
                    self.entry_unique_check(t, tb, off, &mut lvis)?;
                }
                skey.scantid = scantid;
            }
            // Last item check.
            if off == max {
                let right = self.right_page_check_scankey()?;
                if let Some((rightkey, _, _)) = &right
                    && self.ix.compare(rightkey, p, max)? <= 0
                {
                    if !self.readonly {
                        let p2 = self.page(tb)?;
                        o = bt_opaque(&p2[..]);
                        if p_ignore(&o) {
                            return Ok(());
                        }
                    }
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "cross page item order invariant violated for index \"%s\"",
                        self.name()
                    )
                    .detail(
                        "Last item on page tid=(%u,%u) page lsn=%X/%08X.",
                        args![tb, off as u32, lh, ll],
                    ));
                }
                if let Some((mut rightkey, rightblk, rightoff)) = right
                    && unique
                    && o.next != P_NONE
                {
                    rightkey.scantid = None;
                    if self.ix.compare(&rightkey, p, max)? == 0 && !rightkey.anynullkeys {
                        if !unique_checked {
                            self.entry_unique_check(t, tb, off, &mut lvis)?;
                        }
                        let rp = self.page(rightblk)?;
                        let ro = bt_opaque(&rp[..]);
                        if p_ignore(&ro) {
                            break;
                        }
                        if !is_leaf(&ro) {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "right block of leaf block is non-leaf for index \"%s\"",
                                self.name()
                            )
                            .detail("Block=%u page lsn=%X/%08X.", args![tb, lh, ll]));
                        }
                        let rt = self.item(rightblk, &rp[..], rightoff)?;
                        self.entry_unique_check(rt, rightblk, rightoff, &mut lvis)?;
                    }
                }
            }
            if !is_leaf(&o) && self.readonly {
                self.child_check(&skey, off)?;
            }
            off += 1;
        }
        if !is_leaf(&o) && o.next == P_NONE && self.readonly {
            self.child_highkey_check(None, None, o.level)?;
        }
        Ok(())
    }

    /// `bt_right_page_check_scankey`: the scan key of the right sibling's
    /// first data item, with its block and offset.
    fn right_page_check_scankey(&self) -> Result<Option<(ScanInsert, u32, u16)>> {
        let o = bt_opaque(&self.target[..]);
        if o.next == P_NONE {
            return Ok(None);
        }
        let mut targetnext = o.next;
        let (rp, ro) = loop {
            let rp = self.page(targetnext)?;
            let ro = bt_opaque(&rp[..]);
            if !p_ignore(&ro) || ro.next == P_NONE {
                break (rp, ro);
            }
            targetnext = ro.next;
        };
        let nline = max_off(&rp[..]);
        let off = if is_leaf(&ro) && nline >= first_data_key(&ro) {
            first_data_key(&ro)
        } else if !is_leaf(&ro) && nline > first_data_key(&ro) {
            first_data_key(&ro) + 1
        } else {
            return Ok(None);
        };
        let t = self.item(targetnext, &rp[..], off)?;
        Ok(Some((self.scankey(t)?, targetnext, off)))
    }

    /// `bt_child_highkey_check`.
    fn child_highkey_check(
        &mut self,
        target_downlinkoffnum: Option<u16>,
        loaded_child: Option<&[u8]>,
        target_level: u32,
    ) -> Result<()> {
        let target = self.target.clone();
        let (lh, ll) = self.targetlsn;
        let mut blkno = self.prevrightlink;
        let mut rightsplit = self.previncompletesplit;
        let mut first = true;
        let downlink = match target_downlinkoffnum {
            Some(off) => downlink(self.item(self.targetblock, &target[..], off)?),
            None => P_NONE,
        };
        if blkno == INVALID_BLOCK {
            blkno = downlink;
            rightsplit = false;
        }
        loop {
            if blkno == P_NONE && downlink == P_NONE {
                self.prevrightlink = INVALID_BLOCK;
                self.previncompletesplit = false;
                return Ok(());
            }
            if blkno == P_NONE {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "can't traverse from downlink %u to downlink %u of index \"%s\"",
                    self.prevrightlink,
                    downlink,
                    self.name()
                ));
            }
            let owned;
            let page: &[u8] = match loaded_child {
                Some(c) if blkno == downlink => c,
                _ => {
                    owned = self.page(blkno)?;
                    &owned[..]
                }
            };
            let o = bt_opaque(page);
            if first
                && self.prevrightlink == INVALID_BLOCK
                && !self.leftmost_ignoring_half_dead(blkno, &o)?
            {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "the first child of leftmost target page is not leftmost of its level in index \"%s\"",
                    self.name()
                )
                .detail(
                    "Target block=%u child block=%u target page lsn=%X/%08X.",
                    args![self.targetblock, blkno, lh, ll],
                ));
            }
            if (!is_deleted(&o) || o.flags & BTP_HAS_FULLXID != 0)
                && o.level != target_level.wrapping_sub(1)
            {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "block found while following rightlinks from child of index \"%s\" has invalid level",
                    self.name()
                )
                .detail(
                    "Block pointed to=%u expected level=%u level in pointed to block=%u.",
                    args![blkno, target_level.wrapping_sub(1), o.level],
                ));
            }
            if (!first && blkno == self.prevrightlink) || blkno == o.prev {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "circular link chain found in block %u of index \"%s\"",
                    blkno,
                    self.name()
                ));
            }
            if blkno != downlink && !p_ignore(&o) {
                self.downlink_missing_check(rightsplit, blkno, page)?;
            }
            rightsplit = o.flags & BTP_INCOMPLETE_SPLIT != 0;
            if !rightsplit && o.next != P_NONE && !is_half_dead(&o) {
                let highkey = self.item(blkno, page, P_HIKEY)?;
                let mut pivotkey_offset = match target_downlinkoffnum {
                    Some(off) if blkno == downlink => off + 1,
                    Some(off) => off,
                    None => 0,
                };
                let to = bt_opaque(&target[..]);
                let itup: &[u8] = if !neg_inf(&to, pivotkey_offset) {
                    if pivotkey_offset > max_off(&target[..]) || pivotkey_offset == 0 {
                        if to.next == P_NONE {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "child high key is greater than rightmost pivot key on target level in index \"%s\"",
                                self.name()
                            )
                            .detail(
                                "Target block=%u child block=%u target page lsn=%X/%08X.",
                                args![self.targetblock, blkno, lh, ll],
                            ));
                        }
                        pivotkey_offset = P_HIKEY;
                    }
                    self.item(self.targetblock, &target[..], pivotkey_offset)?
                } else {
                    match &self.lowkey {
                        Some(k) => k,
                        None => {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "can't find left sibling high key in index \"%s\"",
                                self.name()
                            )
                            .detail(
                                "Target block=%u child block=%u target page lsn=%X/%08X.",
                                args![self.targetblock, blkno, lh, ll],
                            ));
                        }
                    }
                };
                // bt_pivot_tuple_identical (heapkeyspace: from ip_posid on)
                let n = tuple_size(highkey);
                if n != tuple_size(itup) || highkey[4..n] != itup[4..n] {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "mismatch between parent key and child high key in index \"%s\"",
                        self.name()
                    )
                    .detail(
                        "Target block=%u child block=%u target page lsn=%X/%08X.",
                        args![self.targetblock, blkno, lh, ll],
                    ));
                }
            }
            if blkno == downlink {
                self.prevrightlink = o.next;
                self.previncompletesplit = rightsplit;
                return Ok(());
            }
            blkno = o.next;
            first = false;
        }
    }

    /// `bt_child_check`.
    fn child_check(&mut self, targetkey: &ScanInsert, downlinkoffnum: u16) -> Result<()> {
        let target = self.target.clone();
        let (lh, ll) = self.targetlsn;
        let to = bt_opaque(&target[..]);
        let childblock = downlink(self.item(self.targetblock, &target[..], downlinkoffnum)?);
        let child = self.page(childblock)?;
        let co = bt_opaque(&child[..]);
        let maxoff = max_off(&child[..]);
        self.child_highkey_check(Some(downlinkoffnum), Some(&child[..]), to.level)?;
        if is_deleted(&co) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "downlink to deleted page found in index \"%s\"",
                self.name()
            )
            .detail(
                "Parent block=%u child block=%u parent page lsn=%X/%08X.",
                args![self.targetblock, childblock, lh, ll],
            ));
        }
        for off in first_data_key(&co)..=maxoff {
            if neg_inf(&co, off) {
                continue;
            }
            if !self.invariant_l(targetkey, childblock, &child[..], off)? {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "down-link lower bound invariant violated for index \"%s\"",
                    self.name()
                )
                .detail(
                    "Parent block=%u child index tid=(%u,%u) parent page lsn=%X/%08X.",
                    args![self.targetblock, childblock, off as u32, lh, ll],
                ));
            }
        }
        Ok(())
    }

    /// `bt_downlink_missing_check`.
    fn downlink_missing_check(&self, rightsplit: bool, blkno: u32, p: &[u8]) -> Result<()> {
        let o = bt_opaque(p);
        if o.flags & BTP_ROOT != 0 || rightsplit {
            return Ok(());
        }
        let (ph, pl) = lsn(p);
        if is_leaf(&o) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "leaf index block lacks downlink in index \"%s\"",
                self.name()
            )
            .detail("Block=%u page lsn=%X/%08X.", args![blkno, ph, pl]));
        }
        let mut level = o.level;
        let mut childblk = downlink(self.item(blkno, p, first_data_key(&o))?);
        let (child, co) = loop {
            let child = self.page(childblk)?;
            let co = bt_opaque(&child[..]);
            if is_leaf(&co) {
                break (child, co);
            }
            if co.level != level.wrapping_sub(1) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "downlink points to block in index \"%s\" whose level is not one level down",
                    self.name()
                )
                .detail(
                    "Top parent/under check block=%u block pointed to=%u expected level=%u level in pointed to block=%u.",
                    args![blkno, childblk, level.wrapping_sub(1), co.level],
                ));
            }
            level = co.level;
            childblk = downlink(self.item(childblk, &child[..], first_data_key(&co))?);
        };
        if is_deleted(&co) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "downlink to deleted leaf page found in index \"%s\"",
                self.name()
            )
            .detail(
                "Top parent/target block=%u leaf block=%u top parent/under check lsn=%X/%08X.",
                args![blkno, childblk, ph, pl],
            ));
        }
        if is_half_dead(&co)
            && co.next != P_NONE
            && downlink(self.item(childblk, &child[..], P_HIKEY)?) == blkno
        {
            return Ok(());
        }
        Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "internal index block lacks downlink in index \"%s\"",
            self.name()
        )
        .detail(
            "Block=%u level=%u page lsn=%X/%08X.",
            args![blkno, o.level, ph, pl],
        ))
    }

    /// `bt_rootdescend`: `t` can be found by a search from the root
    /// (`_bt_search` + `_bt_binsrch_insert`).
    fn root_descend(&self, t: &[u8]) -> Result<bool> {
        let key = self.ix.mkscankey(t)?;
        let meta = read_meta(&self.read(0)?[..], self.name())?;
        if meta.root == P_NONE {
            return Ok(false);
        }
        let mut blk = meta.fastroot;
        let mut p = self.read(blk)?;
        loop {
            // _bt_moveright
            loop {
                let o = bt_opaque(&p[..]);
                if o.next == P_NONE
                    || !(p_ignore(&o) || self.ix.compare(&key, &p[..], P_HIKEY)? >= 1)
                {
                    break;
                }
                blk = o.next;
                p = self.read(blk)?;
            }
            if is_leaf(&bt_opaque(&p[..])) {
                break;
            }
            let off = self.ix.binsrch(&key, &p[..])?;
            blk = downlink(item(&p[..], off));
            p = self.read(blk)?;
        }
        let off = self.ix.binsrch(&key, &p[..])?;
        if off > max_off(&p[..]) || self.ix.compare(&key, &p[..], off)? != 0 {
            return Ok(false);
        }
        // _bt_binsrch_posting: found only as the posting list's first TID
        let it = item(&p[..], off);
        if !is_posting(it) || item_id(&p[..], off).flags == LP_DEAD {
            return Ok(true);
        }
        let (scantid, tids) = (key.scantid.unwrap(), heap_tids(it));
        let (mut low, mut high) = (0, tids.len());
        while high > low {
            let mid = low + (high - low) / 2;
            match scantid.cmp(&tids[mid]) {
                std::cmp::Ordering::Greater => low = mid + 1,
                std::cmp::Ordering::Less => high = mid,
                std::cmp::Ordering::Equal => return Ok(mid == 0),
            }
        }
        Ok(low == 0)
    }

    /// `heap_entry_is_visible`.
    fn visible(&self, tid: Tid) -> Result<bool> {
        self.ix
            .st
            .heap_tid_visible(self.unique.as_ref().unwrap(), tid)
    }

    /// `bt_report_duplicate`.
    fn report_duplicate(
        &self,
        lvis: &LastVisible,
        nexttid: Tid,
        nblock: u32,
        noffset: u16,
        nposting: i32,
    ) -> ext::Error {
        let (lh, ll) = self.targetlsn;
        let t = lvis.tid.unwrap();
        let htid = format!("tid=({},{})", t.0, t.1);
        let nhtid = format!("tid=({},{})", nexttid.0, nexttid.1);
        let itid = format!("tid=({},{})", lvis.blkno, lvis.offset);
        let nitid = if nblock != lvis.blkno || noffset != lvis.offset {
            format!(" tid=({nblock},{noffset})")
        } else {
            String::new()
        };
        let pposting = if lvis.posting >= 0 {
            format!(" posting {}", lvis.posting)
        } else {
            String::new()
        };
        let pnposting = if nposting >= 0 {
            format!(" posting {nposting}")
        } else {
            String::new()
        };
        error!(
            sqlstate::INDEX_CORRUPTED,
            "index uniqueness is violated for index \"%s\"",
            self.name()
        )
        .detail(
            "Index %s%s and%s%s (point to heap %s and %s) page lsn=%X/%08X.",
            args![itid, pposting, nitid, pnposting, htid, nhtid, lh, ll],
        )
    }

    /// `bt_entry_unique_check`.
    fn entry_unique_check(
        &self,
        t: &[u8],
        blk: u32,
        off: u16,
        lvis: &mut LastVisible,
    ) -> Result<()> {
        if is_posting(t) {
            for (i, tid) in heap_tids(t).into_iter().enumerate() {
                if self.visible(tid)? {
                    if lvis.tid.is_some() {
                        return Err(self.report_duplicate(lvis, tid, blk, off, i as i32));
                    }
                    *lvis = LastVisible {
                        blkno: blk,
                        offset: off,
                        posting: i as i32,
                        tid: Some(tid),
                    };
                }
            }
        } else {
            let tid = heap_tid(t).unwrap();
            if self.visible(tid)? {
                if lvis.tid.is_some() {
                    return Err(self.report_duplicate(lvis, tid, blk, off, -1));
                }
                *lvis = LastVisible {
                    blkno: blk,
                    offset: off,
                    posting: -1,
                    tid: Some(tid),
                };
            }
        }
        Ok(())
    }
}
