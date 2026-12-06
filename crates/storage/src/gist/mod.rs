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
//! WAL: our changed pages go as full-page images (the pool guard);
//! [`xlog`] replays stock's GiST records.
//!
//! Not done (ponytail): GiST's own WAL records, NSNs (we write
//! `GistBuildLSN` during a build and 0 after, so stock never follows our
//! rightlinks), VACUUM/page deletion/the FSM (new pages always extend the
//! file), LP_DEAD pruning, finishing a stock crash's incomplete split
//! (an error), the buffering build (`buffering = on` builds by inserts),
//! and `TOAST_INDEX_HACK` compression of big keys. Writers hold the page
//! pool's lock for a whole insert, and a scan reads the whole index it
//! needs under the lock at once, so no concurrent split is ever seen.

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
        nbtree::deform(t, &self.atts, self.atts.len())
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
}

impl<'a> Rel<'a> {
    pub fn new(pool: &'a mut Pool, c: &'a Cluster, ix: &'a GistIndex) -> Rel<'a> {
        Rel {
            pool,
            c,
            ix,
            prng: 0x9E37_79B9_7F4A_7C15,
            x: None,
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
    /// `gistNewBuffer`: a new page at the end of the file.
    pub fn alloc(&mut self, f: u16) -> Result<u32> {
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
