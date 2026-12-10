//! GiST indexes in stock's on-disk format (src/include/access/gist.h,
//! gist_private.h; src/backend/access/gist/README): no metapage, the root
//! at block 0, pages with a `GISTPageOpaqueData` special space (NSN,
//! rightlink, flags, page id), leaf tuples pointing at heap rows and
//! internal tuples whose t_tid is the downlink (offset 0xffff).
//!
//! - [`insert`]: `gistdoinsert` with page splits by the opclass's
//!   picksplit (gist.c, gistsplit.c, gistutil.c);
//! - [`build`]: `CREATE INDEX`: sorted bottom-up build when every key
//!   column has a sortsupport proc, else one insert per row (gistbuild.c);
//! - [`scan`]: the best-first search of gistget.c with stock's pairing
//!   heap order (plain, bitmap and distance-ordered scans).
//!
//! The opclass support functions come in [`GistIndex::ops`]
//! (`types::gist`).
//!
//! WAL: each changed page goes as a full-page image before its lock is
//! let go ([`Rel::log_pages`]); [`xlog`] replays stock's GiST records.
//!
//! Concurrency as stock's (gist/README): writers lock pages one by one
//! through [`Buffers::write`](crate::bufmgr::Buffers::write) (see
//! [`insert`]); a split gives its left half as NSN the LSN of its parent's
//! update and `F_FOLLOW_RIGHT` until then, and scans copy pages unlocked
//! and follow a rightlink when a page's NSN is past the LSN its parent had
//! when read. A no-WAL relation's LSNs come from `XLOG_NOOP` records.
//!
//! VACUUM deletes empty leaves and recycles them through the index's FSM
//! ([`vacuum`], [`Rel::alloc`]).
//!
//! Not done (ponytail): GiST's own WAL records for inserts and splits,
//! LP_DEAD pruning, the buffering build (`buffering = on` builds by
//! inserts), and `TOAST_INDEX_HACK` compression of big keys.

pub mod build;
pub mod insert;
pub mod scan;
mod split;
pub mod vacuum;
pub(crate) mod xlog;

use crate::bufmgr::Pool;
use crate::nbtree::{self, read_tid, write_tid};
use crate::{
    Attr, BLCKSZ, Cluster, Fork, RelFileLocator, Result, Tid, Transaction, page, u16_at, u32_at,
};
use errors::{error, sqlstate};
use std::sync::Arc;
use types::Datum;
use types::gist::GistOpclass;

/// `pg_am` OID of gist.
pub const GIST_AM_OID: u32 = 783;
pub const GIST_ROOT_BLKNO: u32 = 0;
pub const INVALID_BLOCK: u32 = u32::MAX;

// GISTPageOpaqueData.flags
pub const F_LEAF: u16 = 1 << 0;
pub const F_DELETED: u16 = 1 << 1;
pub const F_TUPLES_DELETED: u16 = 1 << 2;
pub const F_FOLLOW_RIGHT: u16 = 1 << 3;
pub const F_HAS_GARBAGE: u16 = 1 << 4;
pub const GIST_PAGE_ID: u16 = 0xFF81;
/// `GistBuildLSN`.
pub const BUILD_LSN: u64 = 1;
/// pg_control.h `XLOG_NOOP`.
const XLOG_NOOP: u8 = 0x20;
/// `TUPLE_IS_VALID`, `TUPLE_IS_INVALID`.
const TUPLE_IS_VALID: u16 = 0xffff;
const TUPLE_IS_INVALID: u16 = 0xfffe;
pub const GIST_MAX_SPLIT_PAGES: usize = 75;
pub const GIST_DEFAULT_FILLFACTOR: usize = 90;

/// `sizeof(GISTPageOpaqueData)`.
const OPAQUE: usize = 16;
const SPECIAL: usize = BLCKSZ - OPAQUE;
/// `GiSTPageSize`.
pub const PAGE_SIZE: usize = BLCKSZ - page::HEADER_SIZE - OPAQUE;
/// `sizeof(ItemIdData)`.
const ITEMID: usize = 4;

pub type Page = Box<[u8; BLCKSZ]>;

fn new_page() -> Page {
    Box::new([0u8; BLCKSZ])
}

/// What GiST code needs to know about an index (`GISTSTATE`).
#[derive(Clone)]
pub struct GistIndex {
    pub loc: RelFileLocator,
    /// For error messages.
    pub name: String,
    /// The leaf tuple descriptor: key columns (stored as their opclass's
    /// key type), then INCLUDE columns. Internal tuples have the key
    /// columns only.
    pub atts: Vec<Attr>,
    pub nkey: usize,
    /// Per key column.
    pub ops: Vec<Arc<dyn GistOpclass>>,
    /// The encoding its INCLUDE text columns are stored in ([`crate::dbenc`]).
    pub enc: &'static str,
}

/// A key column value (`None` = NULL).
pub type Key = Option<Datum>;

// --- page special space ---

pub fn nsn(p: &[u8]) -> u64 {
    (u32_at(p, SPECIAL) as u64) << 32 | u32_at(p, SPECIAL + 4) as u64
}
fn set_nsn(p: &mut [u8], v: u64) {
    p[SPECIAL..SPECIAL + 4].copy_from_slice(&((v >> 32) as u32).to_le_bytes());
    p[SPECIAL + 4..SPECIAL + 8].copy_from_slice(&(v as u32).to_le_bytes());
}
pub fn rightlink(p: &[u8]) -> u32 {
    u32_at(p, SPECIAL + 8)
}
fn set_rightlink(p: &mut [u8], v: u32) {
    p[SPECIAL + 8..SPECIAL + 12].copy_from_slice(&v.to_le_bytes());
}
pub fn flags(p: &[u8]) -> u16 {
    u16_at(p, SPECIAL + 12)
}
fn set_flags(p: &mut [u8], f: u16) {
    p[SPECIAL + 12..SPECIAL + 14].copy_from_slice(&f.to_le_bytes());
}
pub fn is_leaf(p: &[u8]) -> bool {
    flags(p) & F_LEAF != 0
}
pub fn is_deleted(p: &[u8]) -> bool {
    flags(p) & F_DELETED != 0
}
pub fn follow_right(p: &[u8]) -> bool {
    flags(p) & F_FOLLOW_RIGHT != 0
}

/// `GistPageGetDeleteXid`: the next full xid when the page was deleted
/// (`FirstNormalFullTransactionId` if the page doesn't say).
pub(crate) fn delete_xid(p: &[u8]) -> u64 {
    if page::header(p).lower as usize >= page::HEADER_SIZE + 8 {
        crate::u64_at(p, page::HEADER_SIZE)
    } else {
        3
    }
}

/// `GistPageSetDeleted`.
pub(crate) fn set_deleted(p: &mut [u8], xid: u64) {
    set_flags(p, flags(p) | F_DELETED);
    page::set_lower(p, (page::HEADER_SIZE + 8) as u16);
    p[page::HEADER_SIZE..page::HEADER_SIZE + 8].copy_from_slice(&xid.to_le_bytes());
}

/// `gistPageRecyclable`: never used, or deleted before every snapshot
/// still running took its xmin (no scan can still follow a downlink to
/// it).
// matches src/backend/access/gist/gistutil.c gistPageRecyclable
pub(crate) fn recyclable(c: &Cluster, p: &[u8]) -> bool {
    page::is_new(p)
        || (is_deleted(p)
            && crate::nbtree::vacuum::removable(
                c,
                delete_xid(p),
                c.oldest_nonremovable(None, None),
            ))
}

/// `gistinitpage`.
pub(crate) fn init_page(p: &mut [u8], f: u16) {
    page::init(p, OPAQUE);
    set_rightlink(p, INVALID_BLOCK);
    set_flags(p, f);
    p[SPECIAL + 14..SPECIAL + 16].copy_from_slice(&GIST_PAGE_ID.to_le_bytes());
}

// --- tuples ---

/// `IndexTupleSize`.
pub fn tuple_size(t: &[u8]) -> usize {
    nbtree::tuple_size(t)
}
/// The heap TID of a leaf tuple.
pub fn heap_tid(t: &[u8]) -> Tid {
    read_tid(t, 0)
}
/// The child block of an internal tuple.
pub fn downlink(t: &[u8]) -> u32 {
    read_tid(t, 0).0
}
fn set_downlink(t: &mut [u8], blk: u32) {
    write_tid(t, 0, (blk, TUPLE_IS_VALID));
}
/// `GistTupleIsInvalid`.
fn tuple_is_invalid(t: &[u8]) -> bool {
    u16_at(t, 4) == TUPLE_IS_INVALID
}

impl GistIndex {
    fn key_atts(&self) -> &[Attr] {
        &self.atts[..self.nkey]
    }

    /// `gistFormTuple` (+ `gistCompressValues`): leaf tuples get every
    /// column, internal ones the keys.
    pub fn form_tuple(&self, values: &[Key], leaf: bool) -> Result<Vec<u8>> {
        let mut comp = Vec::with_capacity(values.len());
        for (i, v) in values.iter().enumerate() {
            comp.push(match v {
                Some(d) if i < self.nkey => Some(self.ops[i].compress(d, leaf)?),
                v => v.clone(),
            });
        }
        let atts = if leaf {
            &self.atts[..]
        } else {
            self.key_atts()
        };
        if !leaf {
            comp.truncate(self.nkey);
        }
        let comp = crate::dbenc::to_disk(|| self.enc, None, &crate::dbenc::no_types, atts, &comp)?;
        nbtree::form_tuple(atts, &comp, (0, TUPLE_IS_VALID))
    }

    /// The decompressed key columns of a tuple (`gistDeCompressAtt`).
    pub fn keys(&self, t: &[u8]) -> Result<Vec<Key>> {
        let raw = nbtree::deform(t, self.key_atts(), self.nkey)?;
        raw.into_iter()
            .enumerate()
            .map(|(i, k)| k.map(|d| self.ops[i].decompress(&d)).transpose())
            .collect()
    }

    /// All columns of a leaf tuple, undecompressed.
    pub fn columns(&self, t: &[u8]) -> Result<Vec<Key>> {
        let mut v = nbtree::deform(t, &self.atts, self.atts.len())?;
        crate::dbenc::from_disk(
            || self.enc,
            None,
            &crate::dbenc::no_types,
            &self.atts,
            &mut v,
        )?;
        Ok(v)
    }

    /// `gistpenalty` (the penalty procs are strict).
    fn penalty(&self, att: usize, orig: &Key, add: &Key) -> Result<f32> {
        Ok(match (orig, add) {
            (Some(o), Some(a)) => {
                let p = self.ops[att].penalty(o, a)?;
                if p.is_nan() || p < 0.0 { 0.0 } else { p }
            }
            (None, None) => 0.0,
            _ => f32::INFINITY,
        })
    }

    /// `gistMakeUnionItVec`: per key column, the union of the non-NULL
    /// keys of `tuples`.
    fn union_vec(&self, tuples: &[&[u8]]) -> Result<Vec<Key>> {
        let keys: Vec<Vec<Key>> = tuples.iter().map(|t| self.keys(t)).collect::<Result<_>>()?;
        let mut out = Vec::with_capacity(self.nkey);
        for att in 0..self.nkey {
            let mut v: Vec<&Datum> = keys.iter().filter_map(|k| k[att].as_ref()).collect();
            out.push(match v.len() {
                0 => None,
                n => {
                    if n == 1 {
                        v.push(v[0]);
                    }
                    Some(self.ops[att].union(&v)?)
                }
            });
        }
        Ok(out)
    }

    /// `gistunion`.
    fn union_tuple(&self, tuples: &[&[u8]]) -> Result<Vec<u8>> {
        let u = self.union_vec(tuples)?;
        self.form_tuple(&u, false)
    }

    /// `gistMakeUnionKey`.
    fn union_key(&self, att: usize, a: &Key, b: &Key) -> Result<Key> {
        Ok(match (a, b) {
            (None, None) => None,
            (Some(x), Some(y)) => Some(self.ops[att].union(&[x, y])?),
            (Some(x), None) | (None, Some(x)) => Some(self.ops[att].union(&[x, x])?),
        })
    }

    /// `gistKeyIsEQ`.
    fn key_eq(&self, att: usize, a: &Datum, b: &Datum) -> Result<bool> {
        self.ops[att].same(a, b)
    }

    /// `gistgetadjusted`: `old` widened to cover `add`, if it must change.
    fn get_adjusted(&self, old: &[u8], add: &[u8]) -> Result<Option<Vec<u8>>> {
        let (ok, ak) = (self.keys(old)?, self.keys(add)?);
        let mut neednew = false;
        let mut attr = Vec::with_capacity(self.nkey);
        for i in 0..self.nkey {
            let u = self.union_key(i, &ok[i], &ak[i])?;
            if !neednew
                && let Some(ud) = &u
                && ak[i].is_some()
            {
                match &ok[i] {
                    None => neednew = true,
                    Some(o) => {
                        if !self.key_eq(i, o, ud)? {
                            neednew = true;
                        }
                    }
                }
            }
            attr.push(u);
        }
        if !neednew {
            return Ok(None);
        }
        let mut t = self.form_tuple(&attr, false)?;
        t[0..6].copy_from_slice(&old[0..6]);
        Ok(Some(t))
    }
}

fn corrupted(ix: &GistIndex, blk: u32) -> errors::PgError {
    error!(
        sqlstate::INDEX_CORRUPTED,
        "index \"%s\" contains corrupted page at block %u", &ix.name, blk
    )
    .hint("Please REINDEX it.", vec![])
}

/// A GiST page (`ReadBuffer` + `gistcheckpage`).
pub(crate) fn read_page(pool: &Pool, c: &Cluster, ix: &GistIndex, blk: u32) -> Result<Page> {
    let mut p = new_page();
    pool.get(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk, &mut p)?;
    if page::is_new(&p[..]) {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" contains unexpected zero page at block %u", &ix.name, blk
        )
        .hint("Please REINDEX it.", vec![]));
    }
    if page::header(&p[..]).special as usize != SPECIAL {
        return Err(corrupted(ix, blk));
    }
    Ok(p)
}

/// The items of a page, in order (`gistextractpage`).
fn page_items(p: &[u8]) -> Vec<Vec<u8>> {
    (1..=page::max_offset(p))
        .map(|i| nbtree::item(p, i).to_vec())
        .collect()
}

/// `gistfillbuffer`: append `items`.
fn fill_buffer(p: &mut [u8], items: &[Vec<u8>]) -> Result<()> {
    for (off, (i, t)) in (page::max_offset(p) + 1..).zip(items.iter().enumerate()) {
        let sz = tuple_size(t);
        if !nbtree::add_item(p, t, sz, off) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "failed to add item to GiST index page, item %d out of %d, size %zu bytes",
                i as i32,
                items.len() as i32,
                sz
            ));
        }
    }
    Ok(())
}

/// `gistfitpage`.
fn fit_page(items: &[&[u8]]) -> bool {
    items.iter().map(|t| tuple_size(t) + ITEMID).sum::<usize>() <= PAGE_SIZE
}

/// An index's pages under the pool lock.
pub(crate) struct Rel<'a> {
    pub pool: &'a mut Pool,
    pub c: &'a Cluster,
    pub ix: &'a GistIndex,
    /// `gistchoose`'s coin flips (stock uses the global PRNG).
    prng: u64,
    /// The inserting transaction, for SSI conflict checks.
    pub x: Option<&'a Transaction>,
    /// Inserting during a build: nothing is logged nor let go until the
    /// end, and changed pages' LSN is `GistBuildLSN`.
    pub build: bool,
}

impl<'a> Rel<'a> {
    pub fn new(pool: &'a mut Pool, c: &'a Cluster, ix: &'a GistIndex) -> Rel<'a> {
        Rel {
            pool,
            c,
            ix,
            prng: 0x9E37_79B9_7F4A_7C15,
            x: None,
            build: false,
        }
    }
    pub fn read(&self, blk: u32) -> Result<Page> {
        read_page(self.pool, self.c, self.ix, blk)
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
        Ok(())
    }
    /// `LockBuffer(GIST_EXCLUSIVE)`: block `blk` held for change until
    /// [`Self::unlock`] (or the guard's end); a copy of it.
    pub fn lock(&mut self, blk: u32) -> Result<Page> {
        (self.pool).lock_page(&self.c.smgr, self.ix.loc, Fork::Main, blk)?;
        self.read(blk)
    }
    /// `LockBuffer(GIST_UNLOCK)` of a block held for change, whose
    /// changes [`Self::log_pages`] logged (kept until the end in a build).
    pub fn unlock(&mut self, blk: u32) -> Result<()> {
        if self.build {
            return Ok(());
        }
        (self.c.buffers).unlock(self.pool, self.ix.loc, Fork::Main, blk)
    }
    /// Log blocks `blks` (held, changed) as full-page images and stamp
    /// their LSN: the smallest of the records' LSNs comes back (what a
    /// split's left child gets as NSN, so that a scan that read any of
    /// these pages before sees it as older). A relation without WAL gets
    /// an `XLOG_NOOP` record's LSN (stock: `gistGetFakeLSN`), as the
    /// LSN/NSN interlock needs LSNs that grow; a build `GistBuildLSN`.
    pub fn log_pages(&mut self, blks: &[u32]) -> Result<u64> {
        use crate::xlog::{self, Record};
        let (c, loc) = (self.c, self.ix.loc);
        let fake = if self.build {
            Some(BUILD_LSN)
        } else if !self.pool.needs_wal(&c.smgr, loc, Fork::Main) {
            let r = Record::new(xlog::RM_XLOG_ID, XLOG_NOOP, 0);
            Some(c.buffers.log(self.pool, &r)?)
        } else {
            None
        };
        if let Some(lsn) = fake {
            for &b in blks {
                let p = (self.pool).page(&c.smgr, c.checksums(), loc, Fork::Main, b)?;
                xlog::set_page_lsn(&mut p[..], lsn);
            }
            return Ok(lsn);
        }
        let mut first = 0;
        for chunk in blks.chunks(xlog::MAX_BLOCKS - 1) {
            let mut r = Record::new(xlog::RM_XLOG_ID, xlog::XLOG_FPI, 0);
            for (i, &b) in chunk.iter().enumerate() {
                let flags = xlog::REGBUF_FORCE_IMAGE | xlog::REGBUF_STANDARD;
                r.block(i as u8, loc, Fork::Main, b, flags);
            }
            let lsn = c.buffers.log(self.pool, &r)?;
            if first == 0 {
                first = lsn;
            }
        }
        Ok(first)
    }
    /// `gistNewBuffer` + `GISTInitBuffer`: a page initialized with flags
    /// `f`, held: a recyclable one the index's FSM knows of
    /// (`GetFreeIndexPage`) if it is free to lock at once
    /// (`ConditionalLockBuffer`), else a new one at the end of the file.
    // matches src/backend/access/gist/gistutil.c gistNewBuffer
    pub fn alloc(&mut self, f: u16) -> Result<u32> {
        let (c, loc) = (self.c, self.ix.loc);
        // (a build's index is new: nothing in its FSM)
        while !self.build
            && let Some(blk) =
                crate::freespace::get_page_with_free_space(self.pool, c, loc, BLCKSZ / 2)?
        {
            // RecordUsedIndexPage
            crate::freespace::record(self.pool, c, loc, blk, 0)?;
            // a stale entry for a page of ours in use
            if self.pool.holds(loc, Fork::Main, blk) {
                continue;
            }
            let Some(lp) = (self.pool).try_lock_page(&c.smgr, loc, Fork::Main, blk)? else {
                continue;
            };
            let mut p = new_page();
            p.copy_from_slice(&lp[..]);
            if !page::is_new(&p[..]) {
                if page::header(&p[..]).special as usize != SPECIAL {
                    self.unlock(blk)?;
                    return Err(corrupted(self.ix, blk));
                }
                if !recyclable(c, &p[..]) {
                    self.unlock(blk)?;
                    continue;
                }
                if self.pool.needs_wal(&c.smgr, loc, Fork::Main) {
                    // gistXLogPageReuse: gistxlogPageReuse {locator, block,
                    // snapshotConflictHorizon, isCatalogRel}
                    use crate::xlog::{Put, RM_GIST_ID, Record};
                    let mut r = Record::new(RM_GIST_ID, xlog::PAGE_REUSE, 0);
                    r.main.locator(&loc).u32(blk).u64(delete_xid(&p[..]));
                    r.main.u8(0); // ponytail: isCatalogRel always false
                    c.buffers.log(self.pool, &r)?;
                }
            }
            let mut np = new_page();
            init_page(&mut np[..], f);
            self.write(blk, &np[..])?;
            return Ok(blk);
        }
        let (blk, _) = self
            .pool
            .extend(&self.c.smgr, self.ix.loc, Fork::Main, |p| init_page(p, f))?;
        Ok(blk)
    }
    fn coin(&mut self) -> bool {
        // xorshift64*
        let mut x = self.prng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.prng = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 63 != 0
    }
}
