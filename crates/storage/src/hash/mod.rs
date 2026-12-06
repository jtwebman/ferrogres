//! Hash indexes in stock's on-disk format (src/include/access/hash.h;
//! src/backend/access/hash/README): the metapage (block 0) with the
//! bucket mapping (`hashm_spares`, split points) and the overflow bitmaps'
//! blocks, primary bucket pages, overflow pages chained to them, and bitmap
//! pages; index tuples hold only the 32-bit hash code, sorted by it within
//! each page.
//!
//! - [`insert`]: `_hash_init` (CREATE INDEX's empty index), `_hash_doinsert`
//!   with overflow pages (hashovfl.c `_hash_addovflpage`) and bucket splits
//!   (hashpage.c `_hash_expandtable`, `_hash_splitbucket`), and the build
//!   (hash.c `hashbuild`, hashsort.c);
//! - [`vacuum`]: `hashbulkdelete`, `hashbucketcleanup`, `_hash_squeezebucket`
//!   and `_hash_freeovflpage`;
//! - [`search`]: the TIDs of one hash code (hashsearch.c);
//! - [`xlog`]: replay of stock's hash rmgr (hash_xlog.c), which is what
//!   everything here logs.
//!
//! Hash codes come from the caller (the opclass's support function 1).
//!
//! Concurrency as stock's (hash/README "Lock Definitions"): writers lock
//! pages one by one through [`Buffers::write`](crate::bufmgr::Buffers::write),
//! bucket pages before bitmap pages before the metapage, two buckets'
//! primary pages lower bucket first. Scans and inserts keep the primary
//! bucket page pinned ([`Pin`]) while in the bucket; squeezing it,
//! cleaning up after its split or splitting it takes its cleanup lock
//! (no other pin: VACUUM waits for one, splits and squeezes give up). A
//! bucket's primary page holds the bucket count as of its last split, so
//! a reader of an older metapage notices and retries.
//!
//! Not done (ponytail): LP_DEAD hints (never set: `_hash_kill_items`;
//! `_hash_vacuum_one_page` only runs on stock-set ones), finishing a split
//! a stock crash left half done (`_hash_finish_split`: scans still read
//! such buckets right; the bucket isn't split again), and the cached
//! metapage (a copy is read each time).

pub mod insert;
pub mod vacuum;
pub(crate) mod xlog;

use crate::bufmgr::Pool;
use crate::nbtree::{self, read_tid, write_tid};
use crate::{BLCKSZ, Cluster, Fork, Oid, RelFileLocator, Result, Tid, page, u16_at, u32_at};
use errors::{error, sqlstate};

/// `pg_am` OID of hash.
pub const HASH_AM_OID: u32 = 405;
pub const HASH_METAPAGE: u32 = 0;
pub const HASH_MAGIC: u32 = 0x6440640;
pub const HASH_VERSION: u32 = 4;
pub const INVALID_BLOCK: u32 = u32::MAX;
pub const INVALID_BUCKET: u32 = u32::MAX;

// hasho_flag
pub const LH_UNUSED_PAGE: u16 = 0;
pub const LH_OVERFLOW_PAGE: u16 = 1 << 0;
pub const LH_BUCKET_PAGE: u16 = 1 << 1;
pub const LH_BITMAP_PAGE: u16 = 1 << 2;
pub const LH_META_PAGE: u16 = 1 << 3;
pub const LH_BUCKET_BEING_POPULATED: u16 = 1 << 4;
pub const LH_BUCKET_BEING_SPLIT: u16 = 1 << 5;
pub const LH_BUCKET_NEEDS_SPLIT_CLEANUP: u16 = 1 << 6;
pub const LH_PAGE_HAS_DEAD_TUPLES: u16 = 1 << 7;
pub const HASHO_PAGE_ID: u16 = 0xFF80;

pub const HASH_DEFAULT_FILLFACTOR: usize = 75;
const HASH_MAX_BITMAPS: usize = 1024;
const HASH_SPLITPOINT_PHASE_BITS: u32 = 2;
const HASH_SPLITPOINT_PHASE_MASK: u32 = 3;
const HASH_SPLITPOINT_GROUPS_WITH_ONE_PHASE: u32 = 10;
const HASH_MAX_SPLITPOINTS: usize = 98;
/// `INDEX_MOVED_BY_SPLIT_MASK` (`INDEX_AM_RESERVED_BIT`) in `t_info`.
pub const INDEX_MOVED_BY_SPLIT_MASK: u16 = 0x2000;
/// A hash index tuple: `IndexTupleData` and the uint32 hash code,
/// MAXALIGNed (`index_form_tuple`).
pub const TUPLE_SIZE: usize = 16;

/// `sizeof(HashPageOpaqueData)`.
const OPAQUE: usize = 16;
const SPECIAL: usize = BLCKSZ - OPAQUE;
/// `PageGetContents`: where the metapage data and the bitmap start.
const CONTENTS: usize = page::HEADER_SIZE;
/// `sizeof(HashMetaPageData)`.
const META_SIZE: usize = 4544;

pub type Page = Box<[u8; BLCKSZ]>;

fn new_page() -> Page {
    Box::new([0u8; BLCKSZ])
}

/// What hash code needs to know about an index.
#[derive(Clone, Debug)]
pub struct HashIndex {
    pub loc: RelFileLocator,
    /// For error messages.
    pub name: String,
    /// `hashm_procid`: the opclass's support function 1.
    pub procid: Oid,
    /// Reloption `fillfactor` (percent).
    pub fillfactor: usize,
}

// --- page special space ---

pub fn prev(p: &[u8]) -> u32 {
    u32_at(p, SPECIAL)
}
pub fn next(p: &[u8]) -> u32 {
    u32_at(p, SPECIAL + 4)
}
pub fn bucket(p: &[u8]) -> u32 {
    u32_at(p, SPECIAL + 8)
}
pub fn flag(p: &[u8]) -> u16 {
    u16_at(p, SPECIAL + 12)
}
fn put32(p: &mut [u8], at: usize, v: u32) {
    p[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn set_prev(p: &mut [u8], v: u32) {
    put32(p, SPECIAL, v)
}
pub(crate) fn set_next(p: &mut [u8], v: u32) {
    put32(p, SPECIAL + 4, v)
}
pub(crate) fn set_flag(p: &mut [u8], v: u16) {
    p[SPECIAL + 12..SPECIAL + 14].copy_from_slice(&v.to_le_bytes());
}

/// `_hash_pageinit`.
pub(crate) fn clear_flag(p: &mut [u8], bits: u16) {
    let f = flag(p);
    set_flag(p, f & !bits);
}

pub(crate) fn pageinit(p: &mut [u8]) {
    page::init(p, OPAQUE);
}

/// The special space of a page (`hasho_*`); the page id goes in too.
pub(crate) fn set_opaque(p: &mut [u8], prev: u32, next: u32, bucket: u32, flag: u16) {
    put32(p, SPECIAL, prev);
    put32(p, SPECIAL + 4, next);
    put32(p, SPECIAL + 8, bucket);
    set_flag(p, flag);
    p[SPECIAL + 14..SPECIAL + 16].copy_from_slice(&HASHO_PAGE_ID.to_le_bytes());
}

/// `_hash_initbuf`.
pub(crate) fn initbuf(p: &mut [u8], max_bucket: u32, num_bucket: u32, flag: u16, initpage: bool) {
    if initpage {
        pageinit(p);
    }
    set_opaque(p, max_bucket, INVALID_BLOCK, num_bucket, flag);
}

/// A freed or never used page (`_hash_freeovflpage`, `_hash_alloc_buckets`).
pub(crate) fn unused_page(p: &mut [u8]) {
    pageinit(p);
    set_opaque(
        p,
        INVALID_BLOCK,
        INVALID_BLOCK,
        INVALID_BUCKET,
        LH_UNUSED_PAGE,
    );
}

/// `_hash_initbitmapbuffer`: every bit set ("in use").
pub(crate) fn init_bitmap(p: &mut [u8], bmsize: u16, initpage: bool) {
    if initpage {
        pageinit(p);
    }
    set_opaque(
        p,
        INVALID_BLOCK,
        INVALID_BLOCK,
        INVALID_BUCKET,
        LH_BITMAP_PAGE,
    );
    p[CONTENTS..CONTENTS + bmsize as usize].fill(0xFF);
    page::set_lower(p, (CONTENTS + bmsize as usize) as u16);
}

pub(crate) fn bitmap_word(p: &[u8], j: usize) -> u32 {
    u32_at(p, CONTENTS + 4 * j)
}
/// `SETBIT` / `CLRBIT` on a bitmap page.
pub(crate) fn set_bit(p: &mut [u8], bit: u32, on: bool) {
    let at = CONTENTS + (bit / 32) as usize * 4;
    let w = u32_at(p, at);
    let m = 1u32 << (bit % 32);
    put32(p, at, if on { w | m } else { w & !m });
}

// --- the metapage ---

/// `HashMetaPageData`.
#[derive(Clone, Debug)]
pub struct Meta {
    pub ntuples: f64,
    pub ffactor: u16,
    pub bsize: u16,
    pub bmsize: u16,
    pub bmshift: u16,
    pub maxbucket: u32,
    pub highmask: u32,
    pub lowmask: u32,
    pub ovflpoint: u32,
    pub firstfree: u32,
    pub nmaps: u32,
    pub procid: Oid,
    pub spares: Vec<u32>,
    pub mapp: Vec<u32>,
}

const M: usize = CONTENTS;

impl Meta {
    pub fn read(p: &[u8]) -> Meta {
        let w = |o| u32_at(p, M + o);
        Meta {
            ntuples: f64::from_le_bytes(p[M + 8..M + 16].try_into().unwrap()),
            ffactor: u16_at(p, M + 16),
            bsize: u16_at(p, M + 18),
            bmsize: u16_at(p, M + 20),
            bmshift: u16_at(p, M + 22),
            maxbucket: w(24),
            highmask: w(28),
            lowmask: w(32),
            ovflpoint: w(36),
            firstfree: w(40),
            nmaps: w(44),
            procid: w(48),
            spares: (0..HASH_MAX_SPLITPOINTS).map(|i| w(52 + 4 * i)).collect(),
            mapp: (0..HASH_MAX_BITMAPS).map(|i| w(444 + 4 * i)).collect(),
        }
    }

    /// Store everything but the magic number and version.
    pub fn write(&self, p: &mut [u8]) {
        p[M + 8..M + 16].copy_from_slice(&self.ntuples.to_le_bytes());
        for (o, v) in [
            (16, self.ffactor),
            (18, self.bsize),
            (20, self.bmsize),
            (22, self.bmshift),
        ] {
            p[M + o..M + o + 2].copy_from_slice(&v.to_le_bytes());
        }
        for (o, v) in [
            (24, self.maxbucket),
            (28, self.highmask),
            (32, self.lowmask),
            (36, self.ovflpoint),
            (40, self.firstfree),
            (44, self.nmaps),
            (48, self.procid),
        ] {
            put32(p, M + o, v);
        }
        for (i, v) in self.spares.iter().enumerate() {
            put32(p, M + 52 + 4 * i, *v);
        }
        for (i, v) in self.mapp.iter().enumerate() {
            put32(p, M + 444 + 4 * i, *v);
        }
    }

    /// `BUCKET_TO_BLKNO`.
    pub fn bucket_to_blkno(&self, b: u32) -> u32 {
        let spare = if b != 0 {
            self.spares[spareindex(b + 1) as usize - 1]
        } else {
            0
        };
        b + spare + 1
    }

    /// `_hash_hashkey2bucket` with this metapage's masks.
    pub fn bucket_of(&self, hash: u32) -> u32 {
        hashkey2bucket(hash, self.maxbucket, self.highmask, self.lowmask)
    }

    fn bmpg_shift(&self) -> u32 {
        self.bmshift as u32
    }
    fn bmpg_mask(&self) -> u32 {
        ((self.bmsize as u32) << 3) - 1
    }

    /// hashovfl.c `bitno_to_blkno`.
    fn bitno_to_blkno(&self, ovflbitnum: u32) -> u32 {
        let splitnum = self.ovflpoint;
        let ovflbitnum = ovflbitnum + 1;
        let mut i = 1;
        while i < splitnum && ovflbitnum > self.spares[i as usize] {
            i += 1;
        }
        get_totalbuckets(i) + ovflbitnum
    }

    /// `_hash_ovflblkno_to_bitno`.
    fn ovflblkno_to_bitno(&self, ovflblkno: u32) -> Result<u32> {
        for i in 1..=self.ovflpoint {
            if ovflblkno <= get_totalbuckets(i) {
                break;
            }
            let bitnum = ovflblkno - get_totalbuckets(i);
            if bitnum > self.spares[i as usize - 1] && bitnum <= self.spares[i as usize] {
                return Ok(bitnum - 1);
            }
        }
        Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid overflow block number %u", ovflblkno
        ))
    }
}

/// `_hash_init_metabuffer`: a new metapage for `num_tuples` rows.
pub(crate) fn init_metapage(
    p: &mut [u8],
    num_tuples: f64,
    procid: Oid,
    ffactor: u16,
    initpage: bool,
) {
    let dnumbuckets = num_tuples / ffactor as f64;
    let num_buckets = if dnumbuckets <= 2.0 {
        2
    } else if dnumbuckets >= 0x40000000 as f64 {
        0x40000000
    } else {
        get_totalbuckets(spareindex(dnumbuckets as u32))
    };
    let spare_index = spareindex(num_buckets) as usize;
    if initpage {
        pageinit(p);
    }
    set_opaque(
        p,
        INVALID_BLOCK,
        INVALID_BLOCK,
        INVALID_BUCKET,
        LH_META_PAGE,
    );
    put32(p, M, HASH_MAGIC);
    put32(p, M + 4, HASH_VERSION);
    // HashGetMaxBitmapSize
    let bsize = (BLCKSZ - (CONTENTS + OPAQUE)) as u16;
    let lshift = 15 - bsize.leading_zeros() as u16;
    let highmask = (num_buckets + 1).next_power_of_two() - 1;
    let mut m = Meta {
        ntuples: 0.0,
        ffactor,
        bsize,
        bmsize: 1 << lshift,
        bmshift: lshift + 3,
        maxbucket: num_buckets - 1,
        highmask,
        lowmask: highmask >> 1,
        ovflpoint: spare_index as u32,
        firstfree: 0,
        nmaps: 0,
        procid,
        spares: vec![0; HASH_MAX_SPLITPOINTS],
        mapp: vec![0; HASH_MAX_BITMAPS],
    };
    m.spares[spare_index] = 1;
    m.write(p);
    page::set_lower(p, (CONTENTS + META_SIZE) as u16);
}

// --- hashutil.c ---

/// `_hash_hashkey2bucket`.
pub fn hashkey2bucket(hashkey: u32, maxbucket: u32, highmask: u32, lowmask: u32) -> u32 {
    let b = hashkey & highmask;
    if b > maxbucket { b & lowmask } else { b }
}

/// `pg_ceil_log2_32`.
fn ceil_log2(n: u32) -> u32 {
    if n < 2 {
        0
    } else {
        32 - (n - 1).leading_zeros()
    }
}

/// `_hash_spareindex`.
pub fn spareindex(num_bucket: u32) -> u32 {
    let group = ceil_log2(num_bucket);
    if group < HASH_SPLITPOINT_GROUPS_WITH_ONE_PHASE {
        return group;
    }
    HASH_SPLITPOINT_GROUPS_WITH_ONE_PHASE
        + ((group - HASH_SPLITPOINT_GROUPS_WITH_ONE_PHASE) << HASH_SPLITPOINT_PHASE_BITS)
        + (((num_bucket - 1) >> (group - (HASH_SPLITPOINT_PHASE_BITS + 1)))
            & HASH_SPLITPOINT_PHASE_MASK)
}

/// `_hash_get_totalbuckets`.
pub fn get_totalbuckets(phase: u32) -> u32 {
    if phase < HASH_SPLITPOINT_GROUPS_WITH_ONE_PHASE {
        return 1 << phase;
    }
    let group = HASH_SPLITPOINT_GROUPS_WITH_ONE_PHASE
        + ((phase - HASH_SPLITPOINT_GROUPS_WITH_ONE_PHASE) >> HASH_SPLITPOINT_PHASE_BITS);
    let within = ((phase - HASH_SPLITPOINT_GROUPS_WITH_ONE_PHASE) & HASH_SPLITPOINT_PHASE_MASK) + 1;
    (1 << (group - 1)) + ((1 << (group - 1)) >> HASH_SPLITPOINT_PHASE_BITS) * within
}

/// `_hash_get_oldblock_from_newbucket`'s old bucket.
fn oldbucket_from_newbucket(new: u32) -> u32 {
    let mask = (1u32 << (31 - new.leading_zeros())) - 1;
    new & mask
}

// --- tuples ---

/// A hash index tuple pointing at `tid`.
pub fn form_tuple(hash: u32, tid: Tid) -> [u8; TUPLE_SIZE] {
    let mut t = [0u8; TUPLE_SIZE];
    write_tid(&mut t, 0, tid);
    t[6..8].copy_from_slice(&(TUPLE_SIZE as u16).to_le_bytes());
    t[8..12].copy_from_slice(&hash.to_le_bytes());
    t
}

/// `_hash_get_indextuple_hashkey` (data at `IndexInfoFindDataOffset`).
pub fn tuple_hash(t: &[u8]) -> u32 {
    let info = u16_at(t, 6);
    // a null bitmap never happens: hash keys aren't null
    let at = if info & 0x8000 != 0 { 16 } else { 8 };
    u32_at(t, at)
}
pub fn tuple_tid(t: &[u8]) -> Tid {
    read_tid(t, 0)
}
fn moved_by_split(t: &[u8]) -> bool {
    u16_at(t, 6) & INDEX_MOVED_BY_SPLIT_MASK != 0
}

pub(crate) fn item(p: &[u8], off: u16) -> &[u8] {
    nbtree::item(p, off)
}
fn item_dead(p: &[u8], off: u16) -> bool {
    page::item_id(p, off).flags == page::LP_DEAD
}

/// `_hash_binsearch`.
pub(crate) fn binsearch(p: &[u8], hash: u32) -> u16 {
    let (mut lower, mut upper) = (1u16, page::max_offset(p) + 1);
    while upper > lower {
        let off = (upper + lower) / 2;
        if tuple_hash(item(p, off)) < hash {
            lower = off + 1;
        } else {
            upper = off;
        }
    }
    lower
}

/// `PageGetFreeSpace`.
pub(crate) fn free_space(p: &[u8]) -> usize {
    nbtree::free_space(p)
}

/// `PageGetFreeSpaceForMultipleTuples`.
pub(crate) fn free_space_multi(p: &[u8], n: usize) -> usize {
    let space = u16_at(p, 14) as isize - u16_at(p, 12) as isize;
    let need = (n * 4) as isize;
    if space < need {
        0
    } else {
        (space - need) as usize
    }
}

/// `PageAddItem(page, itup, MAXALIGN size, off, false, false)`.
pub(crate) fn add_item(p: &mut [u8], t: &[u8], off: u16) -> bool {
    nbtree::add_item(p, t, t.len().next_multiple_of(8), off)
}

/// `PageIndexMultiDelete`: `offs` ascending.
pub(crate) fn multi_delete(p: &mut [u8], offs: &[u16]) {
    if offs.len() <= 2 {
        for &o in offs.iter().rev() {
            crate::gin::delete_item(p, o);
        }
        return;
    }
    let special = page::header(p).special as usize;
    let nline = page::max_offset(p);
    let old = p.to_vec();
    let mut kept: Vec<(u16, page::ItemId)> = Vec::new();
    for off in 1..=nline {
        if !offs.contains(&off) {
            kept.push((kept.len() as u16 + 1, page::item_id(&old, off)));
        }
    }
    p[12..14].copy_from_slice(&((page::HEADER_SIZE + 4 * kept.len()) as u16).to_le_bytes());
    // compactify_tuples: the tuples packed down from pd_special in line
    // pointer order (free space keeps its old bytes)
    let mut upper = special;
    for (n, id) in kept {
        let len = (id.len as usize).next_multiple_of(8);
        upper -= len;
        p[upper..upper + len].copy_from_slice(&old[id.off as usize..id.off as usize + len]);
        let w = upper as u32 | (id.flags as u32) << 15 | (id.len as u32) << 17;
        put32(p, page::HEADER_SIZE + 4 * (n as usize - 1), w);
    }
    p[14..16].copy_from_slice(&(upper as u16).to_le_bytes());
}

// --- pages through the pool ---

/// An index's pages under the pool lock.
pub(crate) struct Rel<'a> {
    pub pool: &'a mut Pool,
    pub c: &'a Cluster,
    pub loc: RelFileLocator,
    pub fork: Fork,
    pub name: &'a str,
    /// `xl_xid` of the records written.
    pub xid: crate::TransactionId,
}

/// A buffer pin ([`Rel::pin`]), let go when dropped.
pub(crate) struct Pin<'a> {
    b: &'a crate::bufmgr::Buffers,
    i: Option<usize>,
}

impl Drop for Pin<'_> {
    fn drop(&mut self) {
        if let Some(i) = self.i {
            self.b.unpin_frame(i);
        }
    }
}

impl<'a> Rel<'a> {
    /// A copy of block `blk` (`_hash_getbuf` + `_hash_checkpage(flags)`).
    pub fn read(&self, blk: u32, flags: u16) -> Result<Page> {
        let mut p = new_page();
        (self.pool).get(
            &self.c.smgr,
            self.c.checksums(),
            self.loc,
            self.fork,
            blk,
            &mut p,
        )?;
        self.checkpage(&p[..], blk, flags)?;
        Ok(p)
    }

    /// `_hash_checkpage`.
    fn checkpage(&self, p: &[u8], blk: u32, flags: u16) -> Result<()> {
        let corrupt = |msg: &'static str| {
            errors::PgError::new(
                errors::Severity::Error,
                sqlstate::INDEX_CORRUPTED,
                msg,
                errors::args![self.name, blk],
            )
            .hint("Please REINDEX it.", vec![])
        };
        if page::is_new(p) {
            return Err(corrupt(
                "index \"%s\" contains unexpected zero page at block %u",
            ));
        }
        if page::header(p).special as usize != SPECIAL {
            return Err(corrupt("index \"%s\" contains corrupted page at block %u"));
        }
        if flags != 0 && flag(p) & flags == 0 {
            return Err(corrupt("index \"%s\" contains corrupted page at block %u"));
        }
        if flags == LH_META_PAGE {
            if u32_at(p, M) != HASH_MAGIC {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\" is not a hash index", self.name
                ));
            }
            if u32_at(p, M + 4) != HASH_VERSION {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\" has wrong hash version", self.name
                )
                .hint("Please REINDEX it.", vec![]));
            }
        }
        Ok(())
    }

    pub fn meta(&self) -> Result<(Page, Meta)> {
        let p = self.read(HASH_METAPAGE, LH_META_PAGE)?;
        let m = Meta::read(&p[..]);
        Ok((p, m))
    }

    /// Block `blk` locked for change (`_hash_getbuf(HASH_WRITE)`): a copy
    /// to change and [`Self::put`] back; held until [`Self::unlock`].
    pub fn lock(&mut self, blk: u32, flags: u16) -> Result<Page> {
        (self.pool).lock_page(&self.c.smgr, self.loc, self.fork, blk)?;
        self.read(blk, flags)
    }

    /// [`Self::lock`] if no one else holds it (`ConditionalLockBuffer`).
    fn try_lock(&mut self, blk: u32, flags: u16) -> Result<Option<Page>> {
        let got = (self.pool).try_lock_page(&self.c.smgr, self.loc, self.fork, blk)?;
        match got {
            Some(_) => self.read(blk, flags).map(Some),
            None => Ok(None),
        }
    }

    /// `LockBuffer(BUFFER_LOCK_UNLOCK)` / `_hash_relbuf` of a block held
    /// (its changes are logged by then).
    pub fn unlock(&mut self, blk: u32) -> Result<()> {
        self.c.buffers.unlock(self.pool, self.loc, self.fork, blk)
    }

    pub fn meta_lock(&mut self) -> Result<(Page, Meta)> {
        let p = self.lock(HASH_METAPAGE, LH_META_PAGE)?;
        let m = Meta::read(&p[..]);
        Ok((p, m))
    }

    /// A pin on block `blk`'s buffer, kept until dropped: while a scan or
    /// writer has a bucket's primary page pinned, nobody gets its cleanup
    /// lock (squeezes, split cleanups, splits of it wait or give up).
    pub fn pin(&self, blk: u32) -> Result<Pin<'a>> {
        let b = &self.c.buffers;
        if self.loc.backend.is_some() {
            return Ok(Pin { b, i: None });
        }
        for _ in 0..1000 {
            if let Some(i) = b.pin_frame(&self.c.smgr, self.loc, self.fork, blk) {
                return Ok(Pin { b, i: Some(i) });
            }
            // the read's error, if that's why; else every frame is pinned
            self.read(blk, 0)?;
            std::thread::yield_now();
        }
        Err(error!(
            sqlstate::INTERNAL_ERROR,
            "no unpinned buffers available"
        ))
    }

    /// `IsBufferCleanupOK` of block `blk`, held, which we have `pins`
    /// [`Pin`]s on besides.
    pub fn cleanup_ok(&self, blk: u32, pins: u32) -> bool {
        self.pool.cleanup_ok(self.loc, self.fork, blk, pins)
    }

    /// `LockBufferForCleanup` of block `blk`, which `_pin` pins: locked
    /// once no one else has it pinned.
    // ponytail: polls (stock sleeps until the last other pin goes:
    // BM_PIN_COUNT_WAITER); pins are held for one bucket's read or insert.
    pub fn cleanup_lock(&mut self, blk: u32, flags: u16, _pin: &Pin) -> Result<Page> {
        loop {
            let p = self.lock(blk, flags)?;
            if self.cleanup_ok(blk, 1) {
                return Ok(p);
            }
            self.unlock(blk)?;
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
    }

    /// Put a changed page back (`MarkBufferDirty`); it must be locked.
    pub fn put(&mut self, blk: u32, p: &[u8]) -> Result<()> {
        debug_assert!(
            self.pool.holds(self.loc, self.fork, blk),
            "hash block {blk} changed unlocked"
        );
        let dst = (self.pool).page(&self.c.smgr, self.c.checksums(), self.loc, self.fork, blk)?;
        // a copy read before a record stamped the page keeps the newer LSN
        let lsn = crate::xlog::page_lsn(&dst[..]).max(crate::xlog::page_lsn(p));
        dst.copy_from_slice(p);
        if !page::is_new(&dst[..]) {
            crate::xlog::set_page_lsn(&mut dst[..], lsn);
        }
        Ok(())
    }

    /// Put a page initialized from scratch (`_hash_pageinit`: `pd_lsn` 0,
    /// so a record not marking it `WILL_INIT` carries its image); it must
    /// be locked.
    pub fn put_new(&mut self, blk: u32, p: &[u8]) -> Result<()> {
        debug_assert!(self.pool.holds(self.loc, self.fork, blk));
        let dst = (self.pool).page(&self.c.smgr, self.c.checksums(), self.loc, self.fork, blk)?;
        dst.copy_from_slice(p);
        Ok(())
    }

    pub fn put_meta(&mut self, p: &mut Page, m: &Meta) -> Result<()> {
        m.write(&mut p[..]);
        self.put(HASH_METAPAGE, &p[..])
    }

    fn nblocks(&mut self) -> Result<u32> {
        self.pool.nblocks(&self.c.smgr, self.loc, self.fork)
    }

    /// `_hash_getnewbuf` / `_hash_getinitbuf`: block `blk`, at or before
    /// the end, locked, as a freshly initialized page (returned, not yet
    /// put). The callers hold the metapage, so no one else extends.
    pub fn newbuf(&mut self, blk: u32) -> Result<Page> {
        let n = self.nblocks()?;
        if blk > n {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "access to noncontiguous page in hash index \"%s\"", self.name
            ));
        }
        if blk == n {
            (self.pool).extend(&self.c.smgr, self.loc, self.fork, pageinit)?;
        } else {
            (self.pool).lock_page(&self.c.smgr, self.loc, self.fork, blk)?;
        }
        let mut p = new_page();
        pageinit(&mut p[..]);
        Ok(p)
    }

    /// Extend the fork with zero pages up to `last`, which gets `p`, held
    /// (`_hash_alloc_buckets`' write past the end).
    pub fn extend_to(&mut self, last: u32, p: &[u8]) -> Result<()> {
        while self.nblocks()? < last {
            let (blk, _) = (self.pool).extend(&self.c.smgr, self.loc, self.fork, |_| {})?;
            self.unlock(blk)?;
        }
        let (_, dst) = (self.pool).extend(&self.c.smgr, self.loc, self.fork, |_| {})?;
        dst.copy_from_slice(p);
        Ok(())
    }

    /// Insert an `RM_HASH_ID` record; `blocks` (id, block, flags, data) in
    /// id order, all of them put already (but a `REGBUF_NO_CHANGE` one,
    /// which may be only pinned).
    pub fn log(
        &mut self,
        info: u8,
        main: Vec<u8>,
        blocks: Vec<(u8, u32, u8, Vec<u8>)>,
    ) -> Result<()> {
        let mut r = crate::xlog::Record::new(crate::xlog::RM_HASH_ID, info, self.xid);
        r.main = main;
        for (id, blk, flags, data) in blocks {
            *r.block(id, self.loc, self.fork, blk, flags) = data;
        }
        self.c.buffers.log(self.pool, &r).map(drop)
    }

    /// `log_newpage(..., page_std = true)` of a block already put.
    pub fn log_newpage(&mut self, blk: u32) -> Result<()> {
        use crate::xlog::{REGBUF_FORCE_IMAGE, REGBUF_STANDARD};
        let mut r =
            crate::xlog::Record::new(crate::xlog::RM_XLOG_ID, crate::xlog::XLOG_FPI, self.xid);
        r.block(
            0,
            self.loc,
            self.fork,
            blk,
            REGBUF_FORCE_IMAGE | REGBUF_STANDARD,
        );
        self.c.buffers.log(self.pool, &r).map(drop)
    }
}

// --- scans (hashsearch.c) ---

/// The heap TIDs of the index entries with hash code `hash`, in forward
/// scan order (`_hash_first` + `_hash_next`; a backward scan returns them
/// reversed). Dead items are skipped. Serializable transaction `ssi` (if
/// any) SIREAD-locks the primary bucket pages read (`_hash_first`).
///
/// Concurrency as stock's (hash/README "The reader algorithm"): the
/// bucket's primary page stays pinned while its chain is read page by
/// page, so no squeeze or split cleanup runs in it meanwhile; a bucket
/// being filled by a split is read without the tuples moved there, then
/// the bucket it splits from, pinned before the new bucket's flag is
/// checked again (so that split's cleanup waits for us).
pub fn search(c: &Cluster, ix: &HashIndex, hash: u32, ssi: Option<u64>) -> Result<Vec<Tid>> {
    let mut pool = c.buffers.share();
    let mut r = Rel {
        pool: &mut pool,
        c,
        loc: ix.loc,
        fork: Fork::Main,
        name: &ix.name,
        xid: 0,
    };
    let (bucket, blk, _pin, mut p, m) = r.bucket_page(hash, false)?;
    crate::predicate::lock_page(c, ssi, &ix.loc, Some(blk));
    let mut old = None;
    if flag(&p[..]) & LH_BUCKET_BEING_POPULATED != 0 {
        let oblk = m.bucket_to_blkno(oldbucket_from_newbucket(bucket));
        let opin = r.pin(oblk)?;
        r.read(oblk, LH_BUCKET_PAGE)?;
        p = r.read(blk, LH_BUCKET_PAGE)?;
        if flag(&p[..]) & LH_BUCKET_BEING_POPULATED != 0 {
            old = Some((oblk, opin));
        }
    }
    let mut out = Vec::new();
    r.read_bucket(p, hash, old.is_some(), &mut out)?;
    if let Some((oblk, _opin)) = old {
        crate::predicate::lock_page(c, ssi, &ix.loc, Some(oblk));
        let p = r.read(oblk, LH_BUCKET_PAGE)?;
        r.read_bucket(p, hash, false, &mut out)?;
    }
    Ok(out)
}

impl<'a> Rel<'a> {
    /// `_hash_getbucketbuf_from_hashkey`: the bucket of hash code `hash`,
    /// its primary page's block, a pin on it and the page (locked if
    /// `lock`), and the metapage as read. Retries while the bucket was
    /// split after the metapage was read (its `hasho_prevblkno` holds
    /// the bucket count as of its last split).
    pub fn bucket_page(
        &mut self,
        hash: u32,
        lock: bool,
    ) -> Result<(u32, u32, Pin<'a>, Page, Meta)> {
        let (_, mut m) = self.meta()?;
        loop {
            let bucket = m.bucket_of(hash);
            let blk = m.bucket_to_blkno(bucket);
            let pin = self.pin(blk)?;
            let p = if lock {
                self.lock(blk, LH_BUCKET_PAGE)?
            } else {
                self.read(blk, LH_BUCKET_PAGE)?
            };
            if prev(&p[..]) <= m.maxbucket {
                return Ok((bucket, blk, pin, p, m));
            }
            if lock {
                self.unlock(blk)?;
            }
            drop(pin);
            m = self.meta()?.1;
        }
    }
}

impl Rel<'_> {
    /// `_hash_readpage` along one bucket chain (`skip_moved`: a bucket being
    /// populated, whose moved tuples the old bucket still has).
    fn read_bucket(
        &self,
        mut p: Page,
        hash: u32,
        skip_moved: bool,
        out: &mut Vec<Tid>,
    ) -> Result<()> {
        loop {
            let max = page::max_offset(&p[..]);
            let mut off = binsearch(&p[..], hash);
            while off <= max {
                let t = item(&p[..], off);
                if tuple_hash(t) != hash {
                    break;
                }
                if !item_dead(&p[..], off) && !(skip_moved && moved_by_split(t)) {
                    out.push(tuple_tid(t));
                }
                off += 1;
            }
            let blk = next(&p[..]);
            if blk == INVALID_BLOCK {
                return Ok(());
            }
            p = self.read(blk, LH_OVERFLOW_PAGE)?;
        }
    }
}
