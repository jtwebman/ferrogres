//! SP-GiST indexes in stock's on-disk format (src/include/access/
//! spgist_private.h; src/backend/access/spgist/README): a metapage with
//! the last-used-page cache, the root (block 1) and the nulls root
//! (block 2), inner pages of inner tuples (prefix + nodes whose t_tid
//! points at the child) and leaf pages holding chains of leaf tuples;
//! REDIRECT/DEAD/PLACEHOLDER tuples keep offsets stable.
//!
//! - [`insert`]: `spgdoinsert` (choose/addNode/splitTuple, moving leaf
//!   chains, picksplit), the build (spginsert.c) — spgdoinsert.c, spgutils.c;
//! - [`scan`]: the pairing-heap walk of spgscan.c (plain, bitmap and
//!   distance-ordered scans);
//! - [`vacuum`]: `spgbulkdelete` (spgvacuum.c);
//! - [`xlog`]: replay of stock's spgist rmgr (spgxlog.c), which is what
//!   everything here logs.
//!
//! The opclass support functions come in [`SpgIndex::ops`]
//! (`types::spgist`).
//!
//! Not done (ponytail): the free space map (new pages always extend the
//! file; VACUUM doesn't report empty pages), and the per-backend relcache
//! copy of the last-used-page cache: it is read from the metapage at each
//! insert (stock writes it back there after every insert, so one session
//! behaves the same).
//!
//! Concurrency (spgist/README): an insert holds two levels locked, the
//! child taken conditionally (if someone has it, it lets go and starts
//! over), extra pages conditionally from the last-used-page cache;
//! moving a tuple leaves a redirect. Scans read page copies and follow
//! redirects; VACUUM locks one page at a time, keeps redirects a running
//! transaction or snapshot may still need and follows newer ones.

pub mod insert;
pub mod scan;
pub mod vacuum;
pub(crate) mod xlog;

use crate::bufmgr::Pool;
use crate::nbtree::{self, maxalign, read_tid, write_tid};
use crate::{Attr, BLCKSZ, Cluster, Fork, RelFileLocator, Result, Tid, page, u16_at, u32_at};
use errors::{error, sqlstate};
use std::collections::HashMap;
use std::sync::Arc;
use types::Datum;
use types::spgist::{Config, SpgOpclass, SpgType};

/// `pg_am` OID of spgist.
pub const SPGIST_AM_OID: u32 = 4000;
pub const METAPAGE_BLKNO: u32 = 0;
pub const ROOT_BLKNO: u32 = 1;
pub const NULL_BLKNO: u32 = 2;
pub const INVALID_BLOCK: u32 = u32::MAX;

// SpGistPageOpaqueData.flags
pub const SPGIST_META: u16 = 1 << 0;
pub const SPGIST_DELETED: u16 = 1 << 1;
pub const SPGIST_LEAF: u16 = 1 << 2;
pub const SPGIST_NULLS: u16 = 1 << 3;
pub const SPGIST_PAGE_ID: u16 = 0xFF82;
pub const SPGIST_MAGIC_NUMBER: u32 = 0xBA0B_ABEE;
const CACHED_PAGES: usize = 8;

// tupstate
pub const LIVE: u32 = 0;
pub const REDIRECT: u32 = 1;
pub const DEAD: u32 = 2;
pub const PLACEHOLDER: u32 = 3;

/// `SGDTSIZE`.
pub const SGDTSIZE: usize = 16;
/// `SGLTHDRSZ` (with or without the nulls bitmap).
const SGLTHDRSZ: usize = 16;
/// `SGITHDRSZ`, `SGNTHDRSZ`.
const SGITHDRSZ: usize = 8;
const SGNTHDRSZ: usize = 8;
const OPAQUE: usize = 8;
const SPECIAL: usize = BLCKSZ - OPAQUE;
/// `SPGIST_PAGE_CAPACITY`.
pub const PAGE_CAPACITY: usize = (BLCKSZ - page::HEADER_SIZE - OPAQUE) & !7;
const ITEMID: usize = 4;
pub const DEFAULT_FILLFACTOR: usize = 80;

// SpGistGetBuffer flags
pub(crate) const GBUF_LEAF: u32 = 0x03;
pub(crate) const GBUF_NULLS: u32 = 0x04;
const GBUF_PARITY_MASK: u32 = 0x03;
pub(crate) fn gbuf_inner_parity(blk: u32) -> u32 {
    blk % 3
}

pub type Page = Box<[u8; BLCKSZ]>;

fn new_page() -> Page {
    Box::new([0u8; BLCKSZ])
}

pub fn block_is_root(blk: u32) -> bool {
    blk == ROOT_BLKNO || blk == NULL_BLKNO
}

/// What SP-GiST code needs to know about an index (`SpGistState`).
#[derive(Clone)]
pub struct SpgIndex {
    pub loc: RelFileLocator,
    /// For error messages.
    pub name: String,
    /// The leaf tuple descriptor: the key column as the leaf type, then
    /// INCLUDE columns.
    pub atts: Vec<Attr>,
    /// The key column's input type is a varlena (`attType.attlen == -1`).
    pub key_varlena: bool,
    pub ops: Arc<dyn SpgOpclass>,
    pub config: Config,
    /// Reloption `fillfactor` (percent).
    pub fillfactor: usize,
}

impl SpgIndex {
    /// `SpGistGetTargetPageFreeSpace`.
    fn target_free_space(&self) -> usize {
        BLCKSZ * (100 - self.fillfactor) / 100
    }
}

// --- page special space ---

pub fn flags(p: &[u8]) -> u16 {
    u16_at(p, SPECIAL)
}
pub fn n_redirection(p: &[u8]) -> u16 {
    u16_at(p, SPECIAL + 2)
}
pub fn n_placeholder(p: &[u8]) -> u16 {
    u16_at(p, SPECIAL + 4)
}
fn put16(p: &mut [u8], at: usize, v: u16) {
    p[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(p: &mut [u8], at: usize, v: u32) {
    p[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn set_n_redirection(p: &mut [u8], v: u16) {
    put16(p, SPECIAL + 2, v)
}
pub(crate) fn set_n_placeholder(p: &mut [u8], v: u16) {
    put16(p, SPECIAL + 4, v)
}
pub(crate) fn inc_placeholder(p: &mut [u8]) {
    let n = n_placeholder(p);
    set_n_placeholder(p, n + 1)
}
pub(crate) fn inc_redirection(p: &mut [u8]) {
    let n = n_redirection(p);
    set_n_redirection(p, n + 1)
}
pub fn is_leaf(p: &[u8]) -> bool {
    flags(p) & SPGIST_LEAF != 0
}
pub fn stores_nulls(p: &[u8]) -> bool {
    flags(p) & SPGIST_NULLS != 0
}
fn is_deleted(p: &[u8]) -> bool {
    flags(p) & SPGIST_DELETED != 0
}
/// `PageIsEmpty`.
fn is_empty(p: &[u8]) -> bool {
    u16_at(p, 12) as usize <= page::HEADER_SIZE
}

/// `SpGistInitPage`.
pub(crate) fn init_page(p: &mut [u8], f: u16) {
    page::init(p, OPAQUE);
    put16(p, SPECIAL, f);
    put16(p, SPECIAL + 6, SPGIST_PAGE_ID);
}

/// `SpGistLUPCache`: (block, free space) per GBUF flags value.
pub(crate) type Lup = [(u32, i32); CACHED_PAGES];
const META: usize = page::HEADER_SIZE;

/// `SpGistInitMetapage`.
pub(crate) fn init_meta(p: &mut [u8]) {
    init_page(p, SPGIST_META);
    put32(p, META, SPGIST_MAGIC_NUMBER);
    write_lup(p, &[(INVALID_BLOCK, 0); CACHED_PAGES]);
}

fn read_lup(p: &[u8]) -> Lup {
    std::array::from_fn(|i| {
        (
            u32_at(p, META + 4 + 8 * i),
            u32_at(p, META + 8 + 8 * i) as i32,
        )
    })
}

/// Store the cache and set `pd_lower` past it (`SpGistUpdateMetaPage`).
fn write_lup(p: &mut [u8], lup: &Lup) {
    for (i, (b, f)) in lup.iter().enumerate() {
        put32(p, META + 4 + 8 * i, *b);
        put32(p, META + 8 + 8 * i, *f as u32);
    }
    page::set_lower(p, (META + 4 + 8 * CACHED_PAGES) as u16);
}

/// `PageGetExactFreeSpace`.
pub(crate) fn exact_free(p: &[u8]) -> usize {
    (u16_at(p, 14) as usize).saturating_sub(u16_at(p, 12) as usize)
}

/// `SpGistPageGetFreeSpace`.
pub(crate) fn page_free(p: &[u8], n: usize) -> usize {
    exact_free(p) + (n_placeholder(p) as usize).min(n) * (SGDTSIZE + ITEMID)
}

pub(crate) fn item(p: &[u8], off: u16) -> &[u8] {
    nbtree::item(p, off)
}
pub(crate) fn item_mut(p: &mut [u8], off: u16) -> &mut [u8] {
    let id = page::item_id(p, off);
    &mut p[id.off as usize..id.off as usize + id.len as usize]
}

// --- tuples ---

/// The 2-bit state every tuple starts with.
pub fn tupstate(t: &[u8]) -> u32 {
    u32_at(t, 0) & 3
}

// leaf tuples: tupstate:2, size:30; t_info (next offset, nulls flag);
// heapPtr

pub fn leaf_size(t: &[u8]) -> usize {
    (u32_at(t, 0) >> 2) as usize
}
pub fn leaf_next(t: &[u8]) -> u16 {
    u16_at(t, 4) & 0x3FFF
}
pub(crate) fn set_leaf_next(t: &mut [u8], off: u16) {
    let v = u16_at(t, 4) & 0xC000 | off & 0x3FFF;
    put16(t, 4, v);
}
fn leaf_has_nulls(t: &[u8]) -> bool {
    u16_at(t, 4) & 0x8000 != 0
}
pub fn leaf_heap_tid(t: &[u8]) -> Tid {
    read_tid(t, 6)
}

/// `spgFormLeafTuple` (values already compressed/detoasted).
pub fn form_leaf(ix: &SpgIndex, tid: Tid, values: &[Option<Datum>]) -> Result<Vec<u8>> {
    let natts = ix.atts.len();
    let mask = natts > 1 && values.iter().any(Option::is_none);
    let mut t = vec![0u8; SGLTHDRSZ];
    if mask || natts > 1 || values[0].is_some() {
        crate::heap::fill_data(&ix.atts, values, &[], &mut t, mask.then_some(12))?;
    }
    let size = maxalign(t.len()).max(SGDTSIZE);
    t.resize(size, 0);
    put32(&mut t, 0, LIVE | (size as u32) << 2);
    put16(&mut t, 4, if mask { 0x8000 } else { 0 });
    write_tid(&mut t, 6, tid);
    Ok(t)
}

/// `SpGistGetLeafTupleSize`.
fn leaf_tuple_size(ix: &SpgIndex, values: &[Option<Datum>]) -> Result<usize> {
    Ok(form_leaf(ix, (0, 0), values)?.len())
}

/// `spgDeformLeafTuple`: all columns (`key_null`: a nulls-tree tuple).
pub fn deform_leaf(ix: &SpgIndex, t: &[u8], key_null: bool) -> Result<Vec<Option<Datum>>> {
    if key_null && ix.atts.len() == 1 {
        return Ok(vec![None]);
    }
    // as an index tuple: 8-byte header, the bitmap, then the data
    let mut it = vec![0u8; 8];
    let size = leaf_size(t);
    if leaf_has_nulls(t) {
        put16(&mut it, 6, 0x8000);
        it.extend_from_slice(&t[12..16]);
        it.extend_from_slice(&[0; 4]);
    }
    it.extend_from_slice(&t[SGLTHDRSZ..size]);
    nbtree::deform(&it, &ix.atts, ix.atts.len())
}

/// `SGLTDATUM`: the key column of a non-null leaf tuple.
pub fn leaf_datum(ix: &SpgIndex, t: &[u8]) -> Result<Datum> {
    let a = &ix.atts[..1];
    let mut it = vec![0u8; 8];
    if leaf_has_nulls(t) {
        it.extend_from_slice(&[0; 8]);
    }
    it.extend_from_slice(&t[SGLTHDRSZ..leaf_size(t)]);
    nbtree::deform(&it, a, 1)?
        .pop()
        .flatten()
        .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "SPGiST leaf tuple has no key"))
}

// inner tuples: tupstate:2, allTheSame:1, nNodes:13, prefixSize:16; size

pub fn inner_all_the_same(t: &[u8]) -> bool {
    u32_at(t, 0) & 4 != 0
}
pub(crate) fn set_all_the_same(t: &mut [u8], v: bool) {
    let w = u32_at(t, 0) & !4 | if v { 4 } else { 0 };
    put32(t, 0, w);
}
pub fn inner_nnodes(t: &[u8]) -> usize {
    (u32_at(t, 0) >> 3 & 0x1FFF) as usize
}
fn inner_prefix_size(t: &[u8]) -> usize {
    (u32_at(t, 0) >> 16) as usize
}
pub fn inner_size(t: &[u8]) -> usize {
    u16_at(t, 4) as usize
}

/// `SpGistGetInnerTypeSize` + `memcpyInnerDatum`.
fn inner_datum_bytes(t: SpgType, d: &Datum) -> Vec<u8> {
    let mut v = if t.byval {
        d.word().to_le_bytes().to_vec()
    } else if t.len > 0 {
        d.as_bytes().to_vec()
    } else {
        let mut v = Vec::new();
        let b = d.as_bytes();
        if t.short && types::varlena::can_make_short(b.len()) {
            types::varlena::write_short(&mut v, b);
        } else {
            types::varlena::write_4b(&mut v, b);
        }
        v
    };
    v.resize(maxalign(v.len()), 0);
    v
}

/// `SGITDATUM` / `SGNTDATUM`.
fn read_inner_datum(t: SpgType, b: &[u8]) -> Result<Datum> {
    Ok(if t.byval {
        Datum::ByVal(u64::from_le_bytes(b[..8].try_into().unwrap()))
    } else if t.len > 0 {
        Datum::from_bytes(&b[..t.len as usize])
    } else {
        match types::varlena::parse(b)?.0 {
            types::varlena::Varlena::Plain(p) => Datum::from_bytes(p),
            _ => {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "unexpected SPGiST inner tuple datum"
                ));
            }
        }
    })
}

/// The prefix of an inner tuple.
pub fn inner_prefix(ix: &SpgIndex, t: &[u8]) -> Result<Option<Datum>> {
    if inner_prefix_size(t) == 0 {
        return Ok(None);
    }
    let ty = ix.config.prefix.expect("prefix type");
    read_inner_datum(ty, &t[SGITHDRSZ..]).map(Some)
}

/// The (offset, size) of each node tuple within an inner tuple
/// (`SGITITERATE`).
pub fn inner_nodes(t: &[u8]) -> Vec<(usize, usize)> {
    let mut at = SGITHDRSZ + inner_prefix_size(t);
    (0..inner_nnodes(t))
        .map(|_| {
            let sz = nbtree::tuple_size(&t[at..]);
            let r = (at, sz);
            at += sz;
            r
        })
        .collect()
}

/// A node's downlink (`None`: `!ItemPointerIsValid`).
pub fn node_link(n: &[u8]) -> Option<Tid> {
    let tid = read_tid(n, 0);
    (tid.1 != 0).then_some(tid)
}
fn node_label_null(n: &[u8]) -> bool {
    u16_at(n, 6) & 0x8000 != 0
}

/// `spgExtractNodeLabels`.
pub fn node_labels(ix: &SpgIndex, t: &[u8]) -> Result<Option<Vec<Datum>>> {
    let nodes = inner_nodes(t);
    let mixed = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "some but not all node labels are null in SPGiST inner tuple"
        )
    };
    if node_label_null(&t[nodes[0].0..]) {
        if nodes.iter().any(|&(at, _)| !node_label_null(&t[at..])) {
            return Err(mixed());
        }
        return Ok(None);
    }
    let ty = ix.config.label.expect("label type");
    let mut out = Vec::with_capacity(nodes.len());
    for &(at, _) in &nodes {
        if node_label_null(&t[at..]) {
            return Err(mixed());
        }
        out.push(read_inner_datum(ty, &t[at + SGNTHDRSZ..])?);
    }
    Ok(Some(out))
}

/// `spgFormNodeTuple`.
pub fn form_node(ix: &SpgIndex, label: Option<&Datum>) -> Vec<u8> {
    let data = label.map_or(Vec::new(), |l| {
        inner_datum_bytes(ix.config.label.unwrap(), l)
    });
    let size = SGNTHDRSZ + data.len();
    let mut t = vec![0u8; SGNTHDRSZ];
    write_tid(&mut t, 0, (INVALID_BLOCK, 0));
    put16(
        &mut t,
        6,
        size as u16 | if label.is_none() { 0x8000 } else { 0 },
    );
    t.extend_from_slice(&data);
    t
}

/// `spgFormInnerTuple`.
pub fn form_inner(ix: &SpgIndex, prefix: Option<&Datum>, nodes: &[Vec<u8>]) -> Result<Vec<u8>> {
    let pfx = prefix.map_or(Vec::new(), |p| {
        inner_datum_bytes(ix.config.prefix.unwrap(), p)
    });
    let size = (SGITHDRSZ + pfx.len() + nodes.iter().map(Vec::len).sum::<usize>()).max(SGDTSIZE);
    if size > PAGE_CAPACITY - ITEMID {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "SP-GiST inner tuple size %zu exceeds maximum %zu",
            size,
            PAGE_CAPACITY - ITEMID
        )
        .hint(
            "Values larger than a buffer page cannot be indexed.",
            vec![],
        ));
    }
    if size > 0xFFFF || pfx.len() > 0xFFFF || nodes.len() > 0x1FFF {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "SPGiST inner tuple header field is too small"
        ));
    }
    let mut t = vec![0u8; SGITHDRSZ];
    put32(
        &mut t,
        0,
        LIVE | (nodes.len() as u32) << 3 | (pfx.len() as u32) << 16,
    );
    put16(&mut t, 4, size as u16);
    t.extend_from_slice(&pfx);
    for n in nodes {
        t.extend_from_slice(n);
    }
    t.resize(size, 0);
    Ok(t)
}

/// `spgUpdateNodeLink`.
pub(crate) fn update_node_link(t: &mut [u8], node: usize, link: Tid) -> Result<()> {
    let Some(&(at, _)) = inner_nodes(t).get(node) else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "failed to find requested node %d in SPGiST inner tuple", node as i32
        ));
    };
    write_tid(t, at, link);
    Ok(())
}

// dead tuples: tupstate:2, size:30; t_info; pointer; xid

pub fn dead_pointer(t: &[u8]) -> Tid {
    read_tid(t, 6)
}
pub fn dead_xid(t: &[u8]) -> u32 {
    u32_at(t, 12)
}

/// `spgFormDeadTuple`.
pub(crate) fn form_dead(state: u32, link: Tid, xid: u32) -> [u8; SGDTSIZE] {
    let mut t = [0u8; SGDTSIZE];
    put32(&mut t, 0, state | (SGDTSIZE as u32) << 2);
    if state == REDIRECT {
        write_tid(&mut t, 6, link);
        put32(&mut t, 12, xid);
    } else {
        write_tid(&mut t, 6, (INVALID_BLOCK, 0));
    }
    t
}

// --- page edits (shared with replay) ---

fn add_failed(size: usize) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "failed to add item of size %u to SPGiST index page", size as u32
    )
}

/// `PageAddItem(page, item, size, off, false, false)` that must land at
/// `off` (`InvalidOffsetNumber`: at the end).
pub(crate) fn add_item_at(p: &mut [u8], t: &[u8], off: u16) -> Result<u16> {
    let off = if off == 0 {
        page::max_offset(p) + 1
    } else {
        off
    };
    if !nbtree::add_item(p, t, t.len(), off) {
        return Err(add_failed(t.len()));
    }
    Ok(off)
}

/// `PageIndexTupleDelete`.
pub(crate) fn delete_item(p: &mut [u8], off: u16) {
    crate::gin::delete_item(p, off)
}

/// Replace the tuple at `off` (`PageIndexTupleDelete` + `PageAddItem`).
pub(crate) fn replace_item(p: &mut [u8], off: u16, t: &[u8]) -> Result<()> {
    delete_item(p, off);
    add_item_at(p, t, off).map(drop)
}

/// `SpGistPageAddNewItem`: reuse a placeholder if there is one.
pub(crate) fn add_new_item(p: &mut [u8], t: &[u8], start: Option<&mut u16>) -> Result<u16> {
    let size = t.len();
    if n_placeholder(p) > 0 && exact_free(p) + SGDTSIZE >= maxalign(size) {
        let maxoff = page::max_offset(p);
        let mut start = start;
        let mut found = 0u16;
        loop {
            let from = match &start {
                Some(s) if **s != 0 => **s,
                _ => 1,
            };
            if let Some(i) = (from..=maxoff).find(|&i| tupstate(item(p, i)) == PLACEHOLDER) {
                found = i;
                break;
            }
            if let Some(s) = start.as_deref_mut()
                && *s != 0
            {
                *s = 0;
                continue;
            }
            // the hint was wrong
            set_n_placeholder(p, 0);
            break;
        }
        if found != 0 {
            delete_item(p, found);
            if !nbtree::add_item(p, t, size, found) {
                return Err(add_failed(size));
            }
            set_n_placeholder(p, n_placeholder(p) - 1);
            if let Some(s) = start {
                *s = found + 1;
            }
            return Ok(found);
        }
    }
    add_item_at(p, t, 0)
}

/// `spgPageIndexMultiDelete`: the tuples at `items` become dead tuples
/// (`first` state for `items[0]`, `rest` for the others).
pub(crate) fn multi_delete(
    p: &mut [u8],
    items: &[u16],
    first: u32,
    rest: u32,
    link: Tid,
    xid: u32,
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    let mut sorted = items.to_vec();
    sorted.sort_unstable();
    crate::hash::multi_delete(p, &sorted);
    for &i in &sorted {
        let st = if i == items[0] { first } else { rest };
        let t = form_dead(st, link, xid);
        if !nbtree::add_item(p, &t, SGDTSIZE, i) {
            return Err(add_failed(SGDTSIZE));
        }
        if st == REDIRECT {
            set_n_redirection(p, n_redirection(p) + 1);
        } else if st == PLACEHOLDER {
            set_n_placeholder(p, n_placeholder(p) + 1);
        }
    }
    Ok(())
}

// --- pages through the pool ---

/// An index's pages under the pool lock, with working copies of the pages
/// one operation changes (put back and logged by [`Rel::commit`]).
pub(crate) struct Rel<'a> {
    pub pool: &'a mut Pool,
    pub c: &'a Cluster,
    pub ix: &'a SpgIndex,
    pub fork: Fork,
    pages: HashMap<u32, Page>,
    dirty: Vec<u32>,
    /// The pages locked ([`Self::lock`]; a build locks none: it holds
    /// every page it touches till the end).
    held: Vec<u32>,
    /// The last-used-page cache (`SpGistCache.lastUsedPages`).
    pub lup: Lup,
    /// `redirectXid`: the inserting transaction's XID.
    pub xid: u32,
    pub is_build: bool,
    /// For allTheSame descents (stock uses the global PRNG).
    pub prng: u64,
}

impl<'a> Rel<'a> {
    pub fn new(pool: &'a mut Pool, c: &'a Cluster, ix: &'a SpgIndex, fork: Fork) -> Rel<'a> {
        Rel {
            pool,
            c,
            ix,
            fork,
            pages: HashMap::new(),
            dirty: Vec::new(),
            held: Vec::new(),
            lup: [(INVALID_BLOCK, 0); CACHED_PAGES],
            xid: 0,
            is_build: false,
            prng: 0x9E37_79B9_7F4A_7C15,
        }
    }

    fn corrupt(&self, blk: u32) -> errors::PgError {
        error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" contains corrupted page at block %u", &self.ix.name, blk
        )
        .hint("Please REINDEX it.", vec![])
    }

    /// `LockBuffer(BUFFER_LOCK_EXCLUSIVE)` of block `blk`.
    pub fn lock(&mut self, blk: u32) -> Result<()> {
        if !self.is_build && !self.pool.holds(self.ix.loc, self.fork, blk) {
            (self.pool).lock_page(&self.c.smgr, self.ix.loc, self.fork, blk)?;
            self.pages.remove(&blk);
            self.held.push(blk);
        }
        Ok(())
    }

    /// `ConditionalLockBuffer`: false if someone else has block `blk`.
    pub fn try_lock(&mut self, blk: u32) -> Result<bool> {
        if self.is_build || self.pool.holds(self.ix.loc, self.fork, blk) {
            return Ok(true);
        }
        let got = (self.pool).try_lock_page(&self.c.smgr, self.ix.loc, self.fork, blk)?;
        if got.is_none() {
            return Ok(false);
        }
        self.pages.remove(&blk);
        self.held.push(blk);
        Ok(true)
    }

    /// `UnlockReleaseBuffer` of a locked block, its changes committed.
    pub fn unlock(&mut self, blk: u32) -> Result<()> {
        if self.is_build {
            return Ok(());
        }
        debug_assert!(!self.dirty.contains(&blk), "uncommitted change");
        self.pages.remove(&blk);
        self.held.retain(|&b| b != blk);
        (self.c.buffers).unlock(self.pool, self.ix.loc, self.fork, blk)
    }

    /// Unlock every page locked but `keep`.
    pub fn release_except(&mut self, keep: Option<u32>) -> Result<()> {
        for b in self.held.clone() {
            if Some(b) != keep {
                self.unlock(b)?;
            }
        }
        Ok(())
    }

    /// A page to read (a working copy if one exists).
    pub fn read(&mut self, blk: u32) -> Result<&[u8; BLCKSZ]> {
        self.load(blk)?;
        Ok(&self.pages[&blk])
    }

    fn load(&mut self, blk: u32) -> Result<()> {
        if !self.pages.contains_key(&blk) {
            let mut p = new_page();
            (self.pool).get(
                &self.c.smgr,
                self.c.checksums(),
                self.ix.loc,
                self.fork,
                blk,
                &mut p,
            )?;
            if !page::is_new(&p[..]) && page::header(&p[..]).special as usize != SPECIAL {
                return Err(self.corrupt(blk));
            }
            self.pages.insert(blk, p);
        }
        Ok(())
    }

    /// A page to change (`MarkBufferDirty`); it must be locked.
    pub fn page(&mut self, blk: u32) -> Result<&mut [u8; BLCKSZ]> {
        debug_assert!(
            self.is_build || self.pool.holds(self.ix.loc, self.fork, blk),
            "SP-GiST block {blk} changed unlocked"
        );
        self.load(blk)?;
        if !self.dirty.contains(&blk) {
            self.dirty.push(blk);
        }
        Ok(self.pages.get_mut(&blk).unwrap())
    }

    /// Put the changed pages back and log `rec` (`None`: no record, or a
    /// build); the working copies are dropped.
    pub fn commit(&mut self, rec: Option<crate::xlog::Record>) -> Result<()> {
        for blk in std::mem::take(&mut self.dirty) {
            let p = &self.pages[&blk];
            let dst = (self.pool).page(
                &self.c.smgr,
                self.c.checksums(),
                self.ix.loc,
                self.fork,
                blk,
            )?;
            let lsn = crate::xlog::page_lsn(&dst[..]).max(crate::xlog::page_lsn(&p[..]));
            dst.copy_from_slice(&p[..]);
            if !page::is_new(&dst[..]) {
                crate::xlog::set_page_lsn(&mut dst[..], lsn);
            }
        }
        self.pages.clear();
        if let Some(r) = rec
            && !self.is_build
        {
            for b in &r.blocks {
                (self.pool).page(
                    &self.c.smgr,
                    self.c.checksums(),
                    self.ix.loc,
                    self.fork,
                    b.blk,
                )?;
            }
            self.c.buffers.log(self.pool, &r)?;
        }
        Ok(())
    }

    /// An `RM_SPGIST_ID` record; blocks are added by the caller.
    pub fn record(&self, info: u8, main: Vec<u8>) -> crate::xlog::Record {
        let mut r = crate::xlog::Record::new(crate::xlog::RM_SPGIST_ID, info, self.xid);
        r.main = main;
        r
    }

    pub fn block(
        r: &mut crate::xlog::Record,
        ix: &SpgIndex,
        fork: Fork,
        id: u8,
        blk: u32,
        flags: u8,
    ) {
        r.block(id, ix.loc, fork, blk, flags);
    }

    /// Read the last-used-page cache from the metapage (`spgGetCache`).
    pub fn load_cache(&mut self) -> Result<()> {
        let p = self.read(METAPAGE_BLKNO)?;
        if u32_at(&p[..], META) != SPGIST_MAGIC_NUMBER {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "index \"%s\" is not an SP-GiST index", &self.ix.name
            ));
        }
        self.lup = read_lup(&p[..]);
        if !self.is_build {
            self.pages.remove(&METAPAGE_BLKNO);
        }
        Ok(())
    }

    /// `SpGistUpdateMetaPage`: not WAL-logged (as stock); skipped if
    /// someone else has the metapage locked.
    pub fn update_meta(&mut self) -> Result<()> {
        if !self.try_lock(METAPAGE_BLKNO)? {
            return Ok(());
        }
        let lup = self.lup;
        write_lup(&mut self.page(METAPAGE_BLKNO)?[..], &lup);
        self.commit(None)?;
        if !self.is_build {
            self.pool.skip_wal(self.ix.loc, self.fork, METAPAGE_BLKNO);
        }
        self.unlock(METAPAGE_BLKNO)
    }

    /// `SpGistNewBuffer` (ponytail: no FSM): a zeroed block at the end,
    /// locked.
    fn new_buffer(&mut self) -> Result<u32> {
        let (blk, _) = (self.pool).extend(&self.c.smgr, self.ix.loc, self.fork, |_| {})?;
        if !self.is_build {
            self.held.push(blk);
        }
        Ok(blk)
    }

    /// `allocNewBuffer`.
    fn alloc_new_buffer(&mut self, flags: u32) -> Result<u32> {
        let mut pf = 0;
        if flags & GBUF_PARITY_MASK == GBUF_LEAF {
            pf |= SPGIST_LEAF;
        }
        if flags & GBUF_NULLS != 0 {
            pf |= SPGIST_NULLS;
        }
        loop {
            let blk = self.new_buffer()?;
            if pf & SPGIST_LEAF != 0 {
                init_page(&mut self.page(blk)?[..], pf);
                return Ok(blk);
            }
            let mut bf = gbuf_inner_parity(blk);
            if flags & GBUF_PARITY_MASK == bf {
                init_page(&mut self.page(blk)?[..], pf);
                return Ok(blk);
            }
            // keep it for an inner page of its parity. Stock initializes
            // its buffer without marking it dirty: the page stays zeroed,
            // but in a build log_newpage_range writes it out initialized.
            if self.is_build {
                init_page(&mut self.page(blk)?[..], pf);
            }
            if pf & SPGIST_NULLS != 0 {
                bf |= GBUF_NULLS;
            }
            self.lup[bf as usize] = (blk, (BLCKSZ - page::HEADER_SIZE - OPAQUE) as i32);
            self.unlock(blk)?;
        }
    }

    /// `SpGistGetBuffer`: a page of the kind `flags` asks for with
    /// `need` bytes free; returns it and whether it was (re)initialized.
    pub fn get_buffer(&mut self, flags: u32, need: usize) -> Result<(u32, bool)> {
        if need > PAGE_CAPACITY {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "desired SPGiST tuple size is too big"
            ));
        }
        let need = (need + self.ix.target_free_space()).min(PAGE_CAPACITY) as i32;
        let slot = (flags as usize) % CACHED_PAGES;
        let (blk, free) = self.lup[slot];
        if blk == INVALID_BLOCK {
            return Ok((self.alloc_new_buffer(flags)?, true));
        }
        // a page someone else has locked: a new one instead
        let mine = self.pool.holds(self.ix.loc, self.fork, blk);
        if free >= need && self.try_lock(blk)? {
            let want_leaf = flags & GBUF_PARITY_MASK == GBUF_LEAF;
            let want_nulls = flags & GBUF_NULLS != 0;
            let p = self.read(blk)?;
            if page::is_new(&p[..]) || is_deleted(&p[..]) || is_empty(&p[..]) {
                let mut pf = 0;
                if want_leaf {
                    pf |= SPGIST_LEAF;
                }
                if want_nulls {
                    pf |= SPGIST_NULLS;
                }
                let p = self.page(blk)?;
                init_page(&mut p[..], pf);
                let f = exact_free(&p[..]) as i32;
                self.lup[slot].1 = f - need;
                return Ok((blk, true));
            }
            if is_leaf(&p[..]) == want_leaf && stores_nulls(&p[..]) == want_nulls {
                let f = exact_free(&p[..]) as i32;
                if f >= need {
                    self.lup[slot].1 = f - need;
                    return Ok((blk, false));
                }
            }
            if !mine {
                self.unlock(blk)?;
            }
        }
        Ok((self.alloc_new_buffer(flags)?, true))
    }

    /// `SpGistSetLastUsedPage`.
    pub fn set_last_used(&mut self, blk: u32) -> Result<()> {
        if blk <= NULL_BLKNO {
            return Ok(());
        }
        let p = self.read(blk)?;
        let mut f = if is_leaf(&p[..]) {
            GBUF_LEAF
        } else {
            gbuf_inner_parity(blk)
        };
        if stores_nulls(&p[..]) {
            f |= GBUF_NULLS;
        }
        let free = exact_free(&p[..]) as i32;
        let lup = &mut self.lup[f as usize % CACHED_PAGES];
        if lup.0 == INVALID_BLOCK || lup.0 == blk || lup.1 < free {
            *lup = (blk, free);
        }
        Ok(())
    }
}

/// `spgbuildempty` / the first pages of `spgbuild`.
pub(crate) fn init_pages(meta: &mut [u8], root: &mut [u8], nulls: &mut [u8]) {
    init_meta(meta);
    init_page(root, SPGIST_LEAF);
    init_page(nulls, SPGIST_LEAF | SPGIST_NULLS);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_and_meta() {
        assert_eq!(PAGE_CAPACITY, 8160);
        let mut p = vec![0u8; BLCKSZ];
        init_meta(&mut p);
        assert_eq!(u16_at(&p, 12), 92);
        assert_eq!(read_lup(&p)[3], (INVALID_BLOCK, 0));
        assert_eq!(flags(&p), SPGIST_META);
        assert_eq!(u16_at(&p, BLCKSZ - 2), SPGIST_PAGE_ID);
    }

    #[test]
    fn dead_tuple_layout() {
        let t = form_dead(REDIRECT, (5, 3), 42);
        assert_eq!(tupstate(&t), REDIRECT);
        assert_eq!(leaf_size(&t), 16);
        assert_eq!(dead_pointer(&t), (5, 3));
        assert_eq!(dead_xid(&t), 42);
    }
}
