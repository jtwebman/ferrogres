//! BRIN indexes in stock's on-disk format (src/include/access/
//! brin_page.h, brin_tuple.h; src/backend/access/brin/): a metapage
//! (block 0), revmap pages (blocks 1..=lastRevmapPage) mapping each page
//! range to the TID of its summary tuple, and regular pages holding the
//! summary tuples (`BrinTuple`: heap block, flags, a double null bitmap
//! — allnulls then hasnulls — and the opclass's stored values).
//!
//! This module owns pages, tuples, the revmap and their WAL (stock's brin
//! rmgr, replayed by [`xlog`]); the opclass logic (add_value, consistent,
//! union) and the build/summarize/scan algorithms of brin.c live with the
//! catalogs in `query::brinutil`. Every function takes the page pool's
//! lock for its own work only, so callers may evaluate opclass functions
//! between calls; [`update_tuple`] rechecks the old tuple as stock does.
//!
//! Not done (ponytail): the free space map. `RelationGetTargetBlock` /
//! the FSM become "the last block, if a regular page with room" (stock's
//! choice within one session for same-size tuples; across sessions stock
//! may fill an earlier page the FSM knows of).

pub(crate) mod xlog;

use crate::bufmgr::Pool;
use crate::nbtree::{self, maxalign, read_tid, write_tid};
use crate::{
    Attr, BLCKSZ, Cluster, Fork, RelFileLocator, Result, Tid, Transaction, page, u16_at, u32_at,
};
use errors::{error, sqlstate};
use types::Datum;

/// `pg_am` OID of brin.
pub const BRIN_AM_OID: u32 = 3580;
pub const METAPAGE_BLKNO: u32 = 0;
pub const PAGETYPE_META: u16 = 0xF091;
pub const PAGETYPE_REVMAP: u16 = 0xF092;
pub const PAGETYPE_REGULAR: u16 = 0xF093;
/// `BRIN_EVACUATE_PAGE`.
pub const EVACUATE_PAGE: u16 = 1;
pub const META_MAGIC: u32 = 0xA810_9CFA;
pub const CURRENT_VERSION: u32 = 1;
/// `BRIN_DEFAULT_PAGES_PER_RANGE`, `BRIN_MIN/MAX_PAGES_PER_RANGE`.
pub const DEFAULT_PAGES_PER_RANGE: u32 = 128;
pub const MIN_PAGES_PER_RANGE: u32 = 1;
pub const MAX_PAGES_PER_RANGE: u32 = 131072;
/// `BRIN_ALL_BLOCKRANGES`.
pub const ALL_BLOCKRANGES: u32 = u32::MAX;
const INVALID_BLOCK: u32 = u32::MAX;
/// `sizeof(BrinSpecialSpace)`.
const OPAQUE: usize = 8;
const SPECIAL: usize = BLCKSZ - OPAQUE;
const ITEMID: usize = 4;
/// `REVMAP_PAGE_MAXITEMS`.
pub const REVMAP_PAGE_MAXITEMS: u32 = ((BLCKSZ - page::HEADER_SIZE - OPAQUE) / 6) as u32;
/// `BrinMaxItemSize`.
pub const MAX_ITEM_SIZE: usize =
    (BLCKSZ - (maxalign(page::HEADER_SIZE + ITEMID) + maxalign(OPAQUE))) & !7;
/// `SizeOfBrinTuple`.
const TUPLE_HDR: usize = 5;
const OFFSET_MASK: u8 = 0x1F;
const EMPTY_RANGE_MASK: u8 = 0x20;
const PLACEHOLDER_MASK: u8 = 0x40;
const NULLS_MASK: u8 = 0x80;
/// `TOAST_INDEX_TARGET`.
const TOAST_INDEX_TARGET: usize = page::MAX_HEAP_TUPLE_SIZE / 16;

/// A BRIN index's file and name (for messages).
#[derive(Clone, Debug)]
pub struct BrinIndex {
    pub loc: RelFileLocator,
    pub name: String,
}

// --- tuples (brin_tuple.c) ---

/// `BrinValues`: one column's summary.
#[derive(Clone, Debug, PartialEq)]
pub struct Values {
    pub hasnulls: bool,
    pub allnulls: bool,
    /// The opclass's stored values (`oi_nstored` of them unless allnulls).
    pub values: Vec<Datum>,
    /// `bv_mem_value`: minmax-multi's unserialized range buffer; written
    /// into `values` by the opclass before the tuple is formed.
    pub mem: Option<types::brin::Ranges>,
}

/// `BrinMemTuple`.
#[derive(Clone, Debug, PartialEq)]
pub struct MemTuple {
    pub blkno: u32,
    pub placeholder: bool,
    pub empty_range: bool,
    pub cols: Vec<Values>,
}

impl MemTuple {
    /// `brin_new_memtuple`: an empty range.
    pub fn new(natts: usize) -> MemTuple {
        MemTuple {
            blkno: 0,
            placeholder: false,
            empty_range: true,
            cols: vec![
                Values {
                    hasnulls: false,
                    allnulls: true,
                    values: Vec::new(),
                    mem: None,
                };
                natts
            ],
        }
    }
}

fn bitmaplen(n: usize) -> usize {
    n.div_ceil(8)
}

/// `brin_form_tuple`: `stored[i]` are column i's stored value types
/// (`oi_typcache`). Large varlenas are compressed (`TOAST_INDEX_HACK`)
/// with `method` (`default_toast_compression`).
pub fn form_tuple(
    stored: &[Vec<Attr>],
    blkno: u32,
    mt: &MemTuple,
    method: u8,
    enc: &'static str,
) -> Result<Vec<u8>> {
    let natts = stored.len();
    let mut atts = Vec::new();
    let mut values: Vec<Option<Datum>> = Vec::new();
    let mut raw = Vec::new();
    let mut anynulls = false;
    for (col, st) in mt.cols.iter().zip(stored) {
        anynulls |= col.allnulls || col.hasnulls;
        for (i, a) in st.iter().enumerate() {
            atts.push(a.clone());
            values.push((!col.allnulls).then(|| col.values[i].clone()));
        }
    }
    // text in the database encoding (P1-350d), then compressed
    let values =
        crate::dbenc::to_disk(|| enc, None, &crate::dbenc::no_types, &atts, &values)?.into_owned();
    for (a, v) in atts.iter().zip(&values) {
        let mut r = None;
        if let Some(v) = v
            && a.len == -1
            && v.as_bytes().len() + 4 > TOAST_INDEX_TARGET
            && matches!(a.storage, b'x' | b'm')
        {
            r = crate::toast::compress_datum(v.as_bytes(), method)?;
        }
        raw.push(r);
    }
    let mut len = TUPLE_HDR;
    if anynulls {
        len += bitmaplen(natts * 2);
    }
    let hoff = maxalign(len);
    let mut t = vec![0u8; hoff];
    crate::heap::fill_data(&atts, &values, &raw, &mut t, None)?;
    let size = maxalign(t.len());
    t.resize(size, 0);
    t[0..4].copy_from_slice(&blkno.to_le_bytes());
    t[4] = hoff as u8;
    if anynulls {
        t[4] |= NULLS_MASK;
        for (k, col) in mt.cols.iter().enumerate() {
            if col.allnulls {
                t[TUPLE_HDR + k / 8] |= 1 << (k % 8);
            }
            if col.hasnulls {
                let b = natts + k;
                t[TUPLE_HDR + b / 8] |= 1 << (b % 8);
            }
        }
    }
    if mt.placeholder {
        t[4] |= PLACEHOLDER_MASK;
    }
    if mt.empty_range {
        t[4] |= EMPTY_RANGE_MASK;
    }
    Ok(t)
}

/// `brin_form_placeholder_tuple`.
pub fn form_placeholder(natts: usize, blkno: u32) -> Vec<u8> {
    let hoff = maxalign(TUPLE_HDR + bitmaplen(natts * 2));
    let mut t = vec![0u8; hoff];
    t[0..4].copy_from_slice(&blkno.to_le_bytes());
    t[4] = hoff as u8 | NULLS_MASK | PLACEHOLDER_MASK | EMPTY_RANGE_MASK;
    for k in 0..natts {
        t[TUPLE_HDR + k / 8] |= 1 << (k % 8);
    }
    t
}

/// `bt_blkno`.
pub fn tuple_blkno(t: &[u8]) -> u32 {
    u32_at(t, 0)
}

/// `brin_deform_tuple`.
pub fn deform_tuple(stored: &[Vec<Attr>], t: &[u8], enc: &'static str) -> Result<MemTuple> {
    let natts = stored.len();
    let info = t[4];
    let nulls = info & NULLS_MASK != 0;
    let bit = |b: usize| t[TUPLE_HDR + b / 8] & (1 << (b % 8)) != 0;
    let mut mt = MemTuple::new(natts);
    mt.blkno = tuple_blkno(t);
    mt.placeholder = info & PLACEHOLDER_MASK != 0;
    mt.empty_range = info & EMPTY_RANGE_MASK != 0;
    // the stored values as one index tuple without nulls
    let hoff = (info & OFFSET_MASK) as usize;
    let mut it = vec![0u8; 8];
    it.extend_from_slice(&t[hoff..]);
    let mut atts = Vec::new();
    for (k, st) in stored.iter().enumerate() {
        if !(nulls && bit(k)) {
            atts.extend(st.iter().cloned());
        }
    }
    let mut vals = nbtree::deform(&it, &atts, atts.len())?;
    crate::dbenc::from_disk(|| enc, None, &crate::dbenc::no_types, &atts, &mut vals)?;
    let mut vals = vals.into_iter();
    for (k, st) in stored.iter().enumerate() {
        let col = &mut mt.cols[k];
        if nulls && bit(k) {
            continue;
        }
        col.allnulls = false;
        col.hasnulls = nulls && bit(natts + k);
        for _ in st {
            col.values.push(
                vals.next().flatten().ok_or_else(|| {
                    error!(sqlstate::INDEX_CORRUPTED, "corrupted BRIN index tuple")
                })?,
            );
        }
    }
    Ok(mt)
}

// --- pages (brin_pageops.c) ---

pub fn page_type(p: &[u8]) -> u16 {
    u16_at(p, SPECIAL + 6)
}
fn page_flags(p: &[u8]) -> u16 {
    u16_at(p, SPECIAL + 4)
}
fn put16(p: &mut [u8], at: usize, v: u16) {
    p[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(p: &mut [u8], at: usize, v: u32) {
    p[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn is_regular(p: &[u8]) -> bool {
    page_type(p) == PAGETYPE_REGULAR
}

/// `brin_page_init`.
pub(crate) fn page_init(p: &mut [u8], typ: u16) {
    page::init(p, OPAQUE);
    put16(p, SPECIAL + 6, typ);
}

const META: usize = page::HEADER_SIZE;

/// `brin_metapage_init`.
pub(crate) fn meta_init(p: &mut [u8], ppr: u32, version: u32) {
    page_init(p, PAGETYPE_META);
    put32(p, META, META_MAGIC);
    put32(p, META + 4, version);
    put32(p, META + 8, ppr);
    put32(p, META + 12, 0);
    page::set_lower(p, (META + 16) as u16);
}

fn set_last_revmap(p: &mut [u8], blk: u32) {
    put32(p, META + 12, blk);
    page::set_lower(p, (META + 16) as u16);
}

/// `br_page_get_freespace`.
fn free_space(p: &[u8]) -> usize {
    if !is_regular(p) || page_flags(p) & EVACUATE_PAGE != 0 {
        0
    } else {
        nbtree::free_space(p)
    }
}

/// `PageGetExactFreeSpace`.
fn exact_free(p: &[u8]) -> usize {
    (u16_at(p, 14) as usize).saturating_sub(u16_at(p, 12) as usize)
}

/// `brin_can_do_samepage_update`.
fn can_samepage(p: &[u8], origsz: usize, newsz: usize) -> bool {
    newsz <= origsz || exact_free(p) >= newsz - origsz
}

fn item_used(p: &[u8], off: u16) -> bool {
    page::item_id(p, off).flags != page::LP_UNUSED
}

/// `PageAddItem(page, t, size, off, overwrite, false)`; `off` 0 =
/// `InvalidOffsetNumber` (first unused line pointer if the page says it
/// has some, else the end).
pub(crate) fn add_item(p: &mut [u8], t: &[u8], mut off: u16, overwrite: bool) -> Option<u16> {
    let limit = page::max_offset(p) + 1;
    let mut shuffle = false;
    if off == 0 {
        off = limit;
        if u16_at(p, 10) & page::PD_HAS_FREE_LINES != 0 {
            match (1..limit).find(|&o| {
                let id = page::item_id(p, o);
                id.flags == page::LP_UNUSED && id.len == 0
            }) {
                Some(o) => off = o,
                None => {
                    let f = u16_at(p, 10) & !page::PD_HAS_FREE_LINES;
                    page::set_flags(p, f);
                }
            }
        }
    } else if off < limit {
        if overwrite {
            if item_used(p, off) || page::item_id(p, off).len != 0 {
                return None;
            }
        } else {
            shuffle = true;
        }
    }
    if off > limit {
        return None;
    }
    let lower = u16_at(p, 12) as usize + if off == limit || shuffle { ITEMID } else { 0 };
    let upper = (u16_at(p, 14) as usize).checked_sub(maxalign(t.len()))?;
    if lower > upper {
        return None;
    }
    if shuffle {
        let at = page::HEADER_SIZE + (off as usize - 1) * ITEMID;
        let end = page::HEADER_SIZE + (limit as usize - 1) * ITEMID;
        p.copy_within(at..end, at + ITEMID);
    }
    let w = upper as u32 & 0x7FFF | (page::LP_NORMAL as u32) << 15 | (t.len() as u32) << 17;
    let at = page::HEADER_SIZE + (off as usize - 1) * ITEMID;
    p[at..at + 4].copy_from_slice(&w.to_le_bytes());
    p[upper..upper + t.len()].copy_from_slice(t);
    put16(p, 12, lower as u16);
    put16(p, 14, upper as u16);
    Some(off)
}

/// `PageIndexTupleDeleteNoCompact`.
pub(crate) fn delete_no_compact(p: &mut [u8], off: u16) -> Result<()> {
    let nline = page::max_offset(p);
    if off == 0 || off > nline {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "invalid index offnum: %u", off as u32
        ));
    }
    let id = page::item_id(p, off);
    let (offset, size) = (id.off as usize, maxalign(id.len as usize));
    if off < nline {
        let at = page::HEADER_SIZE + (off as usize - 1) * ITEMID;
        p[at..at + 4].fill(0);
    } else {
        let l = u16_at(p, 12) - ITEMID as u16;
        put16(p, 12, l);
    }
    let upper = u16_at(p, 14) as usize;
    if offset > upper {
        p.copy_within(upper..offset, upper + size);
    }
    put16(p, 14, (upper + size) as u16);
    if u16_at(p, 12) as usize > page::HEADER_SIZE {
        for i in 1..=nline {
            // stock walks the old count, a removed last pointer included
            let at = page::HEADER_SIZE + (i as usize - 1) * ITEMID;
            let ii = page::item_id(p, i);
            if ii.len > 0 && ii.off as usize <= offset {
                let w = u32_at(p, at);
                let w = w & !0x7FFF | (ii.off as u32 + size as u32) & 0x7FFF;
                p[at..at + 4].copy_from_slice(&w.to_le_bytes());
            }
        }
    }
    Ok(())
}

pub(crate) fn overwrite_item(p: &mut [u8], off: u16, t: &[u8]) -> bool {
    nbtree::overwrite_item(p, off, t)
}

// --- revmap (brin_revmap.c) ---

/// `HEAPBLK_TO_REVMAP_BLK` + 1 and `HEAPBLK_TO_REVMAP_INDEX`.
fn revmap_pos(ppr: u32, heap_blk: u32) -> (u32, usize) {
    let r = heap_blk / ppr;
    (
        r / REVMAP_PAGE_MAXITEMS + 1,
        (r % REVMAP_PAGE_MAXITEMS) as usize,
    )
}

fn revmap_ptr(p: &[u8], idx: usize) -> Option<Tid> {
    let t = read_tid(p, page::HEADER_SIZE + 6 * idx);
    (t.1 != 0).then_some(t)
}

/// `brinSetHeapBlockItemptr` (`None`: invalid).
pub(crate) fn set_revmap_ptr(p: &mut [u8], ppr: u32, heap_blk: u32, tid: Option<Tid>) {
    let (_, idx) = revmap_pos(ppr, heap_blk);
    write_tid(
        p,
        page::HEADER_SIZE + 6 * idx,
        tid.unwrap_or((INVALID_BLOCK, 0)),
    );
}

fn inconsistent() -> errors::PgError {
    error!(
        sqlstate::INDEX_CORRUPTED,
        "corrupted BRIN index: inconsistent range map"
    )
}

/// One operation through the pool. Writers lock pages as stock does
/// (brin_pageops.c, brin_revmap.c): regular pages in block order, then
/// the revmap page; the metapage before a revmap page being added. Readers
/// copy one page at a time and start over when a concurrent update moved
/// the tuple the revmap pointed at.
struct Op<'a> {
    pool: &'a mut Pool,
    c: &'a Cluster,
    ix: &'a BrinIndex,
    xid: u32,
    ppr: u32,
    last_revmap: u32,
}

type Page = Box<[u8; BLCKSZ]>;

impl<'a> Op<'a> {
    fn new(pool: &'a mut Pool, c: &'a Cluster, ix: &'a BrinIndex, xid: u32) -> Result<Op<'a>> {
        let mut op = Op {
            pool,
            c,
            ix,
            xid,
            ppr: 0,
            last_revmap: 0,
        };
        let m = op.read(METAPAGE_BLKNO)?;
        if u32_at(&m[..], META) != META_MAGIC {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "index \"%s\" is not a BRIN index", &ix.name
            ));
        }
        op.ppr = u32_at(&m[..], META + 8);
        op.last_revmap = u32_at(&m[..], META + 12);
        Ok(op)
    }

    /// A copy of block `blk` (the held page if locked here).
    fn read(&mut self, blk: u32) -> Result<Page> {
        let mut p: Page = Box::new([0; BLCKSZ]);
        (self.pool).get(
            &self.c.smgr,
            self.c.checksums(),
            self.ix.loc,
            Fork::Main,
            blk,
            &mut p,
        )?;
        Ok(p)
    }

    /// `LockBuffer(BUFFER_LOCK_EXCLUSIVE)`: block `blk` held for change
    /// until [`Self::unlock`] (or the guard's end); a copy of it.
    fn lock(&mut self, blk: u32) -> Result<Page> {
        (self.pool).lock_page(&self.c.smgr, self.ix.loc, Fork::Main, blk)?;
        self.read(blk)
    }

    /// `LockBuffer(BUFFER_LOCK_UNLOCK)` of a block held for change (its
    /// changes no record covered logged first, as images).
    fn unlock(&mut self, blk: u32) -> Result<()> {
        (self.c.buffers).unlock(self.pool, self.ix.loc, Fork::Main, blk)
    }

    fn page(&mut self, blk: u32) -> Result<&mut [u8; BLCKSZ]> {
        (self.pool).page(
            &self.c.smgr,
            self.c.checksums(),
            self.ix.loc,
            Fork::Main,
            blk,
        )
    }

    fn nblocks(&mut self) -> Result<u32> {
        self.pool.nblocks(&self.c.smgr, self.ix.loc, Fork::Main)
    }

    fn record(&self, info: u8, main: Vec<u8>) -> crate::xlog::Record {
        let mut r = crate::xlog::Record::new(crate::xlog::RM_BRIN_ID, info, self.xid);
        r.main = main;
        r
    }

    fn log(&mut self, r: &crate::xlog::Record) -> Result<()> {
        self.c.buffers.log(self.pool, r).map(|_| ())
    }

    /// `brinGetTupleForHeapBlock`: the range's tuple and where it is. The
    /// revmap page is read, then the regular page; a tuple moved since
    /// (a concurrent update) sends us back to the revmap.
    fn get_tuple(&mut self, heap_blk: u32) -> Result<Option<(Tid, Vec<u8>)>> {
        let heap_blk = heap_blk / self.ppr * self.ppr;
        let (map, idx) = revmap_pos(self.ppr, heap_blk);
        if map > self.last_revmap {
            return Ok(None);
        }
        let mut prev = None;
        loop {
            let Some(tid) = revmap_ptr(&self.read(map)?[..], idx) else {
                return Ok(None);
            };
            if prev == Some(tid) {
                return Err(inconsistent());
            }
            prev = Some(tid);
            let p = self.read(tid.0)?;
            if is_regular(&p[..]) {
                if tid.1 > page::max_offset(&p[..]) {
                    return Ok(None);
                }
                if item_used(&p[..], tid.1) {
                    let t = nbtree::item(&p[..], tid.1);
                    if tuple_blkno(t) == heap_blk {
                        return Ok(Some((tid, t.to_vec())));
                    }
                }
            }
        }
    }

    /// `revmap_extend_and_get_blkno` (`brinRevmapExtend`).
    fn revmap_extend(&mut self, heap_blk: u32) -> Result<()> {
        let (target, _) = revmap_pos(self.ppr, heap_blk);
        while target > self.last_revmap {
            self.physical_extend()?;
        }
        Ok(())
    }

    /// `revmap_physical_extend`: one more revmap page, with the metapage
    /// locked first; the block it takes is evacuated first if it holds
    /// tuples, and the caller tries again.
    fn physical_extend(&mut self) -> Result<()> {
        let m = self.lock(METAPAGE_BLKNO)?;
        let last = u32_at(&m[..], META + 12);
        if last != self.last_revmap {
            // someone else extended it
            self.last_revmap = last;
            return self.unlock(METAPAGE_BLKNO);
        }
        let map = last + 1;
        if map < self.nblocks()? {
            self.lock(map)?;
        } else {
            let (blk, _) = (self.pool).extend(&self.c.smgr, self.ix.loc, Fork::Main, |_| {})?;
            if blk != map {
                // extended by someone else since we looked: start over
                self.pool.unlock_unlogged(self.ix.loc, Fork::Main, blk);
                return self.unlock(METAPAGE_BLKNO);
            }
        }
        let p = self.read(map)?;
        if !page::is_new(&p[..]) && !is_regular(&p[..]) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "unexpected page type 0x%04X in BRIN index \"%s\" block %u",
                page_type(&p[..]) as u32,
                &self.ix.name,
                map
            ));
        }
        if !page::is_new(&p[..]) && (1..=page::max_offset(&p[..])).any(|o| item_used(&p[..], o)) {
            // brin_start_evacuating_page
            let f = page_flags(&p[..]) | EVACUATE_PAGE;
            put16(&mut self.page(map)?[..], SPECIAL + 4, f);
            // MarkBufferDirtyHint: not logged
            self.pool.skip_wal(self.ix.loc, Fork::Main, map);
            self.unlock(METAPAGE_BLKNO)?;
            return self.evacuate_page(map);
        }
        page_init(&mut self.page(map)?[..], PAGETYPE_REVMAP);
        set_last_revmap(&mut self.page(METAPAGE_BLKNO)?[..], map);
        self.last_revmap = map;
        let mut r = self.record(xlog::REVMAP_EXTEND, map.to_le_bytes().to_vec());
        r.block(
            0,
            self.ix.loc,
            Fork::Main,
            METAPAGE_BLKNO,
            crate::xlog::REGBUF_STANDARD,
        );
        r.block(
            1,
            self.ix.loc,
            Fork::Main,
            map,
            crate::xlog::REGBUF_WILL_INIT,
        );
        self.log(&r)?;
        self.unlock(map)?;
        self.unlock(METAPAGE_BLKNO)
    }

    /// `brin_evacuate_page`: move every tuple off block `blk` (locked,
    /// marked for evacuation; let go first), one update at a time.
    fn evacuate_page(&mut self, blk: u32) -> Result<()> {
        self.unlock(blk)?;
        let mut off = 1;
        loop {
            let p = self.read(blk)?;
            // someone may have extended the revmap over it meanwhile
            if !is_regular(&p[..]) || off > page::max_offset(&p[..]) {
                return Ok(());
            }
            if item_used(&p[..], off) {
                let t = nbtree::item(&p[..], off).to_vec();
                if !self.doupdate(tuple_blkno(&t), (blk, off), &t, &t)? {
                    continue; // retry
                }
            }
            off += 1;
        }
    }

    /// `brin_getinsertbuffer`: a block with room for `size` bytes, locked
    /// (the cached target block, else the FSM's choice, else a new one:
    /// `true`), and the block `old` (if any) locked too, in block order.
    /// `None`: `old` is no regular page any more (start over). A new block
    /// is locked before `old`, a lower one: no one else knows of it yet.
    fn insert_buffer(&mut self, old: Option<u32>, size: usize) -> Result<Option<(u32, bool)>> {
        let loc = self.ix.loc;
        let n = self.nblocks()?;
        let mut newblk = self.c.target_block(loc).filter(|&b| b < n);
        if newblk.is_none() {
            newblk = crate::freespace::get_page_with_free_space(self.pool, self.c, loc, size)?;
        }
        loop {
            let (blk, extended) = match newblk {
                Some(b) => (b, false),
                None => {
                    let (b, _) = self.pool.extend(&self.c.smgr, loc, Fork::Main, |_| {})?;
                    (b, true)
                }
            };
            if let Some(o) = old
                && o < blk
                && !is_regular(&self.lock(o)?[..])
            {
                self.unlock(o)?;
                if extended {
                    self.give_up_new(blk)?;
                }
                return Ok(None);
            }
            let free = if extended {
                MAX_ITEM_SIZE
            } else {
                free_space(&self.lock(blk)?[..])
            };
            if free >= size {
                self.c.set_target_block(loc, blk);
                if let Some(o) = old
                    && o > blk
                {
                    self.lock(o)?;
                }
                return Ok(Some((blk, extended)));
            }
            if extended {
                self.give_up_new(blk)?;
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "index row size %zu exceeds maximum %zu for index \"%s\"",
                    size,
                    free,
                    &self.ix.name
                ));
            }
            if Some(blk) != old {
                self.unlock(blk)?;
            }
            if let Some(o) = old
                && o <= blk
            {
                self.unlock(o)?;
            }
            newblk = crate::freespace::record_and_get(self.pool, self.c, loc, blk, free, size)?;
        }
    }

    /// `brin_initialize_empty_new_buffer`: a new block (locked) we won't
    /// use made an empty regular page, let go and put in the FSM.
    fn give_up_new(&mut self, blk: u32) -> Result<()> {
        page_init(&mut self.page(blk)?[..], PAGETYPE_REGULAR);
        self.unlock(blk)?;
        self.record_extended(blk)
    }

    /// After using an extended page: `RecordPageWithFreeSpace` of what is
    /// left + `FreeSpaceMapVacuumRange`.
    fn record_extended(&mut self, blk: u32) -> Result<()> {
        let free = free_space(&self.read(blk)?[..]);
        let loc = self.ix.loc;
        crate::freespace::record(self.pool, self.c, loc, blk, free)?;
        crate::freespace::vacuum_range(self.pool, self.c, loc, blk, blk + 1)
    }

    fn too_big(&self, size: usize) -> Result<()> {
        if size > MAX_ITEM_SIZE {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "index row size %zu exceeds maximum %zu for index \"%s\"",
                size,
                MAX_ITEM_SIZE,
                &self.ix.name
            ));
        }
        Ok(())
    }

    /// `brin_doinsert`: the regular page, then the revmap page.
    fn doinsert(&mut self, heap_blk: u32, t: &[u8]) -> Result<Tid> {
        self.too_big(t.len())?;
        self.revmap_extend(heap_blk)?;
        let (blk, extended) = self.insert_buffer(None, t.len())?.expect("no old page");
        let p = self.page(blk)?;
        if extended {
            page_init(&mut p[..], PAGETYPE_REGULAR);
        }
        let off = add_item(&mut p[..], t, 0, false).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "failed to add BRIN tuple to new page"
            )
        })?;
        let (map, _) = revmap_pos(self.ppr, heap_blk);
        let ppr = self.ppr;
        self.lock(map)?;
        set_revmap_ptr(&mut self.page(map)?[..], ppr, heap_blk, Some((blk, off)));
        let mut main = Vec::with_capacity(10);
        main.extend_from_slice(&heap_blk.to_le_bytes());
        main.extend_from_slice(&ppr.to_le_bytes());
        main.extend_from_slice(&off.to_le_bytes());
        let info = xlog::INSERT | if extended { xlog::INIT_PAGE } else { 0 };
        let mut r = self.record(info, main);
        let f = crate::xlog::REGBUF_STANDARD
            | if extended {
                crate::xlog::REGBUF_WILL_INIT
            } else {
                0
            };
        r.block(0, self.ix.loc, Fork::Main, blk, f)
            .extend_from_slice(t);
        r.block(1, self.ix.loc, Fork::Main, map, 0);
        self.log(&r)?;
        self.unlock(blk)?;
        self.unlock(map)?;
        if extended {
            self.record_extended(blk)?;
        }
        Ok((blk, off))
    }

    /// `brin_doupdate`: replace `orig` at `old` by `new`; false if `old`
    /// no longer holds `orig` (or no longer has the room it seemed to).
    /// The old page (and a new one, in block order), then the revmap page.
    fn doupdate(&mut self, heap_blk: u32, old: Tid, orig: &[u8], new: &[u8]) -> Result<bool> {
        self.too_big(new.len())?;
        self.revmap_extend(heap_blk)?;
        // the caller's samepage, from a look without the lock
        let op = self.read(old.0)?;
        let samepage = is_regular(&op[..])
            && page_flags(&op[..]) & EVACUATE_PAGE == 0
            && can_samepage(&op[..], orig.len(), new.len());
        let (newblk, extended) = if samepage {
            self.lock(old.0)?;
            (None, false)
        } else {
            match self.insert_buffer(Some(old.0), new.len())? {
                None => return Ok(false),
                Some((b, _)) if b == old.0 => (None, false),
                Some((b, e)) => (Some(b), e),
            }
        };
        let op = self.read(old.0)?;
        let changed = !is_regular(&op[..])
            || old.1 > page::max_offset(&op[..])
            || page::item_id(&op[..], old.1).flags != page::LP_NORMAL
            || nbtree::item(&op[..], old.1) != orig;
        if changed
            || (page_flags(&op[..]) & EVACUATE_PAGE == 0
                && can_samepage(&op[..], orig.len(), new.len()))
        {
            if !changed {
                if !overwrite_item(&mut self.page(old.0)?[..], old.1, new) {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "failed to replace BRIN tuple"
                    ));
                }
                let mut r = self.record(xlog::SAMEPAGE_UPDATE, old.1.to_le_bytes().to_vec());
                r.block(
                    0,
                    self.ix.loc,
                    Fork::Main,
                    old.0,
                    crate::xlog::REGBUF_STANDARD,
                )
                .extend_from_slice(new);
                self.log(&r)?;
            }
            self.unlock(old.0)?;
            if let Some(nb) = newblk {
                if extended {
                    self.give_up_new(nb)?;
                } else {
                    self.unlock(nb)?;
                }
            }
            return Ok(!changed);
        }
        let Some(blk) = newblk else {
            // not the room the caller saw: start over
            self.unlock(old.0)?;
            return Ok(false);
        };
        let (map, _) = revmap_pos(self.ppr, heap_blk);
        self.lock(map)?;
        delete_no_compact(&mut self.page(old.0)?[..], old.1)?;
        let p = self.page(blk)?;
        if extended {
            page_init(&mut p[..], PAGETYPE_REGULAR);
        }
        let off = add_item(&mut p[..], new, 0, false).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "failed to add BRIN tuple to new page"
            )
        })?;
        let ppr = self.ppr;
        set_revmap_ptr(&mut self.page(map)?[..], ppr, heap_blk, Some((blk, off)));
        let mut main = Vec::with_capacity(14);
        main.extend_from_slice(&old.1.to_le_bytes());
        main.extend_from_slice(&[0, 0]);
        main.extend_from_slice(&heap_blk.to_le_bytes());
        main.extend_from_slice(&ppr.to_le_bytes());
        main.extend_from_slice(&off.to_le_bytes());
        let info = xlog::UPDATE | if extended { xlog::INIT_PAGE } else { 0 };
        let mut r = self.record(info, main);
        let f = crate::xlog::REGBUF_STANDARD
            | if extended {
                crate::xlog::REGBUF_WILL_INIT
            } else {
                0
            };
        r.block(0, self.ix.loc, Fork::Main, blk, f)
            .extend_from_slice(new);
        r.block(1, self.ix.loc, Fork::Main, map, 0);
        r.block(
            2,
            self.ix.loc,
            Fork::Main,
            old.0,
            crate::xlog::REGBUF_STANDARD,
        );
        self.log(&r)?;
        self.unlock(map)?;
        self.unlock(blk)?;
        self.unlock(old.0)?;
        if extended {
            self.record_extended(blk)?;
        }
        Ok(true)
    }

    /// `brinRevmapDesummarizeRange`. ponytail: the regular page is locked
    /// before the revmap page (stock locks them the other way round, the
    /// reverse of its updates'), and the pointer checked again under both.
    fn desummarize(&mut self, heap_blk: u32) -> Result<bool> {
        let (map, idx) = revmap_pos(self.ppr, heap_blk);
        if map > self.last_revmap {
            return Ok(true);
        }
        loop {
            let Some(tid) = revmap_ptr(&self.read(map)?[..], idx) else {
                return Ok(true);
            };
            let p = self.lock(tid.0)?;
            if !is_regular(&p[..]) {
                self.unlock(tid.0)?;
                return Ok(false);
            }
            if revmap_ptr(&self.lock(map)?[..], idx) != Some(tid) {
                self.unlock(map)?;
                self.unlock(tid.0)?;
                continue;
            }
            if tid.1 > page::max_offset(&p[..]) || !item_used(&p[..], tid.1) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "corrupted BRIN index: inconsistent range map"
                ));
            }
            let ppr = self.ppr;
            set_revmap_ptr(&mut self.page(map)?[..], ppr, heap_blk, None);
            delete_no_compact(&mut self.page(tid.0)?[..], tid.1)?;
            let mut main = Vec::with_capacity(10);
            main.extend_from_slice(&ppr.to_le_bytes());
            main.extend_from_slice(&heap_blk.to_le_bytes());
            main.extend_from_slice(&tid.1.to_le_bytes());
            let mut r = self.record(xlog::DESUMMARIZE, main);
            r.block(0, self.ix.loc, Fork::Main, map, 0);
            r.block(
                1,
                self.ix.loc,
                Fork::Main,
                tid.0,
                crate::xlog::REGBUF_STANDARD,
            );
            self.log(&r)?;
            self.unlock(map)?;
            self.unlock(tid.0)?;
            return Ok(true);
        }
    }
}

fn xid(x: &Transaction) -> u32 {
    x.xid_if_any().unwrap_or(0)
}

/// brinbuild's metapage: a new (or emptied, for REINDEX) file gets block
/// 0 and an `XLOG_BRIN_CREATE_INDEX` record.
pub fn create(x: &Transaction, ix: &BrinIndex, ppr: u32) -> Result<()> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    if pool.nblocks(&c.smgr, ix.loc, Fork::Main)? != 0 {
        pool.truncate(&c.smgr, ix.loc)?;
    }
    pool.extend(&c.smgr, ix.loc, Fork::Main, |p| {
        meta_init(p, ppr, CURRENT_VERSION)
    })?;
    let mut main = ppr.to_le_bytes().to_vec();
    main.extend_from_slice(&(CURRENT_VERSION as u16).to_le_bytes());
    let mut r = crate::xlog::Record::new(crate::xlog::RM_BRIN_ID, xlog::CREATE_INDEX, xid(x));
    r.main = main;
    r.block(
        0,
        ix.loc,
        Fork::Main,
        METAPAGE_BLKNO,
        crate::xlog::REGBUF_WILL_INIT | crate::xlog::REGBUF_STANDARD,
    );
    c.buffers.log(&mut pool, &r)?;
    Ok(())
}

/// `brinbuildempty`: the metapage only (logged whole).
pub fn build_empty(c: &Cluster, loc: RelFileLocator, fork: Fork, ppr: u32) -> Result<()> {
    let mut pool = c.buffers.write(&c.io);
    pool.extend(&c.smgr, loc, fork, |p| meta_init(p, ppr, CURRENT_VERSION))?;
    Ok(())
}

/// brinbuild of an empty table (TRUNCATE): the metapage and the empty
/// tuple of range 0 (`brin_fill_empty_ranges`).
pub fn build_empty_table(x: &Transaction, ix: &BrinIndex, ppr: u32, natts: usize) -> Result<()> {
    create(x, ix, ppr)?;
    let t = form_tuple(
        &vec![Vec::new(); natts],
        0,
        &MemTuple::new(natts),
        b'p',
        "UTF8",
    )?;
    insert_tuple(x, ix, 0, &t).map(|_| ())
}

/// The line pointer count of heap page `blk` (0 past the end): the
/// tuples a lossy bitmap page stands for.
pub fn heap_max_offset(c: &Cluster, loc: RelFileLocator, blk: u32) -> Result<u16> {
    let mut pool = c.buffers.share(&c.io);
    if blk >= pool.nblocks(&c.smgr, loc, Fork::Main)? {
        return Ok(0);
    }
    let mut p: Page = Box::new([0; BLCKSZ]);
    pool.get(&c.smgr, c.checksums(), loc, Fork::Main, blk, &mut p)?;
    Ok(page::max_offset(&p[..]))
}

/// `pagesPerRange` from the metapage.
pub fn pages_per_range(c: &Cluster, ix: &BrinIndex) -> Result<u32> {
    let mut pool = c.buffers.share(&c.io);
    Ok(Op::new(&mut pool, c, ix, 0)?.ppr)
}

/// `brinGetStats`: (pagesPerRange, lastRevmapPage).
pub fn stats(c: &Cluster, ix: &BrinIndex) -> Result<(u32, u32)> {
    let mut pool = c.buffers.share(&c.io);
    let op = Op::new(&mut pool, c, ix, 0)?;
    Ok((op.ppr, op.last_revmap))
}

/// `brinGetTupleForHeapBlock`: the summary tuple of the range holding
/// `heap_blk` and its TID.
pub fn get_tuple(c: &Cluster, ix: &BrinIndex, heap_blk: u32) -> Result<Option<(Tid, Vec<u8>)>> {
    let mut pool = c.buffers.share(&c.io);
    Op::new(&mut pool, c, ix, 0)?.get_tuple(heap_blk)
}

/// Every range's tuple, for ranges starting below `nblocks` (a scan).
pub fn ranges(c: &Cluster, ix: &BrinIndex, nblocks: u32) -> Result<(u32, Vec<Option<Vec<u8>>>)> {
    let mut pool = c.buffers.share(&c.io);
    let mut op = Op::new(&mut pool, c, ix, 0)?;
    let ppr = op.ppr;
    let mut out = Vec::new();
    let mut blk = 0u64;
    while blk < nblocks as u64 {
        out.push(op.get_tuple(blk as u32)?.map(|(_, t)| t));
        blk += ppr as u64;
    }
    Ok((ppr, out))
}

/// `brin_doinsert`: a new tuple for the range at `heap_blk`.
pub fn insert_tuple(x: &Transaction, ix: &BrinIndex, heap_blk: u32, t: &[u8]) -> Result<Tid> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    Op::new(&mut pool, c, ix, xid(x))?.doinsert(heap_blk, t)
}

/// `brin_doupdate`: replace tuple `orig` at `old` by `new`; false if
/// `old` holds something else now (start over).
pub fn update_tuple(
    x: &Transaction,
    ix: &BrinIndex,
    heap_blk: u32,
    old: Tid,
    orig: &[u8],
    new: &[u8],
) -> Result<bool> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    Op::new(&mut pool, c, ix, xid(x))?.doupdate(heap_blk, old, orig, new)
}

/// `terminate_brin_buildstate`: what is left of the build's last page goes
/// to the FSM; the index's relcache invalidation (its `pg_class` update)
/// forgets the insert target block.
pub fn finish_build(c: &Cluster, ix: &BrinIndex) -> Result<()> {
    let mut pool = c.buffers.write(&c.io);
    if let Some(blk) = c.target_block(ix.loc) {
        let mut op = Op::new(&mut pool, c, ix, 0)?;
        let free = nbtree::free_space(&op.read(blk)?[..]);
        crate::freespace::record(op.pool, c, ix.loc, blk, free)?;
        crate::freespace::vacuum_range(op.pool, c, ix.loc, blk, blk + 1)?;
    }
    c.forget_target_block(ix.loc);
    Ok(())
}

/// `brin_vacuum_scan`: every regular page's free space into the FSM, then
/// its upper levels. (ponytail: an uninitialized page, left by a crash
/// after extension, isn't initialized here.)
pub fn vacuum_scan(c: &Cluster, ix: &BrinIndex) -> Result<()> {
    let mut pool = c.buffers.write(&c.io);
    let mut op = Op::new(&mut pool, c, ix, 0)?;
    for blk in 0..op.nblocks()? {
        let p = op.read(blk)?;
        if is_regular(&p[..]) {
            crate::freespace::record(op.pool, c, ix.loc, blk, free_space(&p[..]))?;
        }
    }
    crate::freespace::vacuum_range(op.pool, c, ix.loc, 0, u32::MAX)
}

/// `brinRevmapDesummarizeRange` (true: done).
pub fn desummarize(x: &Transaction, ix: &BrinIndex, heap_blk: u32) -> Result<bool> {
    let c = x.cluster();
    let mut pool = c.buffers.write(&c.io);
    Op::new(&mut pool, c, ix, xid(x))?.desummarize(heap_blk)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int4() -> Attr {
        Attr {
            name: "v".into(),
            typid: 23,
            len: 4,
            byval: true,
            align: b'i',
            storage: b'p',
        }
    }

    #[test]
    fn sizes() {
        assert_eq!(REVMAP_PAGE_MAXITEMS, 1360);
        assert_eq!(MAX_ITEM_SIZE, 8152);
    }

    #[test]
    fn tuple_round_trip() {
        let stored = vec![vec![int4(), int4()], vec![int4(), int4()]];
        let mut mt = MemTuple::new(2);
        mt.empty_range = false;
        mt.cols[0] = Values {
            hasnulls: true,
            allnulls: false,
            values: vec![Datum::from_i32(1), Datum::from_i32(9)],
            mem: None,
        };
        let t = form_tuple(&stored, 7, &mt, b'p', "UTF8").unwrap();
        // 5-byte header + 1 bitmap byte, MAXALIGNed; two int4s
        assert_eq!(t.len(), 16);
        assert_eq!(t[4], 8 | NULLS_MASK);
        assert_eq!(t[5], 0b0110);
        let mut back = deform_tuple(&stored, &t, "UTF8").unwrap();
        back.blkno = 7;
        mt.blkno = 7;
        assert_eq!(back, mt);
        let ph = form_placeholder(2, 3);
        let m = deform_tuple(&stored, &ph, "UTF8").unwrap();
        assert!(m.placeholder && m.empty_range && m.cols[1].allnulls);
    }

    #[test]
    fn add_and_delete_items() {
        let mut p = [0u8; BLCKSZ];
        page_init(&mut p, PAGETYPE_REGULAR);
        let a = [1u8; 16];
        let b = [2u8; 24];
        assert_eq!(add_item(&mut p, &a, 0, false), Some(1));
        assert_eq!(add_item(&mut p, &b, 0, false), Some(2));
        delete_no_compact(&mut p, 1).unwrap();
        assert_eq!(page::max_offset(&p), 2);
        assert_eq!(nbtree::item(&p, 2), &b);
        // the hole isn't reused without PD_HAS_FREE_LINES
        assert_eq!(add_item(&mut p, &a, 0, false), Some(3));
        delete_no_compact(&mut p, 3).unwrap();
        assert_eq!(page::max_offset(&p), 2);
        // redo puts an item back at its unused offset
        assert_eq!(add_item(&mut p, &a, 1, true), Some(1));
        assert_eq!(nbtree::item(&p, 1), &a);
    }
}
