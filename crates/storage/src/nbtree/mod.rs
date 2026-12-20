//! Btree indexes in stock's on-disk format (src/include/access/nbtree.h,
//! itup.h; src/backend/access/nbtree/README): the metapage, the
//! `BTPageOpaqueData` special space, high keys, pivot tuples with suffix
//! truncation, posting-list tuples (deduplication).
//!
//! - [`build`]: `CREATE INDEX` (nbtsort.c), from the heap scan in
//!   [`build::heap_scan`];
//! - [`insert`]: one new entry (nbtinsert.c, nbtsplitloc.c, nbtdedup.c),
//!   with the unique check;
//! - [`scan`]: index scans with scan keys (nbtsearch.c), for the planner.
//!
//! Only version 4 indexes (heap TID as a key column), which is all stock 19
//! makes. Comparisons call the opclass's `BTORDER_PROC` (a [`types::Builtin`]
//! handed in by the caller in [`BtIndex`]); collations other than "C" are
//! the caller's problem (the builtins compare bytes).
//!
//! - [`xlog`]: replay of what `insert` logs (nbtxlog.c).
//!
//! - [`vacuum`]: VACUUM and page deletion (nbtree.c, nbtpage.c), with
//!   inserts and scans running.
//!
//! Not done (ponytail): bottom-up deletion (`_bt_bottomupdel_pass`) and
//! compression of large values (`TOAST_INDEX_HACK`: values over
//! `TOAST_INDEX_TARGET` are stored plain; stock reads both). Writers lock
//! pages as stock does: child before parent, left before right, the
//! metapage last.

pub mod build;
mod delete;
pub mod insert;
pub mod scan;
mod splitloc;
pub mod vacuum;
pub(crate) mod xlog;

use crate::bufmgr::Pool;
use crate::{Attr, BLCKSZ, Cluster, Fork, RelFileLocator, Result, Tid, page, u16_at, u32_at};
use errors::{PgError, error, sqlstate};
use types::Datum;

// btpo_flags
pub const BTP_LEAF: u16 = 1 << 0;
pub const BTP_ROOT: u16 = 1 << 1;
pub const BTP_DELETED: u16 = 1 << 2;
pub const BTP_META: u16 = 1 << 3;
pub const BTP_HALF_DEAD: u16 = 1 << 4;
pub const BTP_SPLIT_END: u16 = 1 << 5;
pub const BTP_HAS_GARBAGE: u16 = 1 << 6;
pub const BTP_INCOMPLETE_SPLIT: u16 = 1 << 7;
pub const BTP_HAS_FULLXID: u16 = 1 << 8;

pub const BTREE_METAPAGE: u32 = 0;
pub const BTREE_MAGIC: u32 = 0x053162;
pub const BTREE_VERSION: u32 = 4;
pub const BTREE_NOVAC_VERSION: u32 = 3;
pub const P_NONE: u32 = 0;
pub const P_HIKEY: u16 = 1;
pub const P_FIRSTKEY: u16 = 2;

pub const BTREE_DEFAULT_FILLFACTOR: usize = 90;
pub const BTREE_NONLEAF_FILLFACTOR: usize = 70;
pub const BTREE_SINGLEVAL_FILLFACTOR: usize = 96;

/// `sizeof(BTPageOpaqueData)`.
const OPAQUE: usize = 16;
const SPECIAL: usize = BLCKSZ - OPAQUE;
const ITEMID: usize = 4;
/// `sizeof(ItemPointerData)`, `MAXALIGN(sizeof(ItemPointerData))`.
const TID_SIZE: usize = 6;
const TID_ALIGNED: usize = 8;
/// `sizeof(IndexTupleData)`.
const ITUP_HDR: usize = 8;

// IndexTupleData.t_info
const INDEX_SIZE_MASK: u16 = 0x1FFF;
const INDEX_ALT_TID_MASK: u16 = 0x2000;
const INDEX_VAR_MASK: u16 = 0x4000;
const INDEX_NULL_MASK: u16 = 0x8000;
// t_tid offset of pivot and posting tuples
const BT_OFFSET_MASK: u16 = 0x0FFF;
const BT_PIVOT_HEAP_TID_ATTR: u16 = 0x1000;
const BT_IS_POSTING: u16 = 0x2000;

/// `INDEX_MAX_KEYS`.
pub const INDEX_MAX_KEYS: usize = 32;

/// `BTMaxItemSize` and `BTMaxItemSizeNoHeapTid` for 8 kB pages.
pub const MAX_ITEM_SIZE: usize =
    maxalign_down((BLCKSZ - maxalign(page::HEADER_SIZE + 3 * ITEMID) - maxalign(OPAQUE)) / 3)
        - TID_ALIGNED;
pub const MAX_ITEM_SIZE_NO_HEAP_TID: usize =
    maxalign_down((BLCKSZ - maxalign(page::HEADER_SIZE + 3 * ITEMID) - maxalign(OPAQUE)) / 3);

pub(crate) const fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}
pub(crate) const fn maxalign_down(n: usize) -> usize {
    n & !7
}

pub type Page = Box<[u8; BLCKSZ]>;
/// A leaf page reached by a descent: its block, a copy (none for an
/// insert's descent that found its leaf held in place), and the path
/// (parent block, downlink offset), root first.
pub(crate) type Descent = (u32, Option<Page>, Vec<(u32, u16)>);

pub(crate) fn new_page() -> Page {
    Box::new([0u8; BLCKSZ])
}

/// One key column: the opclass's comparison proc (`BTORDER_PROC`, two
/// arguments, returns int4) and the `indoption` bits.
#[derive(Clone, Debug)]
pub struct KeyCol {
    pub cmp: types::Support,
    pub desc: bool,
    pub nulls_first: bool,
}

/// What an index operation needs to know about a btree index (the
/// relcache entry's `rd_att`, `rd_indoption`, `rd_support`, reloptions).
#[derive(Clone, Debug)]
pub struct BtIndex {
    pub loc: RelFileLocator,
    /// For error messages.
    pub name: String,
    pub heap_name: String,
    /// All columns, key columns first (INCLUDE columns after).
    pub atts: Vec<Attr>,
    pub keys: Vec<KeyCol>,
    pub unique: bool,
    pub nulls_not_distinct: bool,
    /// Leaf fillfactor in percent (reloption `fillfactor`).
    pub fillfactor: usize,
    /// Reloption `deduplicate_items`.
    pub deduplicate: bool,
    /// The encoding its text is stored in ([`crate::dbenc`], [`Cluster::db_encoding`]).
    pub enc: &'static str,
    /// Types nested in its columns ([`crate::dbenc::index_shapes`]).
    pub shapes: crate::dbenc::Shapes,
}

impl BtIndex {
    /// `index_form_tuple` with text in the database encoding.
    pub(crate) fn form(&self, values: &[Option<Datum>], tid: Tid) -> Result<Vec<u8>> {
        form_tuple(
            &self.atts,
            &crate::dbenc::to_disk(
                || self.enc,
                None,
                &crate::dbenc::shapes_types(&self.shapes),
                &self.atts,
                values,
            )?,
            tid,
        )
    }

    /// Column `i`'s value as read from disk, text back in UTF8.
    fn decode_col(&self, i: usize, v: &mut Option<Datum>) -> Result<()> {
        crate::dbenc::from_disk(
            || self.enc,
            None,
            &crate::dbenc::shapes_types(&self.shapes),
            &self.atts[i..=i],
            std::slice::from_mut(v),
        )
    }

    /// [`deform`], text back in UTF8.
    pub fn deform(&self, t: &[u8], n: usize) -> Result<Vec<Option<Datum>>> {
        let mut v = Vec::with_capacity(n);
        self.deform_into(t, n, &mut v)?;
        Ok(v)
    }

    /// [`Self::deform`] into `out` (cleared first), reusing its room.
    pub fn deform_into(&self, t: &[u8], n: usize, out: &mut Vec<Option<Datum>>) -> Result<()> {
        out.clear();
        let mut cur = AttCursor::new(t)?;
        for a in self.atts.iter().take(n) {
            // (an index-only scan's usual integer keys: loaded in line)
            let v = match a.byval && a.len > 0 {
                true => cur.next_fixed(a)?.map(|b| {
                    Datum::ByVal(match b.len() {
                        4 => u32::from_le_bytes(b.try_into().unwrap()) as u64,
                        8 => u64::from_le_bytes(b.try_into().unwrap()),
                        2 => u16::from_le_bytes(b.try_into().unwrap()) as u64,
                        _ => b[0] as u64,
                    })
                }),
                false => cur.next(a)?,
            };
            out.push(v);
        }
        // (per tuple of an index-only scan: no per-column check in a UTF8
        // database)
        if !types::mb::stored_differently(self.enc) {
            return Ok(());
        }
        crate::dbenc::from_disk(
            || self.enc,
            None,
            &crate::dbenc::shapes_types(&self.shapes),
            &self.atts,
            out,
        )
    }

    /// Columns `cols` (index column, offset as [`cache_offsets`] gives
    /// it), all by-value and fixed-width, appended to `out`: false
    /// (nothing done) for a tuple with NULLs.
    #[inline]
    pub fn deform_fixed(
        &self,
        t: &[u8],
        cols: &[(usize, usize)],
        out: &mut Vec<Option<Datum>>,
    ) -> Result<bool> {
        if has_nulls(t) {
            return Ok(false);
        }
        let tp = t.get(ITUP_HDR..).ok_or_else(|| corrupted(t))?;
        for &(j, off) in cols {
            let b = tp
                .get(off..off + self.atts[j].len as usize)
                .ok_or_else(|| corrupted(t))?;
            out.push(Some(Datum::ByVal(match b.len() {
                4 => u32::from_le_bytes(b.try_into().unwrap()) as u64,
                8 => u64::from_le_bytes(b.try_into().unwrap()),
                2 => u16::from_le_bytes(b.try_into().unwrap()) as u64,
                _ => b[0] as u64,
            })));
        }
        Ok(true)
    }

    fn nkeyatts(&self) -> usize {
        self.keys.len()
    }
    fn natts(&self) -> usize {
        self.atts.len()
    }
}

// --- page special space and metapage ---

pub(crate) fn opaque_prev(p: &[u8]) -> u32 {
    u32_at(p, SPECIAL)
}
pub(crate) fn opaque_next(p: &[u8]) -> u32 {
    u32_at(p, SPECIAL + 4)
}
pub(crate) fn opaque_level(p: &[u8]) -> u32 {
    u32_at(p, SPECIAL + 8)
}
pub(crate) fn opaque_flags(p: &[u8]) -> u16 {
    u16_at(p, SPECIAL + 12)
}
pub(crate) fn set_prev(p: &mut [u8], v: u32) {
    p[SPECIAL..SPECIAL + 4].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn set_next(p: &mut [u8], v: u32) {
    p[SPECIAL + 4..SPECIAL + 8].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn set_level(p: &mut [u8], v: u32) {
    p[SPECIAL + 8..SPECIAL + 12].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn set_flags(p: &mut [u8], v: u16) {
    p[SPECIAL + 12..SPECIAL + 14].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn set_cycleid(p: &mut [u8], v: u16) {
    p[SPECIAL + 14..SPECIAL + 16].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn cycleid_of(p: &[u8]) -> u16 {
    u16::from_le_bytes([p[SPECIAL + 14], p[SPECIAL + 15]])
}
pub(crate) fn is_leaf(p: &[u8]) -> bool {
    opaque_flags(p) & BTP_LEAF != 0
}
pub(crate) fn is_rightmost(p: &[u8]) -> bool {
    opaque_next(p) == P_NONE
}
pub(crate) fn is_leftmost(p: &[u8]) -> bool {
    opaque_prev(p) == P_NONE
}
pub(crate) fn ignore(p: &[u8]) -> bool {
    opaque_flags(p) & (BTP_DELETED | BTP_HALF_DEAD) != 0
}
/// `P_FIRSTDATAKEY`.
pub(crate) fn first_data_key(p: &[u8]) -> u16 {
    if is_rightmost(p) { P_HIKEY } else { P_FIRSTKEY }
}

/// `_bt_pageinit`.
pub(crate) fn pageinit(p: &mut [u8]) {
    page::init(p, OPAQUE);
}

/// `_bt_initmetapage`.
pub fn init_metapage(p: &mut [u8], root: u32, level: u32, allequalimage: bool) {
    pageinit(p);
    let m = page::HEADER_SIZE;
    for (i, w) in [BTREE_MAGIC, BTREE_VERSION, root, level, root, level, 0]
        .iter()
        .enumerate()
    {
        p[m + 4 * i..m + 4 * i + 4].copy_from_slice(&w.to_le_bytes());
    }
    p[m + 32..m + 40].copy_from_slice(&(-1.0f64).to_le_bytes());
    p[m + 40] = allequalimage as u8;
    page::set_lower(p, (m + 48) as u16);
    set_flags(p, BTP_META);
}

/// `BTMetaPageData`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meta {
    pub version: u32,
    pub root: u32,
    pub level: u32,
    pub fastroot: u32,
    pub fastlevel: u32,
    pub allequalimage: bool,
}

const META: usize = page::HEADER_SIZE;

/// `_bt_getmeta`: check and read the metapage.
pub fn read_meta(p: &[u8], name: &str) -> Result<Meta> {
    if opaque_flags(p) & BTP_META == 0 || u32_at(p, META) != BTREE_MAGIC {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" is not a btree", name
        ));
    }
    let version = u32_at(p, META + 4);
    if version != BTREE_VERSION {
        // ponytail: v2/v3 indexes (no heap TID in the key space) only come
        // from pg_upgrade of old clusters; REINDEX makes them v4.
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "version mismatch in index \"%s\": file version %d, current version %d, minimal supported version %d",
            name,
            version as i32,
            BTREE_VERSION as i32,
            BTREE_VERSION as i32
        ));
    }
    Ok(Meta {
        version,
        root: u32_at(p, META + 8),
        level: u32_at(p, META + 12),
        fastroot: u32_at(p, META + 16),
        fastlevel: u32_at(p, META + 20),
        allequalimage: p[META + 40] != 0,
    })
}

pub(crate) fn write_meta(p: &mut [u8], m: &Meta) {
    for (i, w) in [m.root, m.level, m.fastroot, m.fastlevel]
        .iter()
        .enumerate()
    {
        let at = META + 8 + 4 * i;
        p[at..at + 4].copy_from_slice(&w.to_le_bytes());
    }
}

// --- index tuples ---

#[inline(always)]
pub(crate) fn read_tid(b: &[u8], at: usize) -> Tid {
    let b: &[u8; 6] = b[at..at + 6].try_into().unwrap();
    (
        (u16::from_le_bytes([b[0], b[1]]) as u32) << 16 | u16::from_le_bytes([b[2], b[3]]) as u32,
        u16::from_le_bytes([b[4], b[5]]),
    )
}
pub(crate) fn write_tid(b: &mut [u8], at: usize, (blk, off): Tid) {
    b[at..at + 2].copy_from_slice(&((blk >> 16) as u16).to_le_bytes());
    b[at + 2..at + 4].copy_from_slice(&(blk as u16).to_le_bytes());
    b[at + 4..at + 6].copy_from_slice(&off.to_le_bytes());
}
fn t_info(t: &[u8]) -> u16 {
    u16_at(t, 6)
}
fn set_t_info(t: &mut [u8], v: u16) {
    t[6..8].copy_from_slice(&v.to_le_bytes());
}
/// `IndexTupleSize`.
pub fn tuple_size(t: &[u8]) -> usize {
    (t_info(t) & INDEX_SIZE_MASK) as usize
}
fn set_size(t: &mut [u8], n: usize) {
    set_t_info(t, t_info(t) & !INDEX_SIZE_MASK | n as u16);
}
fn tid_block(t: &[u8]) -> u32 {
    read_tid(t, 0).0
}
fn tid_off(t: &[u8]) -> u16 {
    u16_at(t, 4)
}
fn set_tid_block(t: &mut [u8], b: u32) {
    t[0..2].copy_from_slice(&((b >> 16) as u16).to_le_bytes());
    t[2..4].copy_from_slice(&(b as u16).to_le_bytes());
}
fn set_tid_off(t: &mut [u8], o: u16) {
    t[4..6].copy_from_slice(&o.to_le_bytes());
}
/// A half-dead leaf's high key: an empty pivot whose t_tid names the
/// subtree's top parent (`BTreeTupleSetTopParent`; `u32::MAX` = none).
pub(crate) fn top_parent_tuple(topparent: u32) -> [u8; 8] {
    let mut t = [0u8; 8];
    t[6..8].copy_from_slice(&(ITUP_HDR as u16).to_le_bytes());
    set_tid_block(&mut t, topparent);
    set_natts(&mut t, 0, false);
    t
}
/// `BTreeTupleIsPivot`.
pub fn is_pivot(t: &[u8]) -> bool {
    t_info(t) & INDEX_ALT_TID_MASK != 0 && tid_off(t) & BT_IS_POSTING == 0
}
/// `BTreeTupleIsPosting`.
pub fn is_posting(t: &[u8]) -> bool {
    t_info(t) & INDEX_ALT_TID_MASK != 0 && tid_off(t) & BT_IS_POSTING != 0
}
/// `BTreeTupleGetNAtts`.
pub fn tuple_natts(t: &[u8], ix: &BtIndex) -> usize {
    if is_pivot(t) {
        (tid_off(t) & BT_OFFSET_MASK) as usize
    } else {
        ix.natts()
    }
}
/// `BTreeTupleGetNPosting`.
pub fn nposting(t: &[u8]) -> usize {
    (tid_off(t) & BT_OFFSET_MASK) as usize
}
/// `BTreeTupleGetPostingOffset`.
fn posting_offset(t: &[u8]) -> usize {
    tid_block(t) as usize
}
/// `BTreeTupleGetPostingN`.
pub fn posting_tid(t: &[u8], n: usize) -> Tid {
    read_tid(t, posting_offset(t) + n * TID_SIZE)
}
/// `BTreeTupleGetHeapTID`.
pub fn heap_tid(t: &[u8]) -> Option<Tid> {
    if is_pivot(t) {
        (tid_off(t) & BT_PIVOT_HEAP_TID_ATTR != 0).then(|| read_tid(t, tuple_size(t) - TID_SIZE))
    } else if is_posting(t) {
        Some(posting_tid(t, 0))
    } else {
        Some(read_tid(t, 0))
    }
}
/// `BTreeTupleGetMaxHeapTID`.
pub fn max_heap_tid(t: &[u8]) -> Tid {
    if is_posting(t) {
        posting_tid(t, nposting(t) - 1)
    } else {
        read_tid(t, 0)
    }
}
/// The heap TIDs of a leaf tuple.
pub fn heap_tids(t: &[u8]) -> Vec<Tid> {
    let mut v = Vec::new();
    push_heap_tids(t, &mut v);
    v
}
/// [`heap_tids`] appended to `out`.
pub fn push_heap_tids(t: &[u8], out: &mut Vec<Tid>) {
    if is_posting(t) {
        out.extend((0..nposting(t)).map(|n| posting_tid(t, n)));
    } else {
        out.push(read_tid(t, 0));
    }
}
/// `BTreeTupleGetDownLink`.
pub fn downlink(t: &[u8]) -> u32 {
    tid_block(t)
}
fn set_downlink(t: &mut [u8], b: u32) {
    set_tid_block(t, b);
}
/// `BTreeTupleSetNAtts`.
fn set_natts(t: &mut [u8], n: usize, heaptid: bool) {
    set_t_info(t, t_info(t) | INDEX_ALT_TID_MASK);
    let mut v = n as u16;
    if heaptid {
        v |= BT_PIVOT_HEAP_TID_ATTR;
    }
    set_tid_off(t, v);
}

/// `TOAST_INDEX_TARGET` (heaptoast.h): `MaxHeapTupleSize / 16`.
const TOAST_INDEX_TARGET: usize = (BLCKSZ - 32) / 16;

/// `index_form_tuple`: header, null bitmap if any value is NULL, the
/// values as `heap_fill_tuple` lays them out; the size is MAXALIGNed.
/// Varlena values over `TOAST_INDEX_TARGET` with EXTENDED/MAIN storage
/// are compressed inline (`TOAST_INDEX_HACK`; matches
/// access/common/indextuple.c index_form_tuple_context).
pub fn form_tuple(atts: &[Attr], values: &[Option<Datum>], tid: Tid) -> Result<Vec<u8>> {
    if atts.len() > INDEX_MAX_KEYS {
        return Err(error!(
            sqlstate::TOO_MANY_COLUMNS,
            "number of index columns (%d) exceeds limit (%d)",
            atts.len() as i32,
            INDEX_MAX_KEYS as i32
        ));
    }
    let hasnull = values.iter().any(Option::is_none);
    let hoff = if hasnull { 16 } else { 8 };
    fn big<'v>(a: &Attr, v: &'v Option<Datum>) -> Option<&'v Datum> {
        v.as_ref().filter(|v| {
            a.len == -1
                && matches!(a.storage, b'x' | b'm')
                && v.as_bytes().len() + 4 > TOAST_INDEX_TARGET
        })
    }
    let mut raw = Vec::new();
    if atts.iter().zip(values).any(|(a, v)| big(a, v).is_some()) {
        for (a, v) in atts.iter().zip(values) {
            // ponytail: always lz4 (default_toast_compression's default); stock
            // uses the column's attcompression or the session's
            // default_toast_compression (it reads either back).
            raw.push(match big(a, v) {
                Some(v) => crate::toast::compress_datum(v.as_bytes(), b'l')?,
                None => None,
            });
        }
    }
    // room for the data as laid out (alignment padding, varlena headers)
    let room = (atts.iter().zip(values))
        .map(|(a, v)| match v {
            None => 0,
            Some(_) if a.len > 0 => a.len as usize + 7,
            Some(v) => v.bytes().map_or(8, <[u8]>::len) + 7,
        })
        .sum::<usize>();
    let mut t = Vec::with_capacity(maxalign(hoff + room));
    t.resize(hoff, 0);
    let mask = crate::heap::fill_data(atts, values, &raw, &mut t, hasnull.then_some(ITUP_HDR))?;
    let size = maxalign(t.len());
    t.resize(size, 0);
    if size > INDEX_SIZE_MASK as usize {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "index row requires %zu bytes, maximum size is %zu", size, INDEX_SIZE_MASK as usize
        ));
    }
    let mut info = size as u16;
    if hasnull {
        info |= INDEX_NULL_MASK;
    }
    if mask & crate::heap::HEAP_HASVARWIDTH != 0 {
        info |= INDEX_VAR_MASK;
    }
    write_tid(&mut t, 0, tid);
    set_t_info(&mut t, info);
    Ok(t)
}

/// `index_deform_tuple` of the first `n` columns (detoasted: compressed
/// values are decompressed).
pub fn deform(t: &[u8], atts: &[Attr], n: usize) -> Result<Vec<Option<Datum>>> {
    let mut cur = AttCursor::new(t)?;
    atts.iter().take(n).map(|a| cur.next(a)).collect()
}

/// `index_getattr` one column after another: the next column of an index
/// tuple, no vector of all of them (`_bt_compare` reads only up to the
/// first unequal key).
pub(crate) struct AttCursor<'a> {
    t: &'a [u8],
    tp: &'a [u8],
    hasnull: bool,
    off: usize,
    i: usize,
}

impl<'a> AttCursor<'a> {
    #[inline]
    pub(crate) fn new(t: &'a [u8]) -> Result<AttCursor<'a>> {
        let hasnull = t_info(t) & INDEX_NULL_MASK != 0;
        let hoff = if hasnull { 16 } else { 8 };
        let tp = t.get(hoff..).ok_or_else(|| corrupted(t))?;
        Ok(AttCursor {
            t,
            tp,
            hasnull,
            off: 0,
            i: 0,
        })
    }

    /// Column `self.i`'s stored bytes, for a fixed-width column `a`
    /// (`a.len > 0`; `index_getattr` with no Datum made), then on to the next.
    #[inline]
    pub(crate) fn next_fixed(&mut self, a: &Attr) -> Result<Option<&'a [u8]>> {
        let i = self.i;
        self.i += 1;
        if self.hasnull && self.t[ITUP_HDR + i / 8] & (1 << (i % 8)) == 0 {
            return Ok(None);
        }
        let mask = crate::heap::alignby(a.align) - 1;
        let off = (self.off + mask) & !mask;
        let len = a.len as usize;
        let b = (self.tp.get(off..off + len)).ok_or_else(|| corrupted(self.t))?;
        self.off = off + len;
        Ok(Some(b))
    }

    /// Column `self.i` (described by `a`), then on to the next.
    pub(crate) fn next(&mut self, a: &Attr) -> Result<Option<Datum>> {
        use types::varlena::Varlena;
        let (t, tp, i) = (self.t, self.tp, self.i);
        self.i += 1;
        let bad = || corrupted(t);
        if self.hasnull && t[ITUP_HDR + i / 8] & (1 << (i % 8)) == 0 {
            return Ok(None);
        }
        let off = &mut self.off;
        let v = if a.len > 0 {
            let mask = crate::heap::alignby(a.align) - 1;
            *off = (*off + mask) & !mask;
            let len = a.len as usize;
            let b = tp.get(*off..*off + len).ok_or_else(bad)?;
            *off += len;
            if a.byval {
                // (fixed-size loads, no copy of a variable length)
                Datum::ByVal(match b.len() {
                    1 => b[0] as u64,
                    2 => u16::from_le_bytes([b[0], b[1]]) as u64,
                    4 => u32::from_le_bytes(b[..4].try_into().unwrap()) as u64,
                    8 => u64::from_le_bytes(b[..8].try_into().unwrap()),
                    _ => {
                        let mut w = [0u8; 8];
                        w[..len.min(8)].copy_from_slice(&b[..len.min(8)]);
                        u64::from_le_bytes(w)
                    }
                })
            } else {
                Datum::from_bytes(b)
            }
        } else if a.len == -1 {
            if *tp.get(*off).ok_or_else(bad)? & 1 == 0 {
                *off = off.next_multiple_of(crate::heap::alignby(a.align));
            }
            let rest = tp.get(*off..).ok_or_else(bad)?;
            let size = types::varlena::total_size(rest).ok_or_else(bad)?;
            let (v, _) = types::varlena::parse(rest)?;
            *off += size;
            match v {
                Varlena::Plain(p) => Datum::from_bytes(p),
                Varlena::Compressed { tcinfo, data } => {
                    Datum::from_bytes(types::varlena::decompress(tcinfo, data)?)
                }
                Varlena::External(_) => return Err(bad()),
            }
        } else {
            let rest = tp.get(*off..).ok_or_else(bad)?;
            let len = rest.iter().position(|&c| c == 0).ok_or_else(bad)?;
            *off += len + 1;
            Datum::from_bytes(&rest[..len])
        };
        Ok(Some(v))
    }
}

/// `IndexTupleHasNulls`.
pub(crate) fn has_nulls(t: &[u8]) -> bool {
    t_info(t) & INDEX_NULL_MASK != 0
}

fn corrupted(t: &[u8]) -> PgError {
    error!(
        sqlstate::INDEX_CORRUPTED,
        "corrupted index tuple of size %zu",
        t.len()
    )
}

/// `datum_image_eq`.
fn image_eq(a: &Datum, b: &Datum, att: &Attr) -> bool {
    match (a, b) {
        (Datum::ByVal(x), Datum::ByVal(y)) => {
            let bits = 8 * (att.len.clamp(1, 8) as u32);
            let mask = if bits == 64 { !0 } else { (1u64 << bits) - 1 };
            x & mask == y & mask
        }
        _ => a.as_bytes() == b.as_bytes(),
    }
}

/// `_bt_keep_natts_fast`: 1 + the number of leading key columns whose
/// values are image-equal.
pub(crate) fn keep_natts_fast(ix: &BtIndex, a: &[u8], b: &[u8]) -> Result<usize> {
    let n = ix.nkeyatts();
    let (na, nb) = (n.min(tuple_natts(a, ix)), n.min(tuple_natts(b, ix)));
    let (mut ca, mut cb) = (AttCursor::new(a)?, AttCursor::new(b)?);
    let mut keep = 1;
    for (i, att) in ix.atts[..n].iter().enumerate() {
        // (a truncated column counts as NULL)
        let eq = if att.len > 0 {
            // a fixed-width column's image is its stored bytes
            let x = if i < na { ca.next_fixed(att)? } else { None };
            let y = if i < nb { cb.next_fixed(att)? } else { None };
            x == y
        } else {
            let x = if i < na { ca.next(att)? } else { None };
            let y = if i < nb { cb.next(att)? } else { None };
            match (x, y) {
                (None, None) => true,
                (Some(x), Some(y)) => image_eq(&x, &y, att),
                _ => false,
            }
        };
        if !eq {
            break;
        }
        keep += 1;
    }
    Ok(keep)
}

/// `_bt_keep_natts`: like [`keep_natts_fast`] but with the opclass's
/// equality (they agree when `allequalimage`).
fn keep_natts(ix: &BtIndex, a: &[u8], b: &[u8]) -> Result<usize> {
    let n = ix.nkeyatts();
    let va = deform(a, &ix.atts, n)?;
    let vb = deform(b, &ix.atts, n)?;
    let mut keep = 1;
    for (i, k) in ix.keys.iter().enumerate() {
        match (&va[i], &vb[i]) {
            (None, None) => {}
            (Some(x), Some(y)) if call_cmp(k, x, y)? == 0 => {}
            _ => break,
        }
        keep += 1;
    }
    Ok(keep)
}

pub(crate) fn call_cmp(k: &KeyCol, a: &Datum, b: &Datum) -> Result<i32> {
    support_cmp(&k.cmp, a, b)
}

/// `cmp.compare(a, b)`, the common built-in integer comparators inlined
/// (no argument clones, no call through the pointer), as the executor's
/// sort comparisons do.
pub(crate) fn support_cmp(cmp: &types::Support, a: &Datum, b: &Datum) -> Result<i32> {
    Fast::of(cmp).cmp(cmp, a, b)
}

/// A comparison proc resolved once (a `ScanKey`'s `sk_func`): the common
/// built-in integer comparators (btint2cmp, btint4cmp, date_cmp, btoidcmp,
/// btint8cmp, timestamp(tz)_cmp) compare the values in place, from the
/// index tuple's bytes; `Call` calls the [`types::Support`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fast {
    I16,
    I32,
    U32,
    I64,
    #[default]
    Call,
}

impl Fast {
    /// What `cmp` is (a few pointer comparisons: resolve it once per key).
    pub fn of(cmp: &types::Support) -> Fast {
        static INLINE: std::sync::LazyLock<Vec<(types::Support, Fast)>> =
            std::sync::LazyLock::new(|| {
                [
                    ("btint4cmp", Fast::I32),
                    ("date_cmp", Fast::I32),
                    ("btint8cmp", Fast::I64),
                    ("timestamp_cmp", Fast::I64),
                    ("timestamptz_cmp", Fast::I64),
                    ("btint2cmp", Fast::I16),
                    ("btoidcmp", Fast::U32),
                ]
                .into_iter()
                .filter_map(|(f, k)| Some((types::builtin(f)?.into(), k)))
                .collect()
            });
        (INLINE.iter())
            .find(|(f, _)| f.same(cmp))
            .map_or(Fast::Call, |&(_, k)| k)
    }

    /// The value's byte width, for an inline kind.
    fn width(self) -> usize {
        match self {
            Fast::I16 => 2,
            Fast::I32 | Fast::U32 => 4,
            Fast::I64 => 8,
            Fast::Call => 0,
        }
    }

    /// Whether index column `a`'s stored values compare in place.
    pub(crate) fn inline_for(self, a: &Attr) -> bool {
        self != Fast::Call && a.byval && a.len as usize == self.width()
    }

    /// `cmp(a, b)` (`cmp` is what `self` was resolved from).
    #[inline]
    pub(crate) fn cmp(self, cmp: &types::Support, a: &Datum, b: &Datum) -> Result<i32> {
        match (self, a, b) {
            (Fast::Call, _, _) => cmp.compare(a, b),
            (_, Datum::ByVal(x), Datum::ByVal(y)) => Ok(self.words(*x, *y)),
            _ => cmp.compare(a, b),
        }
    }

    /// Two by-value words compared as this kind.
    #[inline]
    fn words(self, x: u64, y: u64) -> i32 {
        (match self {
            Fast::I16 => (x as i16).cmp(&(y as i16)),
            Fast::I32 => (x as i32).cmp(&(y as i32)),
            Fast::U32 => (x as u32).cmp(&(y as u32)),
            _ => (x as i64).cmp(&(y as i64)),
        }) as i32
    }

    /// A stored value (its `width()` little-endian bytes) against word `y`.
    #[inline]
    pub(crate) fn raw(self, v: &[u8], y: u64) -> i32 {
        // (fixed-size loads, no copy of a variable length)
        let x = match self {
            Fast::I16 => u16::from_le_bytes([v[0], v[1]]) as u64,
            Fast::I32 | Fast::U32 => u32::from_le_bytes(v[..4].try_into().unwrap()) as u64,
            _ => u64::from_le_bytes(v[..8].try_into().unwrap()),
        };
        self.words(x, y)
    }
}

/// `ApplySortComparator` for one key column.
pub fn sort_cmp(k: &KeyCol, a: Option<&Datum>, b: Option<&Datum>) -> Result<i32> {
    Ok(match (a, b) {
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
        (Some(a), Some(b)) => {
            let c = call_cmp(k, a, b)?;
            if k.desc { -c.signum() } else { c.signum() }
        }
    })
}

/// `index_truncate_tuple`: the first `n` columns of `t`, with its t_tid.
fn truncate_tuple(ix: &BtIndex, t: &[u8], n: usize) -> Result<Vec<u8>> {
    if n == ix.natts() {
        return Ok(t[..tuple_size(t)].to_vec());
    }
    let vals = deform(t, &ix.atts, n)?;
    let mut out = form_tuple(&ix.atts[..n], &vals, (0, 0))?;
    out[0..6].copy_from_slice(&t[0..6]);
    Ok(out)
}

/// `_bt_truncate`: the new high key between `lastleft` and `firstright`:
/// `firstright` cut to the key columns needed to tell them apart, with
/// `lastleft`'s max heap TID appended if all key columns are equal.
pub(crate) fn truncate(ix: &BtIndex, lastleft: &[u8], firstright: &[u8]) -> Result<Vec<u8>> {
    let nkeyatts = ix.nkeyatts();
    let keepnatts = keep_natts(ix, lastleft, firstright)?;
    let mut pivot = truncate_tuple(ix, firstright, keepnatts.min(nkeyatts))?;
    if is_posting(&pivot) {
        let n = maxalign(posting_offset(firstright));
        set_size(&mut pivot, n);
        pivot.truncate(n);
    }
    if keepnatts <= nkeyatts {
        set_natts(&mut pivot, keepnatts, false);
        return Ok(pivot);
    }
    let base = maxalign(tuple_size(&pivot));
    let newsize = base + TID_ALIGNED;
    let mut tidpivot = vec![0u8; newsize];
    tidpivot[..base].copy_from_slice(&pivot[..base]);
    set_size(&mut tidpivot, newsize);
    set_natts(&mut tidpivot, nkeyatts, true);
    write_tid(&mut tidpivot, newsize - TID_SIZE, max_heap_tid(lastleft));
    Ok(tidpivot)
}

/// `_bt_form_posting`: `base`'s key with `htids` (one TID: a plain tuple).
pub fn form_posting(base: &[u8], htids: &[Tid]) -> Vec<u8> {
    let mut raw = vec![0u8; htids.len() * TID_SIZE];
    for (i, &tid) in htids.iter().enumerate() {
        write_tid(&mut raw, i * TID_SIZE, tid);
    }
    let mut t = Vec::new();
    form_posting_into(base, &raw, &mut t);
    t
}

/// [`form_posting`] into `t` (cleared first), the TIDs as stored
/// (`ItemPointerData`s, as a posting list holds them).
pub(crate) fn form_posting_into(base: &[u8], raw: &[u8], t: &mut Vec<u8>) {
    let n = raw.len() / TID_SIZE;
    let keysize = if is_posting(base) {
        posting_offset(base)
    } else {
        tuple_size(base)
    };
    let newsize = if n > 1 {
        maxalign(keysize + raw.len())
    } else {
        keysize
    };
    t.clear();
    t.extend_from_slice(&base[..keysize]);
    t.resize(newsize, 0);
    set_size(t, newsize);
    let info = t_info(t);
    if n > 1 {
        set_t_info(t, info | INDEX_ALT_TID_MASK);
        set_tid_off(t, n as u16 | BT_IS_POSTING);
        set_tid_block(t, keysize as u32);
        t[keysize..keysize + raw.len()].copy_from_slice(raw);
    } else {
        set_t_info(t, info & !INDEX_ALT_TID_MASK);
        t[..TID_SIZE].copy_from_slice(&raw[..TID_SIZE]);
    }
}

/// A leaf tuple's heap TIDs as stored, appended to `out`.
pub(crate) fn push_heap_tid_bytes(t: &[u8], out: &mut Vec<u8>) {
    if is_posting(t) {
        let at = posting_offset(t);
        out.extend_from_slice(&t[at..at + nposting(t) * TID_SIZE]);
    } else {
        out.extend_from_slice(&t[..TID_SIZE]);
    }
}

// --- page items (bufpage.c, for index pages) ---

/// The item at line pointer `off` (`PageGetItem`, `lp_len` bytes).
pub fn item(p: &[u8], off: u16) -> &[u8] {
    let id = page::item_id(p, off);
    &p[id.off as usize..id.off as usize + id.len as usize]
}

fn item_is_dead(p: &[u8], off: u16) -> bool {
    page::item_id(p, off).flags == page::LP_DEAD
}

/// `ItemIdMarkDead` and friends: line pointer `n`'s flags.
pub(crate) fn set_item_flags(p: &mut [u8], n: u16, flags: u8) {
    let at = page::HEADER_SIZE + (n as usize - 1) * 4;
    let w = u32_at(p, at) & !(3 << 15) | (flags as u32) << 15;
    p[at..at + 4].copy_from_slice(&w.to_le_bytes());
}

fn set_item_id(p: &mut [u8], n: u16, off: usize, len: usize) {
    let w = off as u32 & 0x7FFF | (page::LP_NORMAL as u32) << 15 | (len as u32) << 17;
    let at = page::HEADER_SIZE + (n as usize - 1) * ITEMID;
    p[at..at + 4].copy_from_slice(&w.to_le_bytes());
}

fn lower(p: &[u8]) -> usize {
    u16_at(p, 12) as usize
}
fn upper(p: &[u8]) -> usize {
    u16_at(p, 14) as usize
}
fn set_lower(p: &mut [u8], v: usize) {
    p[12..14].copy_from_slice(&(v as u16).to_le_bytes());
}
fn set_upper(p: &mut [u8], v: usize) {
    p[14..16].copy_from_slice(&(v as u16).to_le_bytes());
}

/// `PageGetFreeSpace`: room for one more item, line pointer deducted.
pub(crate) fn free_space(p: &[u8]) -> usize {
    (upper(p).saturating_sub(lower(p))).saturating_sub(ITEMID)
}
/// `PageGetExactFreeSpace`.
fn exact_free_space(p: &[u8]) -> usize {
    upper(p).saturating_sub(lower(p))
}

/// `PageAddItem(page, item, size, off, false, false)`: put `item` at line
/// pointer `off` (moving later ones up); `false` if it doesn't fit.
pub(crate) fn add_item(p: &mut [u8], item: &[u8], size: usize, off: u16) -> bool {
    let limit = page::max_offset(p) + 1;
    if off > limit {
        return false;
    }
    let low = lower(p) + ITEMID;
    let Some(up) = upper(p).checked_sub(maxalign(size)) else {
        return false;
    };
    if low > up {
        return false;
    }
    if off < limit {
        let at = page::HEADER_SIZE + (off as usize - 1) * ITEMID;
        let end = page::HEADER_SIZE + (limit as usize - 1) * ITEMID;
        p.copy_within(at..end, at + ITEMID);
    }
    set_item_id(p, off, up, size);
    p[up..up + size].copy_from_slice(&item[..size]);
    set_lower(p, low);
    set_upper(p, up);
    true
}

/// `PageIndexTupleOverwrite`.
pub(crate) fn overwrite_item(p: &mut [u8], off: u16, new: &[u8]) -> bool {
    let id = page::item_id(p, off);
    let (offset, oldsize) = (id.off as usize, maxalign(id.len as usize));
    let alignednew = maxalign(new.len());
    if alignednew > oldsize + (upper(p) - lower(p)) {
        return false;
    }
    let diff = oldsize as isize - alignednew as isize;
    if diff != 0 {
        let up = upper(p);
        p.copy_within(up..offset, (up as isize + diff) as usize);
        set_upper(p, (up as isize + diff) as usize);
        for i in 1..=page::max_offset(p) {
            let ii = page::item_id(p, i);
            if ii.len > 0 && ii.off as usize <= offset {
                let w = u32_at(p, page::HEADER_SIZE + (i as usize - 1) * 4);
                let new_off = (ii.off as isize + diff) as u32;
                let w = w & !0x7FFF | new_off & 0x7FFF;
                let at = page::HEADER_SIZE + (i as usize - 1) * 4;
                p[at..at + 4].copy_from_slice(&w.to_le_bytes());
            }
        }
    }
    let start = (offset as isize + diff) as usize;
    set_item_id(p, off, start, new.len());
    p[start..start + new.len()].copy_from_slice(new);
    true
}

/// A page with the given items removed: rebuilt in offset order.
// ponytail: not bufpage.c's compactify_tuples layout (only used to drop
// LP_DEAD items stock left); stock reads either.
fn delete_items(p: &mut [u8], dead: &[u16]) {
    let mut np = new_page();
    pageinit(&mut np[..]);
    np[0..12].copy_from_slice(&p[0..12]); // lsn, checksum, flags
    np[SPECIAL..].copy_from_slice(&p[SPECIAL..]);
    let mut n = 1;
    for off in 1..=page::max_offset(p) {
        if dead.contains(&off) {
            continue;
        }
        let it = item(p, off).to_vec();
        add_item(&mut np[..], &it, it.len(), n);
        n += 1;
    }
    p.copy_from_slice(&np[..]);
}

// --- insertion scan keys and comparisons (nbtsearch.c) ---

/// `BTScanInsertData`: a search key (one value per key column, `None` =
/// NULL) and how to position on it.
#[derive(Clone, Debug)]
pub struct ScanInsert {
    pub keys: Vec<Option<Datum>>,
    pub scantid: Option<Tid>,
    pub nextkey: bool,
    pub backward: bool,
    pub allequalimage: bool,
    pub anynullkeys: bool,
    /// Per key column, its comparison resolved ([`Fast::of`] of the
    /// column's `cmp`; `_bt_mkscankey`'s `sk_func`).
    pub fast: Vec<Fast>,
    /// The leading key columns [`compare`] reads in place from a tuple
    /// without NULLs ([`ScanInsert::prepare`]).
    pub inline: Vec<InlineKey>,
}

/// A key column compared in place: its offset in a tuple without NULLs
/// (`attcacheoff`), the comparison, the key's value, DESC.
#[derive(Clone, Copy, Debug)]
pub struct InlineKey {
    off: usize,
    fast: Fast,
    word: u64,
    desc: bool,
}

impl ScanInsert {
    /// Fill [`Self::inline`] for its keys: the leading columns that are
    /// fixed-width ([`cache_offsets`] `offs`), compare inline and have a
    /// non-NULL by-value key.
    pub fn prepare(&mut self, ix: &BtIndex, offs: &[usize]) {
        self.inline.clear();
        for (i, k) in self.keys.iter().enumerate() {
            let (Some(&off), Some(Datum::ByVal(w))) = (offs.get(i), k) else {
                break;
            };
            let fast = self.fast.get(i).copied().unwrap_or_default();
            if !fast.inline_for(&ix.atts[i]) {
                break;
            }
            self.inline.push(InlineKey {
                off,
                fast,
                word: *w,
                desc: ix.keys[i].desc,
            });
        }
    }
}

/// [`Fast::of`] each key column's comparison.
pub fn key_fast(ix: &BtIndex) -> Vec<Fast> {
    ix.keys.iter().map(|k| Fast::of(&k.cmp)).collect()
}

/// `attcacheoff`: the offsets of the leading fixed-width columns in a
/// tuple's data without NULLs.
pub fn cache_offsets(atts: &[Attr]) -> Vec<usize> {
    let mut off = 0;
    let mut v = Vec::new();
    for a in atts.iter().take_while(|a| a.len > 0) {
        let mask = crate::heap::alignby(a.align) - 1;
        off = (off + mask) & !mask;
        v.push(off);
        off += a.len as usize;
    }
    v
}

/// `_bt_mkscankey` for an index tuple.
pub fn mkscankey(ix: &BtIndex, t: &[u8], allequalimage: bool) -> Result<ScanInsert> {
    let n = ix.nkeyatts().min(tuple_natts(t, ix));
    let keys = ix.deform(t, n)?;
    let anynullkeys = keys.iter().any(Option::is_none) && !ix.nulls_not_distinct;
    let mut key = ScanInsert {
        keys,
        scantid: heap_tid(t),
        nextkey: false,
        backward: false,
        allequalimage,
        anynullkeys,
        fast: key_fast(ix),
        inline: Vec::with_capacity(n),
    };
    // (cache_offsets of the key columns, on the stack)
    let mut offs = [0usize; INDEX_MAX_KEYS];
    let mut nfixed = 0;
    let mut off = 0;
    for (a, o) in ix
        .atts
        .iter()
        .take(n)
        .take_while(|a| a.len > 0)
        .zip(&mut offs)
    {
        let mask = crate::heap::alignby(a.align) - 1;
        off = (off + mask) & !mask;
        *o = off;
        off += a.len as usize;
        nfixed += 1;
    }
    key.prepare(ix, &offs[..nfixed]);
    Ok(key)
}

/// `_bt_compare`: the key against the item at `off` (< 0, 0, > 0).
pub fn compare(ix: &BtIndex, key: &ScanInsert, p: &[u8], off: u16) -> Result<i32> {
    if !is_leaf(p) && off == first_data_key(p) {
        return Ok(1); // minus infinity
    }
    let t = item(p, off);
    let ntupatts = tuple_natts(t, ix);
    let ncmp = ntupatts.min(key.keys.len());
    // the leading integer columns in place (attcacheoff): no Datum, no call
    let mut done = 0;
    if !has_nulls(t) {
        let tp = &t[ITUP_HDR.min(t.len())..];
        for c in key.inline.iter().take(ncmp) {
            let v = (tp.get(c.off..c.off + c.fast.width())).ok_or_else(|| corrupted(t))?;
            let r = c.fast.raw(v, c.word);
            if r != 0 {
                return Ok(if c.desc { r } else { -r });
            }
            done += 1;
        }
    }
    // then column by column, like index_getattr: no vector per compare
    let mut cur = None;
    for (i, k) in ix.keys.iter().enumerate().take(ncmp).skip(done) {
        let a = &ix.atts[i];
        let cur = match &mut cur {
            Some(c) => c,
            None => {
                let c = cur.insert(AttCursor::new(t)?);
                for a in &ix.atts[..done] {
                    c.next_fixed(a)?;
                }
                c
            }
        };
        let fast = key.fast.get(i).copied().unwrap_or_default();
        // (a NULL column, or a tuple with NULLs)
        if let (true, Some(Datum::ByVal(arg))) = (fast.inline_for(a), &key.keys[i]) {
            let r = match cur.next_fixed(a)? {
                Some(b) => {
                    let r = fast.raw(b, *arg);
                    if k.desc { r } else { -r }
                }
                None if k.nulls_first => 1,
                None => -1,
            };
            if r != 0 {
                return Ok(r);
            }
            continue;
        }
        let mut v = cur.next(a)?;
        // (a by-value column is never in another encoding)
        if !a.byval {
            ix.decode_col(i, &mut v)?;
        }
        let r = match (&key.keys[i], &v) {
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
                let r = fast.cmp(&k.cmp, d, arg)?;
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

/// `_bt_binsrch`.
pub fn binsrch(ix: &BtIndex, key: &ScanInsert, p: &[u8]) -> Result<u16> {
    let mut low = first_data_key(p);
    let mut high = page::max_offset(p);
    if high < low {
        return Ok(low);
    }
    high += 1;
    let cmpval = if key.nextkey { 0 } else { 1 };
    while high > low {
        let mid = low + (high - low) / 2;
        if compare(ix, key, p, mid)? >= cmpval {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    if is_leaf(p) {
        return Ok(if key.backward { low - 1 } else { low });
    }
    Ok(low - 1)
}

// --- pages through the pool ---

/// The running btree VACUUMs' cycle ids, by index (nbtutils.c
/// `BTVacInfo`, `BtreeVacuumLock`). A split during a VACUUM stamps both
/// halves with its cycle id, so the scan goes back for entries a split
/// moved to a page it had passed (`btvacuumpage`'s backtracking).
#[derive(Default, Debug)]
pub(crate) struct VacuumCycles {
    /// (`cycle_ctr`, the running ones).
    m: std::sync::Mutex<(u16, std::collections::HashMap<RelFileLocator, u16>)>,
}

/// A running VACUUM's cycle id, until dropped (`_bt_end_vacuum`).
pub(crate) struct VacuumCycle<'a> {
    l: &'a VacuumCycles,
    rel: RelFileLocator,
    pub id: u16,
}

/// `MAX_BT_CYCLE_ID`.
const MAX_BT_CYCLE_ID: u16 = 0xFF7F;

impl VacuumCycles {
    fn lk(
        &self,
    ) -> std::sync::MutexGuard<'_, (u16, std::collections::HashMap<RelFileLocator, u16>)> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `_bt_vacuum_cycleid`: the running VACUUM's cycle id, or 0.
    pub fn cycleid(&self, rel: RelFileLocator) -> u16 {
        self.lk().1.get(&rel).copied().unwrap_or(0)
    }

    /// `_bt_start_vacuum`.
    pub fn start(&self, ix: &BtIndex) -> Result<VacuumCycle<'_>> {
        let mut m = self.lk();
        m.0 = m.0.wrapping_add(1);
        if m.0 == 0 || m.0 > MAX_BT_CYCLE_ID {
            m.0 = 1;
        }
        let id = m.0;
        if m.1.contains_key(&ix.loc) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "multiple active vacuums for index \"%s\"", &ix.name
            ));
        }
        m.1.insert(ix.loc, id);
        Ok(VacuumCycle {
            l: self,
            rel: ix.loc,
            id,
        })
    }
}

impl Drop for VacuumCycle<'_> {
    fn drop(&mut self) {
        self.l.lk().1.remove(&self.rel);
    }
}

/// An index's pages through the pool: copies read under a share lock
/// ([`Rel::read`]), pages held for change under their exclusive locks
/// ([`Rel::lock`] to [`Rel::unlock`], or the guard's end).
pub(crate) struct Rel<'a> {
    pub pool: &'a mut Pool,
    pub c: &'a Cluster,
    pub ix: &'a BtIndex,
    /// `xl_xid` of the WAL records written.
    pub xid: crate::TransactionId,
    /// Our top xid (0: none), for a temporary index's horizon.
    pub top_xid: crate::TransactionId,
}

impl Rel<'_> {
    /// Block `blk` changed under this lock with no record yet (LP_DEAD
    /// removal, deduplication: logged as images when the lock goes), so
    /// a record that replays on top of it must carry its image.
    pub fn unlogged(&self, blk: u32) -> u8 {
        if self.pool.has_unlogged(self.ix.loc, Fork::Main, blk) {
            crate::xlog::REGBUF_FORCE_IMAGE
        } else {
            0
        }
    }

    /// Insert an `RM_BTREE_ID` record; `blocks` (id, block, flags, data)
    /// in id order.
    pub fn log(
        &mut self,
        info: u8,
        main: Vec<u8>,
        blocks: impl IntoIterator<Item = (u8, u32, u8, Vec<u8>)>,
    ) -> Result<()> {
        let mut r = crate::xlog::Record::new(crate::xlog::RM_BTREE_ID, info, self.xid);
        r.main = main;
        let blocks = blocks.into_iter();
        r.blocks.reserve_exact(blocks.size_hint().0);
        for (id, blk, flags, data) in blocks {
            *r.block(id, self.ix.loc, Fork::Main, blk, flags) = data;
        }
        self.c.buffers.log(self.pool, &r).map(drop)
    }

    pub fn read(&self, blk: u32) -> Result<Page> {
        read_page(self.pool, self.c, self.ix, blk)
    }
    /// [`Rel::read`] into `p` (no page allocated: a descent's levels
    /// share one).
    pub fn read_into(&self, blk: u32, p: &mut Page) -> Result<()> {
        let c = self.c;
        (self.pool).get(&c.smgr, c.checksums(), self.ix.loc, Fork::Main, blk, p)?;
        check_page(self.ix, blk, &p[..])
    }
    /// [`Rel::lock`] into `p`.
    pub fn lock_into(&mut self, blk: u32, p: &mut Page) -> Result<()> {
        (self.pool).lock_page(&self.c.smgr, self.ix.loc, Fork::Main, blk)?;
        self.read_into(blk, p)
    }
    /// `_bt_getbuf(BT_WRITE)`: page `blk` locked for change from now on;
    /// a copy of it as locked.
    pub fn lock(&mut self, blk: u32) -> Result<Page> {
        (self.pool).lock_page(&self.c.smgr, self.ix.loc, Fork::Main, blk)?;
        self.read(blk)
    }
    /// `_bt_relbuf` of a page held for change (its changes no record
    /// covered logged first, as images).
    pub fn unlock(&mut self, blk: u32) -> Result<()> {
        (self.c.buffers).unlock(self.pool, self.ix.loc, Fork::Main, blk)
    }
    /// [`Rel::lock`] without the copy: the page as locked, in place.
    pub fn lock_in_place(&mut self, blk: u32) -> Result<&[u8; BLCKSZ]> {
        let p = (self.pool).lock_page(&self.c.smgr, self.ix.loc, Fork::Main, blk)?;
        check_page(self.ix, blk, &p[..])?;
        Ok(p)
    }
    /// Page `blk`, held for change already, in place.
    pub fn held(&mut self, blk: u32) -> Result<&[u8; BLCKSZ]> {
        (self.pool).lock_page(&self.c.smgr, self.ix.loc, Fork::Main, blk)
    }
    /// Page `blk`, held for change already, to change in place
    /// ([`Pool::held_mut`]): a record covering the change follows
    /// ([`Rel::log`]) before the lock goes.
    pub fn held_mut(&mut self, blk: u32) -> Result<&mut [u8; BLCKSZ]> {
        (self.pool).held_mut(&self.c.smgr, self.ix.loc, Fork::Main, blk)
    }
    pub fn write(&mut self, blk: u32, p: &[u8]) -> Result<()> {
        let dst = (self.pool).page(
            &self.c.smgr,
            self.c.checksums(),
            self.ix.loc,
            Fork::Main,
            blk,
        )?;
        dst.copy_from_slice(p);
        if blk == BTREE_METAPAGE {
            // the planner's cached heights may be stale now
            (self.c.bt_meta_gen).fetch_add(1, std::sync::atomic::Ordering::Release);
        }
        Ok(())
    }
    /// `_bt_allocbuf`: an initialized page, held for change: a
    /// recyclable one from the index's FSM (`GetFreeIndexPage`) if there
    /// is one free to lock at once (`_bt_conditionallockbuf`), else a new
    /// one at the end of the file.
    pub fn alloc(&mut self) -> Result<(u32, Page)> {
        let (c, loc) = (self.c, self.ix.loc);
        while let Some(blk) =
            crate::freespace::get_page_with_free_space(self.pool, c, loc, BLCKSZ / 2)?
        {
            // RecordUsedIndexPage
            crate::freespace::record(self.pool, c, loc, blk, 0)?;
            let held = self.pool.holds(loc, Fork::Main, blk);
            let Some(lp) = (self.pool).try_lock_page(&c.smgr, loc, Fork::Main, blk)? else {
                continue;
            };
            let mut p = new_page();
            p.copy_from_slice(&lp[..]);
            if !page::is_new(&p[..]) {
                // BTPageIsRecyclable: GlobalVisCheckRemovableFullXid on
                // the relation's horizon (a temporary one's: ours)
                let horizon = c.removable_horizon(loc, self.top_xid);
                if !vacuum::recyclable(c, &p[..], horizon) {
                    if !held {
                        self.unlock(blk)?;
                    }
                    continue;
                }
                // XLOG_BTREE_REUSE_PAGE (wal_level replica):
                // xl_btree_reuse_page {locator, block, snapshotConflictHorizon, isCatalogRel}
                if self.pool.needs_wal(&c.smgr, loc, Fork::Main) {
                    use crate::xlog::Put;
                    let mut r = crate::xlog::Record::new(crate::xlog::RM_BTREE_ID, 0xD0, self.xid);
                    r.main.u32(loc.spc).u32(loc.db).u32(loc.rel).u32(blk);
                    r.main
                        .extend_from_slice(&p[page::HEADER_SIZE..page::HEADER_SIZE + 8]);
                    // isCatalogRel: RelationIsAccessibleInLogicalDecoding, false until
                    // effective_wal_level can be logical (no logical slots yet)
                    r.main.u8(0);
                    self.c.buffers.log(self.pool, &r)?;
                }
            }
            pageinit(&mut p[..]);
            return Ok((blk, p));
        }
        let (blk, p) = self
            .pool
            .extend(&self.c.smgr, self.ix.loc, Fork::Main, pageinit)?;
        let mut out = new_page();
        out.copy_from_slice(&p[..]);
        Ok((blk, out))
    }
    /// The metapage's fields (`_bt_getmeta`), read in place.
    pub fn meta(&self) -> Result<Meta> {
        let (c, ix) = (self.c, self.ix);
        (self.pool).read_with(&c.smgr, ix.loc, Fork::Main, BTREE_METAPAGE, |p| {
            check_page(ix, BTREE_METAPAGE, &p[..])?;
            read_meta(&p[..], &ix.name)
        })?
    }

    /// `_bt_moveright`; `forupdate` finishes the incomplete splits met
    /// on the way (`stack`: the path to `blk`'s parent). A page held for
    /// change (the leaf an insert locked) is let go for its right
    /// sibling's lock (`_bt_relandgetbuf`).
    pub fn moveright(
        &mut self,
        key: &ScanInsert,
        mut blk: u32,
        mut p: Page,
        forupdate: bool,
        stack: &[(u32, u16)],
    ) -> Result<(u32, Page)> {
        let cmpval = if key.nextkey { 0 } else { 1 };
        let held = self.pool.holds(self.ix.loc, Fork::Main, blk);
        loop {
            if is_rightmost(&p[..]) {
                break;
            }
            if forupdate && opaque_flags(&p[..]) & BTP_INCOMPLETE_SPLIT != 0 {
                if held {
                    // (finish_split lets it go)
                    self.finish_split(blk, stack)?;
                    self.lock_into(blk, &mut p)?;
                    continue;
                }
                // upgrade to the exclusive lock and look again
                self.lock_into(blk, &mut p)?;
                if opaque_flags(&p[..]) & BTP_INCOMPLETE_SPLIT != 0 {
                    self.finish_split(blk, stack)?;
                } else {
                    self.unlock(blk)?;
                }
                self.read_into(blk, &mut p)?;
                continue;
            }
            if ignore(&p[..]) || compare(self.ix, key, &p[..], P_HIKEY)? >= cmpval {
                let next = opaque_next(&p[..]);
                if held {
                    self.unlock(blk)?;
                    self.lock_into(next, &mut p)?;
                } else {
                    self.read_into(next, &mut p)?;
                }
                blk = next;
                continue;
            }
            break;
        }
        if ignore(&p[..]) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "fell off the end of index \"%s\"", &self.ix.name
            ));
        }
        Ok((blk, p))
    }

    /// `_bt_search` from the fast root: the leaf page for `key` and the
    /// path to it (parent block, downlink offset), root first. `None` for
    /// an empty index. `forupdate` (`BT_WRITE`) finishes incomplete splits
    /// on the way down, and comes back with the leaf held for change (locked,
    /// then moved right from as need be); readers follow the right-links
    /// instead.
    pub fn search(&mut self, key: &ScanInsert, forupdate: bool) -> Result<Option<Descent>> {
        let m = self.meta()?;
        if m.root == P_NONE {
            return Ok(None);
        }
        // The internal levels in place (no page copies); anything unusual
        // (a half-dead or deleted page, an incomplete split to finish)
        // starts over the copying way below.
        enum Step {
            Right(u32),
            Down(u16, u32, bool),
            Leaf,
            Slow,
        }
        let (c, ix) = (self.c, self.ix);
        let cmpval = if key.nextkey { 0 } else { 1 };
        let (mut blk, mut leaf) = (m.fastroot, false);
        let mut stack = Vec::new();
        while !leaf {
            let step = (self.pool).read_with(&c.smgr, ix.loc, Fork::Main, blk, |p| {
                check_page(ix, blk, &p[..])?;
                let p = &p[..];
                if is_leaf(p) {
                    return Ok(Step::Leaf);
                }
                if ignore(p) || (forupdate && opaque_flags(p) & BTP_INCOMPLETE_SPLIT != 0) {
                    return Ok(Step::Slow);
                }
                if !is_rightmost(p) && compare(ix, key, p, P_HIKEY)? >= cmpval {
                    return Ok(Step::Right(opaque_next(p)));
                }
                let off = binsrch(ix, key, p)?;
                Ok::<_, PgError>(Step::Down(
                    off,
                    downlink(item(p, off)),
                    opaque_level(p) == 1,
                ))
            })??;
            match step {
                Step::Right(next) => blk = next,
                Step::Down(off, child, l) => {
                    stack.push((blk, off));
                    (blk, leaf) = (child, l);
                }
                Step::Leaf => break,
                Step::Slow => return self.search_copying(key, forupdate, m.fastroot),
            }
        }
        let mut p = new_page();
        if forupdate {
            // the leaf held for change, read in place when it is the one
            // (moveright would stay): no copy
            let lp = self.lock_in_place(blk)?;
            let stays = !ignore(&lp[..])
                && (is_rightmost(&lp[..])
                    || (opaque_flags(&lp[..]) & BTP_INCOMPLETE_SPLIT == 0
                        && compare(ix, key, &lp[..], P_HIKEY)? < cmpval));
            if stays {
                return Ok(Some((blk, None, stack)));
            }
            self.read_into(blk, &mut p)?;
        } else {
            self.read_into(blk, &mut p)?;
        }
        loop {
            (blk, p) = self.moveright(key, blk, p, forupdate, &stack)?;
            if forupdate && !self.pool.holds(self.ix.loc, Fork::Main, blk) {
                self.lock_into(blk, &mut p)?;
                continue;
            }
            return Ok(Some((blk, Some(p), stack)));
        }
    }

    /// [`Rel::search`] copying every page on the way down.
    fn search_copying(
        &mut self,
        key: &ScanInsert,
        forupdate: bool,
        fastroot: u32,
    ) -> Result<Option<Descent>> {
        let mut blk = fastroot;
        let mut p = self.read(blk)?;
        while ignore(&p[..]) {
            if is_rightmost(&p[..]) {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "no live root page found in index \"%s\"", &self.ix.name
                ));
            }
            blk = opaque_next(&p[..]);
            self.read_into(blk, &mut p)?;
        }
        let mut stack = Vec::new();
        loop {
            (blk, p) = self.moveright(key, blk, p, forupdate, &stack)?;
            if is_leaf(&p[..]) {
                if forupdate && !self.pool.holds(self.ix.loc, Fork::Main, blk) {
                    // BT_WRITE on the leaf, then move right again under it
                    self.lock_into(blk, &mut p)?;
                    continue;
                }
                return Ok(Some((blk, Some(p), stack)));
            }
            let off = binsrch(self.ix, key, &p[..])?;
            let child = downlink(item(&p[..], off));
            stack.push((blk, off));
            blk = child;
            self.read_into(blk, &mut p)?;
        }
    }
}

/// A page of the index (`_bt_getbuf` + `_bt_checkpage`).
pub(crate) fn read_page(pool: &Pool, c: &Cluster, ix: &BtIndex, blk: u32) -> Result<Page> {
    let mut p = new_page();
    pool.get(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk, &mut p)?;
    check_page(ix, blk, &p[..])?;
    Ok(p)
}

/// `_bt_checkpage`.
pub(crate) fn check_page(ix: &BtIndex, blk: u32, p: &[u8]) -> Result<()> {
    if page::is_new(p) {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" contains unexpected zero page at block %u", &ix.name, blk
        ));
    }
    if page::header(p).special as usize != SPECIAL {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" contains corrupted page at block %u", &ix.name, blk
        ));
    }
    Ok(())
}
