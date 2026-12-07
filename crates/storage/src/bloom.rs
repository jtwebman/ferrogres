//! contrib/bloom's index pages (bloom.h, blutils.c, blinsert.c, blscan.c,
//! blvacuum.c): a metapage, then pages of fixed-size signature tuples (the
//! heap TID and the signature words). The layout is stock's. Pages are
//! changed under a pool guard, which logs them as full-page images where
//! stock uses generic WAL.

use crate::heap::Tid;
use crate::xact::Transaction;
use crate::{BLCKSZ, Cluster, Fork, RelFileLocator, Result, page};
use errors::{error, sqlstate};

const META_BLKNO: u32 = 0;
const HEAD_BLKNO: u32 = 1;
const BLOOM_META: u16 = 1;
const BLOOM_DELETED: u16 = 2;
const PAGE_ID: u16 = 0xFF83;
const MAGIC: u32 = 0xDBAC_0DED;
const OPAQUE_SIZE: usize = 8;
/// `BloomMetaPageData`: magic, nStart, nEnd, `BloomOptions`, notFullPage.
const META_OPTS: usize = page::HEADER_SIZE + 8;
const META_NOTFULL: usize = META_OPTS + 136;
/// `BloomMetaBlockN`.
pub const META_BLOCKS: usize = (BLCKSZ - page::HEADER_SIZE - OPAQUE_SIZE - 144) / 4;
const TUPLE_HDR: usize = 6;
/// `INDEX_MAX_KEYS`.
pub const MAX_KEYS: usize = 32;
pub const SIGNWORDBITS: usize = 16;
pub const DEFAULT_LENGTH: i32 = 5 * SIGNWORDBITS as i32;
pub const DEFAULT_BITS: i32 = 2;

/// `BloomOptions`: signature length in words, bits per column.
#[derive(Clone, Debug, PartialEq)]
pub struct Opts {
    pub length: usize,
    pub bits: [i32; MAX_KEYS],
}

impl Opts {
    /// `makeDefaultBloomOptions`.
    pub fn default_opts() -> Opts {
        Opts {
            length: (DEFAULT_LENGTH as usize).div_ceil(SIGNWORDBITS),
            bits: [DEFAULT_BITS; MAX_KEYS],
        }
    }
    /// `bloptions`: `length` bits (rounded up to words) and `colN` bits.
    pub fn from_reloptions(opts: &[String]) -> Opts {
        let mut o = Opts::default_opts();
        for opt in opts {
            let Some((k, v)) = opt.split_once('=') else {
                continue;
            };
            let Ok(v) = v.parse::<i32>() else { continue };
            if k == "length" {
                o.length = (v as usize).div_ceil(SIGNWORDBITS);
            } else if let Some(n) = k.strip_prefix("col").and_then(|n| n.parse::<usize>().ok())
                && (1..=MAX_KEYS).contains(&n)
            {
                o.bits[n - 1] = v;
            }
        }
        o
    }

    fn tuple_size(&self) -> usize {
        TUPLE_HDR + 2 * self.length
    }
}

pub struct BloomIndex {
    pub loc: RelFileLocator,
    pub name: String,
}

fn u16_at(p: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([p[o], p[o + 1]])
}
fn u32_at(p: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(p[o..o + 4].try_into().unwrap())
}
fn put16(p: &mut [u8], o: usize, v: u16) {
    p[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

// opaque: maxoff, flags, unused, bloom_page_id at the page's end
const OPQ: usize = BLCKSZ - OPAQUE_SIZE;
fn maxoff(p: &[u8]) -> u16 {
    u16_at(p, OPQ)
}
fn flags(p: &[u8]) -> u16 {
    u16_at(p, OPQ + 2)
}
fn is_deleted(p: &[u8]) -> bool {
    flags(p) & BLOOM_DELETED != 0
}

/// `BloomInitPage`.
fn init_page(p: &mut [u8], fl: u16) {
    page::init(p, OPAQUE_SIZE);
    put16(p, OPQ + 2, fl);
    put16(p, OPQ + 6, PAGE_ID);
}

/// `BloomFillMetapage`.
fn fill_metapage(p: &mut [u8], o: &Opts) {
    init_page(p, BLOOM_META);
    p[page::HEADER_SIZE..OPQ].fill(0);
    p[page::HEADER_SIZE..page::HEADER_SIZE + 4].copy_from_slice(&MAGIC.to_le_bytes());
    p[META_OPTS..META_OPTS + 4].copy_from_slice(&(136u32 << 2).to_le_bytes());
    p[META_OPTS + 4..META_OPTS + 8].copy_from_slice(&(o.length as i32).to_le_bytes());
    for (i, b) in o.bits.iter().enumerate() {
        p[META_OPTS + 8 + 4 * i..META_OPTS + 12 + 4 * i].copy_from_slice(&b.to_le_bytes());
    }
    page::set_lower(p, (page::HEADER_SIZE + 8 + 136 + META_BLOCKS * 4) as u16);
}

/// `BloomInitMetapage` for `fork` (Main at build, Init for an unlogged
/// index).
pub fn init_metapage(c: &Cluster, ix: &BloomIndex, fork: Fork, o: &Opts) -> Result<()> {
    let mut pool = c.buffers.write();
    pool.extend(&c.smgr, ix.loc, fork, |p| fill_metapage(p, o))?;
    Ok(())
}

/// `initBloomState`: the options on the metapage.
pub fn read_opts(c: &Cluster, ix: &BloomIndex) -> Result<Opts> {
    let p = c.read_page(ix.loc, Fork::Main, META_BLKNO)?;
    opts_of(&p[..])
}

fn opts_of(p: &[u8]) -> Result<Opts> {
    if flags(p) & BLOOM_META == 0 || u32_at(p, page::HEADER_SIZE) != MAGIC {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "Relation is not a bloom index"
        ));
    }
    let mut o = Opts {
        length: u32_at(p, META_OPTS + 4) as usize,
        bits: [0; MAX_KEYS],
    };
    for (i, b) in o.bits.iter_mut().enumerate() {
        *b = u32_at(p, META_OPTS + 8 + 4 * i) as i32;
    }
    Ok(o)
}

// --- signatures (blutils.c signValue) ---

struct Rand(i32);
impl Rand {
    // matches contrib/bloom/blutils.c mySrand
    fn srand(&mut self, seed: u32) {
        self.0 = (seed as i32 % 0x7fff_fffe) + 1;
    }
    // matches contrib/bloom/blutils.c myRand
    fn rand(&mut self) -> i32 {
        let (hi, lo) = (self.0 / 127773, self.0 % 127773);
        let mut x = 16807 * lo - 2836 * hi;
        if x < 0 {
            x += 0x7fff_ffff;
        }
        self.0 = x;
        x - 1
    }
}

/// `signValue`: set the bits of column `attno` (0-based) whose hash
/// function gave `hash`.
pub fn sign_value(o: &Opts, sign: &mut [u16], hash: i32, attno: usize) {
    let mut r = Rand(0);
    r.srand(attno as u32);
    let first = r.rand();
    r.srand(hash as u32 ^ first as u32);
    for _ in 0..o.bits[attno] {
        let n = (r.rand() % (o.length * SIGNWORDBITS) as i32) as usize;
        sign[n / SIGNWORDBITS] |= 1 << (n % SIGNWORDBITS);
    }
}

fn form_tuple(o: &Opts, tid: Tid, sign: &[u16]) -> Vec<u8> {
    let mut t = Vec::with_capacity(o.tuple_size());
    t.extend_from_slice(&((tid.0 >> 16) as u16).to_le_bytes());
    t.extend_from_slice(&(tid.0 as u16).to_le_bytes());
    t.extend_from_slice(&tid.1.to_le_bytes());
    for w in sign {
        t.extend_from_slice(&w.to_le_bytes());
    }
    t
}

fn tuple_at(o: &Opts, n: u16) -> usize {
    page::HEADER_SIZE + o.tuple_size() * (n as usize - 1)
}

fn tuple_tid(p: &[u8], at: usize) -> Tid {
    (
        (u16_at(p, at) as u32) << 16 | u16_at(p, at + 2) as u32,
        u16_at(p, at + 4),
    )
}

/// `BloomPageGetFreeSpace`.
fn free_space(o: &Opts, p: &[u8]) -> usize {
    BLCKSZ - page::HEADER_SIZE - maxoff(p) as usize * o.tuple_size() - OPAQUE_SIZE
}

/// `BloomPageAddItem`.
fn add_item(o: &Opts, p: &mut [u8], t: &[u8]) -> bool {
    if free_space(o, p) < o.tuple_size() {
        return false;
    }
    let n = maxoff(p);
    let at = tuple_at(o, n + 1);
    p[at..at + t.len()].copy_from_slice(t);
    put16(p, OPQ, n + 1);
    page::set_lower(p, tuple_at(o, n + 2) as u16);
    true
}

// --- build, insert (blinsert.c) ---

// matches contrib/bloom/blinsert.c blbuild: the metapage, then the pages
// filled in order. Returns the number of tuples.
pub fn build(
    x: &Transaction,
    ix: &BloomIndex,
    o: &Opts,
    rows: impl Iterator<Item = (Tid, Vec<u16>)>,
) -> Result<u64> {
    let c = x.cluster();
    match c.fork_nblocks(ix.loc, Fork::Main)? {
        0 => init_metapage(c, ix, Fork::Main, o)?,
        // ponytail: an empty index (TRUNCATE, REINDEX) already has its
        // metapage, as stock's rebuild starts from nothing: rewrite it.
        1 => {
            let mut pool = c.buffers.write();
            fill_metapage(
                pool.page(&c.smgr, c.checksums(), ix.loc, Fork::Main, META_BLKNO)?,
                o,
            );
        }
        _ => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "index \"%s\" already contains data",
                ix.name.as_str()
            ));
        }
    }
    let mut cached = Box::new([0u8; BLCKSZ]);
    init_page(&mut cached[..], 0);
    let mut count = 0u64;
    let mut n = 0;
    let flush = |cached: &[u8; BLCKSZ]| -> Result<()> {
        let mut pool = c.buffers.write();
        new_buffer(&mut pool, c, ix, |p| p.copy_from_slice(&cached[..]))?;
        pool.log_touched()
    };
    for (tid, sign) in rows {
        let t = form_tuple(o, tid, &sign);
        if add_item(o, &mut cached[..], &t) {
            n += 1;
        } else {
            flush(&cached)?;
            init_page(&mut cached[..], 0);
            if !add_item(o, &mut cached[..], &t) {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not add new bloom tuple to empty page"
                ));
            }
            n = 1;
        }
        count += 1;
    }
    if n > 0 {
        flush(&cached)?;
    }
    Ok(count)
}

/// `BloomNewBuffer`: a recyclable page from the FSM, else a new one;
/// `fill` initializes it. Its block number.
fn new_buffer(
    pool: &mut crate::bufmgr::Pool,
    c: &Cluster,
    ix: &BloomIndex,
    fill: impl FnOnce(&mut [u8]),
) -> Result<u32> {
    while let Some(blk) = crate::freespace::get_page_with_free_space(pool, c, ix.loc, BLCKSZ / 2)? {
        // RecordUsedIndexPage
        crate::freespace::record(pool, c, ix.loc, blk, 0)?;
        let p = c.read_page(ix.loc, Fork::Main, blk)?;
        if page::is_new(&p[..]) || is_deleted(&p[..]) {
            fill(pool.page(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk)?);
            return Ok(blk);
        }
    }
    Ok(pool.extend(&c.smgr, ix.loc, Fork::Main, fill)?.0)
}

// matches contrib/bloom/blinsert.c blinsert
pub fn insert(x: &Transaction, ix: &BloomIndex, sign: &[u16], tid: Tid) -> Result<()> {
    let c = x.cluster();
    let mut pool = c.buffers.write();
    let o = opts_of(&c.read_page(ix.loc, Fork::Main, META_BLKNO)?[..])?;
    let t = form_tuple(&o, tid, sign);
    let (spc, loc) = (&c.smgr, ix.loc);
    let try_page = |pool: &mut crate::bufmgr::Pool, blk: u32| -> Result<bool> {
        let snap = c.read_page(loc, Fork::Main, blk)?;
        let fresh = page::is_new(&snap[..]) || is_deleted(&snap[..]);
        if !fresh && free_space(&o, &snap[..]) < o.tuple_size() {
            return Ok(false);
        }
        let p = pool.page(spc, c.checksums(), loc, Fork::Main, blk)?;
        if fresh {
            init_page(p, 0);
        }
        Ok(add_item(&o, p, &t))
    };
    let meta = c.read_page(loc, Fork::Main, META_BLKNO)?;
    let (mut n_start, n_end) = (
        u16_at(&meta[..], page::HEADER_SIZE + 4),
        u16_at(&meta[..], page::HEADER_SIZE + 6),
    );
    let notfull = |m: &[u8], i: u16| u32_at(m, META_NOTFULL + 4 * i as usize);
    // the first page in the not-full list, then (metapage locked) the rest
    while n_start < n_end {
        let blk = notfull(&meta[..], n_start);
        if try_page(&mut pool, blk)? {
            if n_start != u16_at(&meta[..], page::HEADER_SIZE + 4) {
                let m = pool.page(spc, c.checksums(), loc, Fork::Main, META_BLKNO)?;
                put16(m, page::HEADER_SIZE + 4, n_start);
            }
            return Ok(());
        }
        n_start += 1;
    }
    // no room anywhere: a new page, the only one in the list
    let blk = new_buffer(&mut pool, c, ix, |p| {
        init_page(p, 0);
        add_item(&o, p, &t);
    })?;
    let m = pool.page(spc, c.checksums(), loc, Fork::Main, META_BLKNO)?;
    put16(m, page::HEADER_SIZE + 4, 0);
    put16(m, page::HEADER_SIZE + 6, 1);
    m[META_NOTFULL..META_NOTFULL + 4].copy_from_slice(&blk.to_le_bytes());
    Ok(())
}

// --- scan (blscan.c blgetbitmap) ---

/// The heap TIDs whose signatures include all of `sign`'s bits.
pub fn scan(c: &Cluster, ix: &BloomIndex, sign: &[u16]) -> Result<Vec<Tid>> {
    let o = read_opts(c, ix)?;
    let _ring = crate::bufmgr::bulkread_ring();
    let mut out = Vec::new();
    for blk in HEAD_BLKNO..c.fork_nblocks(ix.loc, Fork::Main)? {
        let p = c.read_page(ix.loc, Fork::Main, blk)?;
        if page::is_new(&p[..]) || is_deleted(&p[..]) {
            continue;
        }
        for n in 1..=maxoff(&p[..]) {
            let at = tuple_at(&o, n);
            let all = (0..o.length).all(|i| {
                let w = u16_at(&p[..], at + TUPLE_HDR + 2 * i);
                w & sign[i] == sign[i]
            });
            if all {
                out.push(tuple_tid(&p[..], at));
            }
        }
    }
    Ok(out)
}

// --- vacuum (blvacuum.c) ---

/// `blbulkdelete`: tuples `dead` picks are removed; the not-full list is
/// rebuilt. Returns the number removed.
// matches contrib/bloom/blvacuum.c blbulkdelete
pub fn bulkdelete(
    x: &Transaction,
    ix: &BloomIndex,
    dead: &mut dyn FnMut(Tid) -> bool,
) -> Result<u64> {
    let c = x.cluster();
    let o = read_opts(c, ix)?;
    let mut pool = c.buffers.write();
    let mut removed = 0;
    let mut notfull: Vec<u32> = Vec::new();
    for blk in HEAD_BLKNO..pool.nblocks(&c.smgr, ix.loc, Fork::Main)? {
        let snap = c.read_page(ix.loc, Fork::Main, blk)?;
        if page::is_new(&snap[..]) || is_deleted(&snap[..]) {
            continue;
        }
        let max = maxoff(&snap[..]);
        let kept: Vec<u16> = (1..=max)
            .filter(|&n| !dead(tuple_tid(&snap[..], tuple_at(&o, n))))
            .collect();
        let left = kept.len();
        if left != 0
            && free_space(&o, &snap[..]) + (max as usize - left) * o.tuple_size() >= o.tuple_size()
            && notfull.len() < META_BLOCKS
        {
            notfull.push(blk);
        }
        if left == max as usize {
            continue;
        }
        removed += (max as usize - left) as u64;
        let p = pool.page(&c.smgr, c.checksums(), ix.loc, Fork::Main, blk)?;
        for (i, &n) in kept.iter().enumerate() {
            let (from, to) = (tuple_at(&o, n), tuple_at(&o, i as u16 + 1));
            if from != to {
                p.copy_within(from..from + o.tuple_size(), to);
            }
        }
        put16(p, OPQ, left as u16);
        if left == 0 {
            let f = flags(p) | BLOOM_DELETED;
            put16(p, OPQ + 2, f);
        }
        let lower = tuple_at(&o, left as u16 + 1) as u16;
        page::set_lower(p, lower);
    }
    let m = pool.page(&c.smgr, c.checksums(), ix.loc, Fork::Main, META_BLKNO)?;
    for (i, b) in notfull.iter().enumerate() {
        m[META_NOTFULL + 4 * i..META_NOTFULL + 4 * i + 4].copy_from_slice(&b.to_le_bytes());
    }
    put16(m, page::HEADER_SIZE + 4, 0);
    put16(m, page::HEADER_SIZE + 6, notfull.len() as u16);
    Ok(removed)
}

/// `blvacuumcleanup`: (pages, free pages, tuples); free pages go to the FSM.
// matches contrib/bloom/blvacuum.c blvacuumcleanup
pub fn vacuumcleanup(x: &Transaction, ix: &BloomIndex) -> Result<(u32, u32, u64)> {
    let c = x.cluster();
    let mut pool = c.buffers.write();
    let npages = pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    let (mut free, mut tuples) = (0, 0u64);
    for blk in HEAD_BLKNO..npages {
        let p = c.read_page(ix.loc, Fork::Main, blk)?;
        if page::is_new(&p[..]) || is_deleted(&p[..]) {
            crate::freespace::record(&mut pool, c, ix.loc, blk, BLCKSZ - 1)?;
            free += 1;
        } else {
            tuples += maxoff(&p[..]) as u64;
        }
    }
    crate::freespace::vacuum_range(&mut pool, c, ix.loc, 0, u32::MAX)?;
    Ok((npages, free, tuples))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metapage_layout_is_stocks() {
        assert_eq!(META_BLOCKS, 2004);
        let mut p = [0u8; BLCKSZ];
        fill_metapage(&mut p, &Opts::default_opts());
        let h = page::header(&p);
        assert_eq!((h.lower, h.upper, h.special), (8184, 8184, 8184));
        assert_eq!(opts_of(&p).unwrap(), Opts::default_opts());
    }

    #[test]
    fn signatures_set_at_most_the_column_bits() {
        let o = Opts::default_opts();
        let mut s = vec![0u16; o.length];
        sign_value(&o, &mut s, 12345, 0);
        let n: u32 = s.iter().map(|w| w.count_ones()).sum();
        assert!((1..=2).contains(&n));
    }
}
