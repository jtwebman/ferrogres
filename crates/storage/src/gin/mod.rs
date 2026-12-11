//! GIN indexes in stock's on-disk format (src/include/access/ginblock.h,
//! gin_private.h; src/backend/access/gin/README): the metapage (block 0),
//! the entry tree (root at block 1) whose leaf tuples hold a key and
//! either a compressed posting list or the root of a posting tree, and
//! posting trees of data pages holding varbyte-compressed TID segments.
//!
//! - [`build`]: `CREATE INDEX` (gininsert.c `ginbuild` with ginbulk.c's
//!   accumulator) and single-row inserts (`gininsert`);
//! - [`scan`]: what a bitmap scan reads: the TIDs of an entry, of the
//!   entries a partial match accepts, of a whole column, and the
//!   pending list;
//! - [`btree`]: the entry and data trees (ginbtree.c, ginentrypage.c,
//!   gindatapage.c), page splits included;
//! - [`fast`]: the fast-update pending list (ginfast.c).
//!
//! Keys are compared with the opclass's compare proc (support 1), handed
//! in by the caller in [`GinIndex`]; extracting keys from values and
//! queries (support 2-6) is the caller's business.
//!
//! WAL: our changed pages go as full-page images, logged before each
//! page lock goes (a split's pages, or a downlink with the child's
//! cleared INCOMPLETE_SPLIT flag, in one record; new pages before the
//! page linking to them); [`xlog`] replays stock's GIN records.
//!
//! Concurrency (gin/README): writers run concurrently on per-page locks
//! ([`crate::bufmgr::Buffers::write`]). An insert descends on page
//! copies, locks the leaf and moves right with lock coupling, and on a
//! split locks each parent while holding the child (child before
//! parent, left before right), finishing the incomplete splits it meets
//! (`ginFinishOldSplit`, [`btree`]). Scans read page copies
//! ([`crate::bufmgr::Buffers::share`]) and follow rightlinks: entry tree
//! pages are never deleted, and a deleted posting tree page keeps its
//! rightlink and isn't reused while a scan that may have read a link to
//! it runs (its delete xid, [`vacuum`]); an insert into a posting tree
//! keeps its root pinned, which keeps VACUUM's page deletion out.
//! The pending list's protocol is in [`fast`].
//!
//! Not done (ponytail): GIN's own WAL records (but for posting tree page
//! deletion) and compression of large keys.

pub mod btree;
pub mod build;
pub mod fast;
pub mod postinglist;
pub mod scan;
pub mod vacuum;
pub(crate) mod xlog;

use crate::bufmgr::Pool;
use crate::nbtree::{self, maxalign, read_tid, write_tid};
use crate::{
    Attr, BLCKSZ, Cluster, Fork, RelFileLocator, Result, Tid, Transaction, page, u16_at, u32_at,
};
use errors::{error, sqlstate};
use types::{Datum, Support};

// GinPageOpaqueData.flags
pub const GIN_DATA: u16 = 1 << 0;
pub const GIN_LEAF: u16 = 1 << 1;
pub const GIN_DELETED: u16 = 1 << 2;
pub const GIN_META: u16 = 1 << 3;
pub const GIN_LIST: u16 = 1 << 4;
pub const GIN_LIST_FULLROW: u16 = 1 << 5;
pub const GIN_INCOMPLETE_SPLIT: u16 = 1 << 6;
pub const GIN_COMPRESSED: u16 = 1 << 7;

/// `pg_am` OID of gin.
pub const GIN_AM_OID: u32 = 2742;
pub const GIN_METAPAGE_BLKNO: u32 = 0;
pub const GIN_ROOT_BLKNO: u32 = 1;
pub const INVALID_BLOCK: u32 = u32::MAX;
pub const GIN_CURRENT_VERSION: i32 = 2;

// GinNullCategory
pub const GIN_CAT_NORM_KEY: i8 = 0;
pub const GIN_CAT_NULL_KEY: i8 = 1;
pub const GIN_CAT_EMPTY_ITEM: i8 = 2;
pub const GIN_CAT_NULL_ITEM: i8 = 3;
pub const GIN_CAT_EMPTY_QUERY: i8 = -1;

/// `GIN_TREE_POSTING`: t_tid offset of a tuple pointing at a posting tree.
const GIN_TREE_POSTING: u16 = 0xffff;
const GIN_ITUP_COMPRESSED: u32 = 1 << 31;

/// `sizeof(GinPageOpaqueData)`.
pub(crate) const OPAQUE: usize = 8;
pub(crate) const SPECIAL: usize = BLCKSZ - OPAQUE;
/// `GinMaxItemSize`.
pub const GIN_MAX_ITEM_SIZE: usize = {
    let n = (BLCKSZ - maxalign(page::HEADER_SIZE + 3 * 4) - maxalign(OPAQUE)) / 3;
    n & !7
};
/// Where a data page's items start (`GinDataPageGetData`): after the
/// header and the right bound.
pub(crate) const DATA_START: usize = maxalign(page::HEADER_SIZE) + 8;
/// `GinDataPageMaxDataSize`.
pub const DATA_MAX: usize = BLCKSZ - DATA_START - maxalign(OPAQUE);
/// `sizeof(PostingItem)`.
pub(crate) const POSTING_ITEM: usize = 10;

pub type Page = Box<[u8; BLCKSZ]>;

pub(crate) fn new_page() -> Page {
    Box::new([0u8; BLCKSZ])
}

/// What GIN code needs to know about an index (`GinState`).
#[derive(Clone, Debug)]
pub struct GinIndex {
    pub loc: RelFileLocator,
    /// For error messages.
    pub name: String,
    /// Per index column: the storage of its keys (`opckeytype`, else the
    /// column's type).
    pub keys: Vec<Attr>,
    /// Per index column: the opclass's compare proc (support 1).
    pub cmp: Vec<Support>,
    /// The encoding its text keys are stored in ([`crate::dbenc`]).
    pub enc: &'static str,
}

impl GinIndex {
    fn one_col(&self) -> bool {
        self.keys.len() == 1
    }
    /// `ginstate->tupdesc[attnum - 1]`.
    fn tupdesc(&self, attnum: u16) -> Vec<Attr> {
        let key = self.keys[attnum as usize - 1].clone();
        if self.one_col() {
            vec![key]
        } else {
            vec![
                Attr {
                    name: "attnum".into(),
                    typid: types::typoid::INT2,
                    len: 2,
                    byval: true,
                    align: b's',
                    storage: b'p',
                },
                key,
            ]
        }
    }
}

/// An entry key: column, null category and (for normal keys) the value.
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub attnum: u16,
    pub cat: i8,
    pub datum: Option<Datum>,
}

impl Key {
    pub fn norm(attnum: u16, d: Datum) -> Key {
        Key {
            attnum,
            cat: GIN_CAT_NORM_KEY,
            datum: Some(d),
        }
    }
    pub fn special(attnum: u16, cat: i8) -> Key {
        Key {
            attnum,
            cat,
            datum: None,
        }
    }
}

/// `ginCompareEntries` within column `attnum`.
pub fn compare_entries(ix: &GinIndex, attnum: u16, a: &Key, b: &Key) -> Result<i32> {
    if a.cat != b.cat {
        return Ok(if a.cat < b.cat { -1 } else { 1 });
    }
    if a.cat != GIN_CAT_NORM_KEY {
        return Ok(0);
    }
    let (Some(x), Some(y)) = (&a.datum, &b.datum) else {
        return Ok(0);
    };
    ix.cmp[attnum as usize - 1].compare(x, y)
}

/// `ginCompareAttEntries`.
pub fn compare_att_entries(ix: &GinIndex, a: &Key, b: &Key) -> Result<i32> {
    if a.attnum != b.attnum {
        return Ok(if a.attnum < b.attnum { -1 } else { 1 });
    }
    compare_entries(ix, a.attnum, a, b)
}

// --- index tuples (ginentrypage.c, ginutil.c) ---

fn t_info(t: &[u8]) -> u16 {
    u16_at(t, 6)
}
fn has_nulls(t: &[u8]) -> bool {
    t_info(t) & 0x8000 != 0
}
/// `IndexTupleSize`.
pub fn tuple_size(t: &[u8]) -> usize {
    (t_info(t) & 0x1FFF) as usize
}
fn set_tuple_size(t: &mut [u8], n: usize) {
    let v = t_info(t) & !0x1FFF | n as u16;
    t[6..8].copy_from_slice(&v.to_le_bytes());
}
fn tid_block(t: &[u8]) -> u32 {
    read_tid(t, 0).0
}
fn tid_off(t: &[u8]) -> u16 {
    u16_at(t, 4)
}
/// `GinCategoryOffset`.
fn category_offset(ix: &GinIndex, t: &[u8]) -> usize {
    let data = if has_nulls(t) { 16 } else { 8 };
    data + if ix.one_col() { 0 } else { 2 }
}
/// `GinIsPostingTree`.
pub fn is_posting_tree(t: &[u8]) -> bool {
    tid_off(t) == GIN_TREE_POSTING
}
/// `GinGetPostingTree` / `GinGetDownlink`.
pub fn tuple_block(t: &[u8]) -> u32 {
    tid_block(t)
}
/// `GinGetNPosting`.
pub fn nposting(t: &[u8]) -> usize {
    tid_off(t) as usize
}
/// `GinSetPostingTree`.
pub(crate) fn set_posting_tree(t: &mut [u8], root: u32) {
    write_tid(t, 0, (root, GIN_TREE_POSTING));
}
/// `GinSetDownlink`.
pub(crate) fn set_downlink(t: &mut [u8], blk: u32) {
    write_tid(t, 0, (blk, 0));
}

/// `GinFormTuple`: the entry tuple for `key` with room for `data` (a
/// compressed posting list of `nipd` items). `None` if it would be
/// bigger than `GinMaxItemSize` and `error_too_big` is off.
pub fn form_tuple(
    ix: &GinIndex,
    key: &Key,
    data: &[u8],
    nipd: usize,
    error_too_big: bool,
) -> Result<Option<Vec<u8>>> {
    let atts = ix.tupdesc(key.attnum);
    let kd = if key.cat == GIN_CAT_NORM_KEY {
        key.datum.clone()
    } else {
        None
    };
    let values: Vec<Option<Datum>> = if ix.one_col() {
        vec![kd]
    } else {
        vec![Some(Datum::from_i16(key.attnum as i16)), kd]
    };
    let values = crate::dbenc::to_disk(|| ix.enc, None, &crate::dbenc::no_types, &atts, &values)?;
    let mut t = nbtree::form_tuple(&atts, &values, (0, 0))?;
    let mut newsize = tuple_size(&t);
    if has_nulls(&t) {
        newsize = newsize.max(category_offset(ix, &t) + 1);
    }
    newsize = newsize.next_multiple_of(2);
    let posting_off = newsize;
    newsize = maxalign(newsize + data.len());
    if newsize > GIN_MAX_ITEM_SIZE {
        if error_too_big {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "index row size %zu exceeds maximum %zu for index \"%s\"",
                newsize,
                GIN_MAX_ITEM_SIZE,
                &ix.name
            ));
        }
        return Ok(None);
    }
    t.resize(newsize, 0);
    set_tuple_size(&mut t, newsize);
    write_tid(
        &mut t,
        0,
        (posting_off as u32 | GIN_ITUP_COMPRESSED, nipd as u16),
    );
    t[posting_off..posting_off + data.len()].copy_from_slice(data);
    if key.cat != GIN_CAT_NORM_KEY {
        let at = category_offset(ix, &t);
        t[at] = key.cat as u8;
    }
    Ok(Some(t))
}

/// `gintuple_get_attrnum`.
pub fn tuple_attnum(ix: &GinIndex, t: &[u8]) -> Result<u16> {
    if ix.one_col() {
        return Ok(1);
    }
    let v = nbtree::deform(t, &ix.tupdesc(1)[..1], 1)?;
    let n = v[0].as_ref().map_or(0, |d| d.as_i16() as u16);
    if n == 0 || n as usize > ix.keys.len() {
        return Err(corrupted(ix, t));
    }
    Ok(n)
}

fn corrupted(ix: &GinIndex, t: &[u8]) -> errors::PgError {
    let _ = ix;
    error!(
        sqlstate::INDEX_CORRUPTED,
        "corrupted index tuple of size %zu",
        t.len()
    )
}

/// `gintuple_get_attrnum` + `gintuple_get_key`.
pub fn tuple_key(ix: &GinIndex, t: &[u8]) -> Result<Key> {
    let attnum = tuple_attnum(ix, t)?;
    let atts = ix.tupdesc(attnum);
    let n = atts.len();
    let mut v = nbtree::deform(t, &atts, n)?;
    crate::dbenc::from_disk(|| ix.enc, None, &crate::dbenc::no_types, &atts, &mut v)?;
    let datum = v.pop().flatten();
    let cat = match datum {
        Some(_) => GIN_CAT_NORM_KEY,
        None => *t
            .get(category_offset(ix, t))
            .ok_or_else(|| corrupted(ix, t))? as i8,
    };
    Ok(Key { attnum, cat, datum })
}

/// `ginReadTuple`: the TIDs of a leaf tuple's posting list.
pub fn read_posting(ix: &GinIndex, t: &[u8]) -> Result<Vec<Tid>> {
    let raw = tid_block(t);
    let n = nposting(t);
    let off = (raw & !GIN_ITUP_COMPRESSED) as usize;
    let size = tuple_size(t).min(t.len());
    if off > size {
        return Err(corrupted(ix, t));
    }
    if raw & GIN_ITUP_COMPRESSED != 0 {
        if n == 0 {
            return Ok(Vec::new());
        }
        let b = &t[off..size];
        let items = postinglist::decode_all(&b[..postinglist::seg_size(b).min(b.len())]);
        if items.len() != n {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "number of items mismatch in GIN entry tuple, %d in tuple header, %d decoded",
                n as i32,
                items.len() as i32
            ));
        }
        Ok(items)
    } else {
        // pre-9.4 format: plain ItemPointerData
        Ok((0..n)
            .filter(|i| off + i * 6 + 6 <= size)
            .map(|i| read_tid(t, off + i * 6))
            .collect())
    }
}

// --- page special space ---

pub fn rightlink(p: &[u8]) -> u32 {
    u32_at(p, SPECIAL)
}
pub(crate) fn set_rightlink(p: &mut [u8], v: u32) {
    p[SPECIAL..SPECIAL + 4].copy_from_slice(&v.to_le_bytes());
}
/// `maxoff` of the special space (number of PostingItems on internal
/// data pages).
pub fn opaque_maxoff(p: &[u8]) -> u16 {
    u16_at(p, SPECIAL + 4)
}
pub(crate) fn set_opaque_maxoff(p: &mut [u8], v: u16) {
    p[SPECIAL + 4..SPECIAL + 6].copy_from_slice(&v.to_le_bytes());
}
pub fn flags(p: &[u8]) -> u16 {
    u16_at(p, SPECIAL + 6)
}
pub(crate) fn set_flags(p: &mut [u8], f: u16) {
    p[SPECIAL + 6..SPECIAL + 8].copy_from_slice(&f.to_le_bytes());
}
pub(crate) fn is_leaf(p: &[u8]) -> bool {
    flags(p) & GIN_LEAF != 0
}
pub(crate) fn is_data(p: &[u8]) -> bool {
    flags(p) & GIN_DATA != 0
}
pub(crate) fn is_rightmost(p: &[u8]) -> bool {
    rightlink(p) == INVALID_BLOCK
}

/// `GinInitPage`.
pub(crate) fn init_page(p: &mut [u8], f: u16) {
    page::init(p, OPAQUE);
    set_flags(p, f);
    set_rightlink(p, INVALID_BLOCK);
}

/// `GinMetaPageData`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Meta {
    pub head: u32,
    pub tail: u32,
    pub tail_free_size: u32,
    pub n_pending_pages: u32,
    pub n_pending_heap_tuples: i64,
    pub n_total_pages: u32,
    pub n_entry_pages: u32,
    pub n_data_pages: u32,
    pub n_entries: i64,
    pub version: i32,
}

const META: usize = page::HEADER_SIZE;
/// `sizeof(GinMetaPageData)`.
const META_SIZE: usize = 56;

pub fn read_meta(p: &[u8]) -> Meta {
    let i64_at = |o: usize| i64::from_le_bytes(p[META + o..META + o + 8].try_into().unwrap());
    Meta {
        head: u32_at(p, META),
        tail: u32_at(p, META + 4),
        tail_free_size: u32_at(p, META + 8),
        n_pending_pages: u32_at(p, META + 12),
        n_pending_heap_tuples: i64_at(16),
        n_total_pages: u32_at(p, META + 24),
        n_entry_pages: u32_at(p, META + 28),
        n_data_pages: u32_at(p, META + 32),
        n_entries: i64_at(40),
        version: u32_at(p, META + 48) as i32,
    }
}

pub(crate) fn write_meta(p: &mut [u8], m: &Meta) {
    let mut put = |o: usize, b: &[u8]| p[META + o..META + o + b.len()].copy_from_slice(b);
    put(0, &m.head.to_le_bytes());
    put(4, &m.tail.to_le_bytes());
    put(8, &m.tail_free_size.to_le_bytes());
    put(12, &m.n_pending_pages.to_le_bytes());
    put(16, &m.n_pending_heap_tuples.to_le_bytes());
    put(24, &m.n_total_pages.to_le_bytes());
    put(28, &m.n_entry_pages.to_le_bytes());
    put(32, &m.n_data_pages.to_le_bytes());
    put(40, &m.n_entries.to_le_bytes());
    put(48, &m.version.to_le_bytes());
    page::set_lower(p, (META + META_SIZE) as u16);
}

/// `GinInitMetabuffer`.
pub(crate) fn init_metapage(p: &mut [u8]) {
    init_page(p, GIN_META);
    write_meta(
        p,
        &Meta {
            head: INVALID_BLOCK,
            tail: INVALID_BLOCK,
            version: GIN_CURRENT_VERSION,
            ..Meta::default()
        },
    );
}

/// `ginGetStats` (the metapage counters stock's planner uses).
pub fn stats(c: &Cluster, ix: &GinIndex) -> Result<Meta> {
    let pool = c.buffers.share(&c.io);
    let p = read_page(&pool, c, ix, GIN_METAPAGE_BLKNO)?;
    Ok(read_meta(&p[..]))
}

// --- pages through the pool ---

/// A GIN page (`ReadBuffer` + `GinPageGetOpaque` sanity).
pub(crate) fn read_page(pool: &Pool, c: &Cluster, ix: &GinIndex, blk: u32) -> Result<Page> {
    let mut p = new_page();
    pool.get(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk, &mut p)?;
    if page::is_new(&p[..]) || page::header(&p[..]).special as usize != SPECIAL {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" contains corrupted page at block %u", &ix.name, blk
        ));
    }
    Ok(p)
}

/// An index's pages under the pool lock.
pub(crate) struct Rel<'a> {
    pub pool: &'a mut Pool,
    pub c: &'a Cluster,
    pub ix: &'a GinIndex,
    /// During a build: the metapage counters (`GinStatsData`).
    pub stats: Option<Meta>,
    /// The inserting transaction, for SSI conflict checks (none in
    /// builds, vacuum and scans).
    pub x: Option<&'a Transaction>,
}

impl Rel<'_> {
    pub fn read(&self, blk: u32) -> Result<Page> {
        read_page(self.pool, self.c, self.ix, blk)
    }
    /// `CheckForSerializableConflictIn(index, NULL, blk)`.
    pub fn conflict_in(&self, blk: u32) -> Result<()> {
        match self.x {
            Some(x) => crate::predicate::check_conflict_in(x, &self.ix.loc, None, Some(blk)),
            None => Ok(()),
        }
    }
    /// Change block `blk` to `p` (locked from now on, if it wasn't).
    pub fn write(&mut self, blk: u32, p: &[u8]) -> Result<()> {
        let dst = (self.pool).page(
            &self.c.smgr,
            self.c.checksums(),
            self.ix.loc,
            Fork::Main,
            blk,
        )?;
        dst.copy_from_slice(p);
        Ok(())
    }
    /// `LockBuffer(GIN_EXCLUSIVE)`: block `blk` held, its page read.
    pub fn lock(&mut self, blk: u32) -> Result<Page> {
        (self.pool).lock_page(&self.c.smgr, self.ix.loc, Fork::Main, blk)?;
        self.read(blk)
    }
    /// `UnlockReleaseBuffer` of a block held, its changes logged first.
    pub fn unlock(&mut self, blk: u32) -> Result<()> {
        self.c
            .buffers
            .unlock(self.pool, self.ix.loc, Fork::Main, blk)
    }
    /// Log the changes of held blocks `blks` as one record (a split's
    /// pages, a downlink with the child's cleared INCOMPLETE_SPLIT flag),
    /// keeping them held.
    pub fn log_pages(&mut self, blks: &[u32]) -> Result<()> {
        (self.c.buffers).log_changed(self.pool, self.ix.loc, Fork::Main, blks)
    }
    /// `GinNewBuffer`: a recyclable page the free space map knows of,
    /// locked if free and still recyclable under the lock, else a new
    /// page at the end of the file; held, initialized by the caller.
    pub fn alloc(&mut self) -> Result<u32> {
        let loc = self.ix.loc;
        let c = self.c;
        // GetFreeIndexPage
        while let Some(blk) =
            crate::freespace::get_page_with_free_space(self.pool, c, loc, BLCKSZ / 2)?
        {
            crate::freespace::record(self.pool, c, loc, blk, 0)?;
            // a stale entry for a page of ours in use
            if self.pool.holds(loc, Fork::Main, blk) {
                continue;
            }
            // ConditionalLockBuffer + GinPageIsRecyclable
            if (self.pool)
                .try_lock_page(&c.smgr, loc, Fork::Main, blk)?
                .is_none()
            {
                continue;
            }
            let mut p = new_page();
            (self.pool).get(&c.smgr, c.checksums(), loc, Fork::Main, blk, &mut p)?;
            if recyclable(c, &p[..]) {
                return Ok(blk);
            }
            self.unlock(blk)?;
        }
        let (blk, _) = self
            .pool
            .extend(&self.c.smgr, self.ix.loc, Fork::Main, |p| init_page(p, 0))?;
        Ok(blk)
    }
}

/// `GinPageIsRecyclable`: new, or deleted with no delete xid (pending
/// list pages) or one no running transaction or snapshot may still see
/// as running (`GlobalVisCheckRemovableXid(NULL, ...)`): every scan that
/// could have read a link to the page is over.
pub(crate) fn recyclable(c: &Cluster, p: &[u8]) -> bool {
    if page::is_new(p) {
        return true;
    }
    if flags(p) & GIN_DELETED == 0 {
        return false;
    }
    let xid = page::header(p).prune_xid;
    xid == 0 || crate::xact::xid_precedes(xid, c.oldest_nonremovable(None, None))
}

/// `PageIndexTupleDelete`.
pub(crate) fn delete_item(p: &mut [u8], off: u16) {
    let id = page::item_id(p, off);
    let size = maxalign(id.len as usize);
    let offset = id.off as usize;
    let nline = page::max_offset(p);
    let lower = u16_at(p, 12) as usize;
    let upper = u16_at(p, 14) as usize;
    if off < nline {
        let at = page::HEADER_SIZE + off as usize * 4;
        let end = page::HEADER_SIZE + nline as usize * 4;
        p.copy_within(at..end, at - 4);
    }
    if offset > upper {
        p.copy_within(upper..offset, upper + size);
    }
    p[14..16].copy_from_slice(&((upper + size) as u16).to_le_bytes());
    p[12..14].copy_from_slice(&((lower - 4) as u16).to_le_bytes());
    if nline > 1 {
        for i in 1..nline {
            let at = page::HEADER_SIZE + (i as usize - 1) * 4;
            let w = u32_at(p, at);
            let (o, len) = (w & 0x7FFF, w >> 17);
            if len > 0 && o as usize <= offset {
                let w = w & !0x7FFF | (o + size as u32) & 0x7FFF;
                p[at..at + 4].copy_from_slice(&w.to_le_bytes());
            }
        }
    }
}
