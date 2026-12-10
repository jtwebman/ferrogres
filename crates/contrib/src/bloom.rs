//! contrib/bloom (bloom.h, blutils.c, blinsert.c, blscan.c, blvacuum.c,
//! blcost.c, blvalidate.c): an index access method of fixed-size
//! signature tuples (the heap TID and the signature words) on pages after
//! a metapage. The page layout and the generic WAL records are stock's.

use ext::indexam::{
    CostCx, Costs, Flags, GenericXLog, IndexAm, IndexRelation, IndexScan, IntOption, Procedure,
    ScanKey, Tid, VacuumStats,
};
use ext::storage::{
    BLCKSZ, Fork, PAGE_HEADER_SIZE, page_init, page_is_new, page_lower, set_page_lower,
};
use ext::{Cx, Datum, Function, Library, Oid, Registry, Result, error, report, sqlstate, typoid};

pub const LIBRARY: Library = Library {
    name: "bloom",
    register,
};

fn register(r: &mut Registry) {
    r.add("blhandler", Function::IndexAm(&Bloom));
}

const BLOOM_HASH_PROC: u16 = 1;
const BLOOM_OPTIONS_PROC: u16 = 2;
const BLOOM_NPROC: u16 = 2;
const BLOOM_NSTRATEGIES: u16 = 1;

const BLOOM_META: u16 = 1;
const BLOOM_DELETED: u16 = 2;
const BLOOM_PAGE_ID: u16 = 0xFF83;
const BLOOM_MAGICK_NUMBER: u32 = 0xDBAC_0DED;
const BLOOM_METAPAGE_BLKNO: u32 = 0;
const BLOOM_HEAD_BLKNO: u32 = 1;

/// `INDEX_MAX_KEYS`.
const MAX_KEYS: usize = 32;
const SIGNWORDBITS: usize = 16;
const DEFAULT_BLOOM_LENGTH: i32 = 5 * SIGNWORDBITS as i32;
const MAX_BLOOM_LENGTH: i32 = 256 * SIGNWORDBITS as i32;
const DEFAULT_BLOOM_BITS: i32 = 2;
const MAX_BLOOM_BITS: i32 = MAX_BLOOM_LENGTH - 1;

/// `BloomPageOpaqueData`: maxoff, flags, unused, bloom_page_id.
const OPAQUE_SIZE: usize = 8;
const OPQ: usize = BLCKSZ - OPAQUE_SIZE;
/// `BloomMetaPageData`: magickNumber, nStart, nEnd, opts, notFullPage.
const META: usize = PAGE_HEADER_SIZE;
const META_OPTS: usize = META + 8;
/// `sizeof(BloomOptions)`: vl_len_, bloomLength, bitSize[INDEX_MAX_KEYS].
const OPTS_SIZE: usize = 8 + 4 * MAX_KEYS;
const META_NOTFULL: usize = META_OPTS + OPTS_SIZE;
/// `BloomMetaBlockN`.
const META_BLOCK_N: usize = (BLCKSZ - META_NOTFULL - OPAQUE_SIZE) / 4;
/// `BLOOMTUPLEHDRSZ`: the heap TID.
const TUPLE_HDR: usize = 6;

fn u16_at(p: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([p[o], p[o + 1]])
}
fn u32_at(p: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(p[o..o + 4].try_into().unwrap())
}
fn put16(p: &mut [u8], o: usize, v: u16) {
    p[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(p: &mut [u8], o: usize, v: u32) {
    p[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn maxoff(p: &[u8]) -> u16 {
    u16_at(p, OPQ)
}
fn flags(p: &[u8]) -> u16 {
    u16_at(p, OPQ + 2)
}
fn is_deleted(p: &[u8]) -> bool {
    flags(p) & BLOOM_DELETED != 0
}
fn n_start(m: &[u8]) -> u16 {
    u16_at(m, META + 4)
}
fn n_end(m: &[u8]) -> u16 {
    u16_at(m, META + 6)
}
fn not_full(m: &[u8], i: u16) -> u32 {
    u32_at(m, META_NOTFULL + 4 * i as usize)
}

/// `BloomOptions`: the signature length in words, bits per column.
#[derive(Clone, Debug, PartialEq)]
struct Opts {
    length: usize,
    bits: [i32; MAX_KEYS],
}

impl Opts {
    /// `bloptions` of the index's reloptions (the server checked them):
    /// `length` in bits, rounded up to words, and `colN`.
    fn from_reloptions(opts: &[String]) -> Opts {
        let mut length = DEFAULT_BLOOM_LENGTH;
        let mut bits = [DEFAULT_BLOOM_BITS; MAX_KEYS];
        for (k, v) in opts.iter().filter_map(|o| o.split_once('=')) {
            let Ok(v) = v.parse::<i32>() else { continue };
            if k == "length" {
                length = v;
            } else if let Some(n) = k.strip_prefix("col").and_then(|n| n.parse::<usize>().ok())
                && (1..=MAX_KEYS).contains(&n)
            {
                bits[n - 1] = v;
            }
        }
        Opts {
            length: (length as usize).div_ceil(SIGNWORDBITS),
            bits,
        }
    }

    fn tuple_size(&self) -> usize {
        TUPLE_HDR + 2 * self.length
    }
}

/// `BloomInitPage`.
fn init_page(p: &mut [u8], fl: u16) {
    page_init(p, OPAQUE_SIZE);
    put16(p, OPQ + 2, fl);
    put16(p, OPQ + 6, BLOOM_PAGE_ID);
}

/// `BloomFillMetapage`.
fn fill_metapage(p: &mut [u8], o: &Opts) {
    init_page(p, BLOOM_META);
    put32(p, META, BLOOM_MAGICK_NUMBER);
    // SET_VARSIZE(opts, sizeof(BloomOptions))
    put32(p, META_OPTS, (OPTS_SIZE as u32) << 2);
    put32(p, META_OPTS + 4, o.length as u32);
    for (i, b) in o.bits.iter().enumerate() {
        put32(p, META_OPTS + 8 + 4 * i, *b as u32);
    }
    let lower = page_lower(p) + (META_NOTFULL - META + META_BLOCK_N * 4) as u16;
    set_page_lower(p, lower);
}

/// `BloomInitMetapage` in `fork`.
fn init_metapage(ix: &dyn IndexRelation, fork: Fork) -> Result<()> {
    let blk = ix.extend(fork)?;
    debug_assert_eq!(blk, BLOOM_METAPAGE_BLKNO);
    let mut x = GenericXLog::start();
    let p = x.register(ix, fork, blk, true)?;
    fill_metapage(&mut p[..], &Opts::from_reloptions(ix.reloptions()));
    x.finish(ix)?;
    ix.unlock(fork, blk)
}

/// The options on a metapage.
fn meta_opts(p: &[u8]) -> Result<Opts> {
    if flags(p) & BLOOM_META == 0 || u32_at(p, META) != BLOOM_MAGICK_NUMBER {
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

/// `BloomState`: the columns' hash functions and the metapage's options.
struct State {
    hashes: Vec<Procedure>,
    opts: Opts,
}

// matches contrib/bloom/blutils.c initBloomState
fn init_state(ix: &dyn IndexRelation) -> Result<State> {
    let ncols = ix.relation().index.map_or(0, |i| i.nkeyatts);
    let hashes = (1..=ncols)
        .map(|c| ix.support(c, BLOOM_HASH_PROC))
        .collect::<Result<_>>()?;
    let meta = ix.read(Fork::Main, BLOOM_METAPAGE_BLKNO)?;
    Ok(State {
        hashes,
        opts: meta_opts(&meta[..])?,
    })
}

// --- signatures (blutils.c) ---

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

impl State {
    /// `signValue`: set the bits of column `attno` (0-based) for `value`.
    fn sign_value(&self, sign: &mut [u16], value: &Datum, attno: usize) -> Result<()> {
        let hash = self.hashes[attno]
            .call(std::slice::from_ref(value))?
            .as_i32();
        let mut r = Rand(0);
        r.srand(attno as u32);
        let first = r.rand();
        r.srand(hash as u32 ^ first as u32);
        for _ in 0..self.opts.bits[attno] {
            let n = (r.rand() % (self.opts.length * SIGNWORDBITS) as i32) as usize;
            sign[n / SIGNWORDBITS] |= 1 << (n % SIGNWORDBITS);
        }
        Ok(())
    }

    /// `BloomFormTuple` (NULLs add no bits).
    fn form_tuple(&self, tid: Tid, values: &[Option<Datum>]) -> Result<Vec<u8>> {
        let mut sign = vec![0u16; self.opts.length];
        for (i, v) in values.iter().enumerate().take(self.hashes.len()) {
            if let Some(v) = v {
                self.sign_value(&mut sign, v, i)?;
            }
        }
        let mut t = Vec::with_capacity(self.opts.tuple_size());
        t.extend_from_slice(&((tid.0 >> 16) as u16).to_le_bytes());
        t.extend_from_slice(&(tid.0 as u16).to_le_bytes());
        t.extend_from_slice(&tid.1.to_le_bytes());
        for w in sign {
            t.extend_from_slice(&w.to_le_bytes());
        }
        Ok(t)
    }

    /// `BloomPageGetTuple`'s offset of tuple `n` (1-based).
    fn tuple_at(&self, n: u16) -> usize {
        PAGE_HEADER_SIZE + self.opts.tuple_size() * (n as usize - 1)
    }

    /// `BloomPageGetFreeSpace`.
    fn free_space(&self, p: &[u8]) -> usize {
        BLCKSZ - PAGE_HEADER_SIZE - maxoff(p) as usize * self.opts.tuple_size() - OPAQUE_SIZE
    }

    /// `BloomPageAddItem`.
    fn add_item(&self, p: &mut [u8], t: &[u8]) -> bool {
        if self.free_space(p) < self.opts.tuple_size() {
            return false;
        }
        let n = maxoff(p);
        let at = self.tuple_at(n + 1);
        p[at..at + t.len()].copy_from_slice(t);
        put16(p, OPQ, n + 1);
        set_page_lower(p, self.tuple_at(n + 2) as u16);
        true
    }
}

fn tuple_tid(p: &[u8], at: usize) -> Tid {
    (
        (u16_at(p, at) as u32) << 16 | u16_at(p, at + 2) as u32,
        u16_at(p, at + 4),
    )
}

/// `BloomNewBuffer`: a recyclable page from the free space map, else a
/// new one; locked.
fn new_buffer(ix: &dyn IndexRelation) -> Result<u32> {
    while let Some(blk) = ix.free_page()? {
        // ponytail: waits for the lock where stock's ConditionalLockBuffer
        // skips the page
        ix.lock(Fork::Main, blk)?;
        let p = ix.read(Fork::Main, blk)?;
        if page_is_new(&p[..]) || is_deleted(&p[..]) {
            return Ok(blk);
        }
        ix.unlock(Fork::Main, blk)?;
    }
    ix.extend(Fork::Main)
}

/// `blhandler`'s `IndexAmRoutine`.
struct Bloom;

impl IndexAm for Bloom {
    fn flags(&self) -> Flags {
        Flags {
            strategies: BLOOM_NSTRATEGIES,
            support: BLOOM_NPROC,
            optsprocnum: BLOOM_OPTIONS_PROC,
            canmulticol: true,
            optionalkey: true,
            ..Flags::default()
        }
    }

    // matches contrib/bloom/blutils.c _PG_init
    fn options(&self) -> Vec<IntOption> {
        let mut v = vec![IntOption {
            name: "length".into(),
            default: DEFAULT_BLOOM_LENGTH,
            min: 1,
            max: MAX_BLOOM_LENGTH,
        }];
        v.extend((1..=MAX_KEYS).map(|i| IntOption {
            name: format!("col{i}"),
            default: DEFAULT_BLOOM_BITS,
            min: 1,
            max: MAX_BLOOM_BITS,
        }));
        v
    }

    // matches contrib/bloom/blinsert.c blbuild
    fn build(
        &self,
        ix: &dyn IndexRelation,
        rows: &mut dyn Iterator<Item = (Tid, Vec<Option<Datum>>)>,
    ) -> Result<f64> {
        if ix.nblocks(Fork::Main)? != 0 {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "index \"%s\" already contains data",
                ix.relation().name.as_str()
            ));
        }
        init_metapage(ix, Fork::Main)?;
        let st = init_state(ix)?;
        let mut cached = vec![0u8; BLCKSZ];
        init_page(&mut cached, 0);
        let (mut count, mut indtuples) = (0u64, 0f64);
        // flushCachedPage
        let flush = |cached: &[u8]| -> Result<()> {
            let blk = new_buffer(ix)?;
            let mut x = GenericXLog::start();
            x.register(ix, Fork::Main, blk, true)?
                .copy_from_slice(cached);
            x.finish(ix)?;
            ix.unlock(Fork::Main, blk)
        };
        for (tid, values) in rows {
            let t = st.form_tuple(tid, &values)?;
            if st.add_item(&mut cached, &t) {
                count += 1;
            } else {
                flush(&cached)?;
                ix.check_interrupts()?;
                init_page(&mut cached, 0);
                if !st.add_item(&mut cached, &t) {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "could not add new bloom tuple to empty page"
                    ));
                }
                count = 1;
            }
            indtuples += 1.0;
        }
        if count > 0 {
            flush(&cached)?;
        }
        Ok(indtuples)
    }

    // matches contrib/bloom/blinsert.c blbuildempty
    fn build_empty(&self, ix: &dyn IndexRelation) -> Result<()> {
        init_metapage(ix, Fork::Init)
    }

    // matches contrib/bloom/blinsert.c blinsert
    fn insert(&self, ix: &dyn IndexRelation, values: &[Option<Datum>], tid: Tid) -> Result<()> {
        let st = init_state(ix)?;
        let t = st.form_tuple(tid, values)?;
        let (main, meta_blk) = (Fork::Main, BLOOM_METAPAGE_BLKNO);
        // the first page of the not-full list, without locking the metapage
        let meta = ix.read(main, meta_blk)?;
        let mut tried = None;
        if n_end(&meta[..]) > n_start(&meta[..]) {
            let blk = not_full(&meta[..], n_start(&meta[..]));
            tried = Some(blk);
            ix.lock(main, blk)?;
            let mut x = GenericXLog::start();
            let p = x.register(ix, main, blk, false)?;
            if page_is_new(&p[..]) || is_deleted(&p[..]) {
                init_page(&mut p[..], 0);
            }
            if st.add_item(&mut p[..], &t) {
                x.finish(ix)?;
                return ix.unlock(main, blk);
            }
            drop(x);
            ix.unlock(main, blk)?;
        }
        // the rest of the list, with the metapage locked: nStart moves
        ix.lock(main, meta_blk)?;
        let meta = ix.read(main, meta_blk)?;
        let mut start = n_start(&meta[..]);
        if start < n_end(&meta[..]) && tried == Some(not_full(&meta[..], start)) {
            start += 1;
        }
        let mut x = loop {
            let mut x = GenericXLog::start();
            let m = x.register(ix, main, meta_blk, false)?;
            if start >= n_end(&m[..]) {
                break x;
            }
            let blk = not_full(&m[..], start);
            ix.lock(main, blk)?;
            let p = x.register(ix, main, blk, false)?;
            if page_is_new(&p[..]) || is_deleted(&p[..]) {
                init_page(&mut p[..], 0);
            }
            if st.add_item(&mut p[..], &t) {
                put16(
                    &mut x.register(ix, main, meta_blk, false)?[..],
                    META + 4,
                    start,
                );
                x.finish(ix)?;
                ix.unlock(main, blk)?;
                return ix.unlock(main, meta_blk);
            }
            drop(x);
            ix.unlock(main, blk)?;
            start += 1;
        };
        // no room in the list: a new page, the only one in it
        let blk = new_buffer(ix)?;
        let p = x.register(ix, main, blk, true)?;
        init_page(&mut p[..], 0);
        if !st.add_item(&mut p[..], &t) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "could not add new bloom tuple to empty page"
            ));
        }
        let m = x.register(ix, main, meta_blk, false)?;
        put16(&mut m[..], META + 4, 0);
        put16(&mut m[..], META + 6, 1);
        put32(&mut m[..], META_NOTFULL, blk);
        x.finish(ix)?;
        ix.unlock(main, blk)?;
        ix.unlock(main, meta_blk)
    }

    // matches contrib/bloom/blvacuum.c blbulkdelete
    fn bulk_delete(
        &self,
        ix: &dyn IndexRelation,
        stats: Option<VacuumStats>,
        dead: &mut dyn FnMut(Tid) -> bool,
    ) -> Result<VacuumStats> {
        let mut stats = stats.unwrap_or_default();
        let st = init_state(ix)?;
        let size = st.opts.tuple_size();
        let mut notfull: Vec<u32> = Vec::new();
        let _ring = ix.bulk_read();
        for blk in BLOOM_HEAD_BLKNO..ix.nblocks(Fork::Main)? {
            ix.check_interrupts()?;
            ix.lock(Fork::Main, blk)?;
            let mut x = GenericXLog::start();
            let p = x.register(ix, Fork::Main, blk, false)?;
            if page_is_new(&p[..]) || is_deleted(&p[..]) {
                ix.unlock(Fork::Main, blk)?;
                continue;
            }
            let max = maxoff(&p[..]);
            let mut kept = 0u16;
            for n in 1..=max {
                let at = st.tuple_at(n);
                if dead(tuple_tid(&p[..], at)) {
                    stats.tuples_removed += 1.0;
                } else {
                    kept += 1;
                    let to = st.tuple_at(kept);
                    if to != at {
                        p.copy_within(at..at + size, to);
                    }
                }
            }
            put16(&mut p[..], OPQ, kept);
            if kept != 0 && st.free_space(&p[..]) >= size && notfull.len() < META_BLOCK_N {
                notfull.push(blk);
            }
            if kept != max {
                if kept == 0 {
                    let f = flags(&p[..]) | BLOOM_DELETED;
                    put16(&mut p[..], OPQ + 2, f);
                }
                set_page_lower(&mut p[..], st.tuple_at(kept + 1) as u16);
                x.finish(ix)?;
            }
            ix.unlock(Fork::Main, blk)?;
        }
        // the metapage's not-full list is what we found
        ix.lock(Fork::Main, BLOOM_METAPAGE_BLKNO)?;
        let mut x = GenericXLog::start();
        let m = x.register(ix, Fork::Main, BLOOM_METAPAGE_BLKNO, false)?;
        for (i, b) in notfull.iter().enumerate() {
            put32(&mut m[..], META_NOTFULL + 4 * i, *b);
        }
        put16(&mut m[..], META + 4, 0);
        put16(&mut m[..], META + 6, notfull.len() as u16);
        x.finish(ix)?;
        ix.unlock(Fork::Main, BLOOM_METAPAGE_BLKNO)?;
        Ok(stats)
    }

    // matches contrib/bloom/blvacuum.c blvacuumcleanup
    fn vacuum_cleanup(
        &self,
        ix: &dyn IndexRelation,
        stats: Option<VacuumStats>,
    ) -> Result<Option<VacuumStats>> {
        let mut stats = stats.unwrap_or_default();
        let npages = ix.nblocks(Fork::Main)?;
        stats.num_pages = npages;
        stats.pages_free = 0;
        stats.num_index_tuples = 0.0;
        let _ring = ix.bulk_read();
        for blk in BLOOM_HEAD_BLKNO..npages {
            ix.check_interrupts()?;
            let p = ix.read(Fork::Main, blk)?;
            if page_is_new(&p[..]) || is_deleted(&p[..]) {
                ix.record_free_page(blk)?;
                stats.pages_free += 1;
            } else {
                stats.num_index_tuples += maxoff(&p[..]) as f64;
            }
        }
        ix.vacuum_fsm()?;
        Ok(Some(stats))
    }

    // matches contrib/bloom/blcost.c blcostestimate: every index tuple is
    // visited
    fn cost_estimate(&self, cx: &dyn CostCx) -> Costs {
        cx.generic_cost_estimate(cx.index_tuples())
    }

    fn validate(&self, cx: &dyn Cx, opclass: Oid) -> Result<bool> {
        validate(cx, opclass)
    }

    // matches contrib/bloom/blscan.c blbeginscan
    fn begin_scan(&self, ix: &dyn IndexRelation, _nkeys: usize) -> Result<Box<dyn IndexScan>> {
        Ok(Box::new(Scan {
            st: init_state(ix)?,
            keys: Vec::new(),
            sign: None,
        }))
    }
}

/// `BloomScanOpaqueData`: the conditions and their signature.
struct Scan {
    st: State,
    keys: Vec<ScanKey>,
    sign: Option<Vec<u16>>,
}

impl IndexScan for Scan {
    // matches contrib/bloom/blscan.c blrescan
    fn rescan(&mut self, keys: &[ScanKey]) -> Result<()> {
        self.sign = None;
        self.keys = keys.to_vec();
        Ok(())
    }

    // matches contrib/bloom/blscan.c blgetbitmap
    fn get_bitmap(&mut self, ix: &dyn IndexRelation, out: &mut Vec<Tid>) -> Result<u64> {
        if self.sign.is_none() {
            let mut sign = vec![0u16; self.st.opts.length];
            for k in &self.keys {
                // bloom's operators are strict: nothing matches NULL
                let Some(v) = &k.arg else { return Ok(0) };
                self.st.sign_value(&mut sign, v, k.attno - 1)?;
            }
            self.sign = Some(sign);
        }
        let sign = self.sign.as_ref().unwrap();
        let mut ntids = 0;
        let _ring = ix.bulk_read();
        for blk in BLOOM_HEAD_BLKNO..ix.nblocks(Fork::Main)? {
            let p = ix.read(Fork::Main, blk)?;
            if !page_is_new(&p[..]) && !is_deleted(&p[..]) {
                for n in 1..=maxoff(&p[..]) {
                    let at = self.st.tuple_at(n);
                    let all = (sign.iter().enumerate())
                        .all(|(i, s)| u16_at(&p[..], at + TUPLE_HDR + 2 * i) & s == *s);
                    if all {
                        out.push(tuple_tid(&p[..], at));
                        ntids += 1;
                    }
                }
            }
            ix.check_interrupts()?;
        }
        Ok(ntids)
    }
}

// --- blvalidate.c ---

fn oid_param(o: Oid) -> ext::Param {
    (typoid::OID, Some(Datum::from_oid(o)))
}

fn text(d: &Option<Datum>) -> String {
    d.as_ref().map_or(String::new(), crate::inspect::s)
}

fn oid(d: &Option<Datum>) -> Oid {
    d.as_ref().map_or(0, |d| d.as_oid())
}

// matches src/backend/access/index/amvalidate.c check_amproc_signature
// (one argument)
fn amproc_signature_ok(
    cx: &dyn Cx,
    (rettype, retset, nargs, arg0): (Oid, bool, i16, Oid),
    restype: Oid,
    exact: bool,
    argtype: Oid,
) -> bool {
    let fits = |a, b| {
        if exact {
            a == b
        } else {
            cx.is_binary_coercible(a, b)
        }
    };
    fits(rettype, restype) && !retset && nargs == 1 && fits(argtype, arg0)
}

// matches contrib/bloom/blvalidate.c blvalidate
fn validate(cx: &dyn Cx, opclass: Oid) -> Result<bool> {
    let c = cx.query(
        "SELECT c.opcfamily, c.opcintype, \
         CASE WHEN c.opckeytype = 0 THEN c.opcintype ELSE c.opckeytype END, \
         c.opcname::text, f.opfname::text \
         FROM pg_catalog.pg_opclass c JOIN pg_catalog.pg_opfamily f ON f.oid = c.opcfamily \
         WHERE c.oid = $1",
        &[oid_param(opclass)],
        true,
        0,
    )?;
    let Some(c) = c.rows.first() else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for operator class %u", opclass
        ));
    };
    let (family, intype, keytype) = (oid(&c[0]), oid(&c[1]), oid(&c[2]));
    let (opcname, famname) = (text(&c[3]), text(&c[4]));
    let mut ok = true;
    let mut info = |m: ext::Error| {
        ok = false;
        cx.notice(m);
    };
    let procs = cx.query(
        "SELECT a.amproclefttype, a.amprocrighttype, a.amprocnum, \
         a.amproc::pg_catalog.regprocedure::text, p.prorettype, p.proretset, p.pronargs, \
         p.proargtypes[0] \
         FROM pg_catalog.pg_amproc a JOIN pg_catalog.pg_proc p ON p.oid = a.amproc \
         WHERE a.amprocfamily = $1 \
         ORDER BY a.amproclefttype, a.amprocrighttype, a.amprocnum",
        &[oid_param(family)],
        true,
        0,
    )?;
    let mut have = Vec::new();
    for r in &procs.rows {
        let (left, right) = (oid(&r[0]), oid(&r[1]));
        let num = r[2].as_ref().map_or(0, |d| d.as_i16()) as u16;
        let name = text(&r[3]);
        let sig = (
            oid(&r[4]),
            r[5].as_ref().is_some_and(|d| d.as_bool()),
            r[6].as_ref().map_or(0, |d| d.as_i16()),
            oid(&r[7]),
        );
        if left != right {
            info(report!(
                Info,
                sqlstate::INVALID_OBJECT_DEFINITION,
                "bloom opfamily %s contains support procedure %s with cross-type registration",
                famname.as_str(),
                name.as_str()
            ));
        }
        if left == intype && right == intype {
            have.push(num);
        }
        if left != intype {
            continue;
        }
        let sig_ok = match num {
            BLOOM_HASH_PROC => amproc_signature_ok(cx, sig, typoid::INT4, false, keytype),
            // check_amoptsproc_signature
            BLOOM_OPTIONS_PROC => amproc_signature_ok(cx, sig, VOID, true, INTERNAL),
            _ => {
                info(report!(
                    Info,
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "bloom opfamily %s contains function %s with invalid support number %d",
                    famname.as_str(),
                    name.as_str(),
                    num as i32
                ));
                continue;
            }
        };
        if !sig_ok {
            info(report!(
                Info,
                sqlstate::INVALID_OBJECT_DEFINITION,
                "bloom opfamily %s contains function %s with wrong signature for support number %d",
                famname.as_str(),
                name.as_str(),
                num as i32
            ));
        }
    }
    let ops = cx.query(
        "SELECT o.amopstrategy, o.amoppurpose::text, o.amopsortfamily, \
         o.amopopr::pg_catalog.regoperator::text, \
         r.oprresult = 'pg_catalog.bool'::pg_catalog.regtype AND r.oprkind = 'b' \
         AND r.oprleft = o.amoplefttype AND r.oprright = o.amoprighttype \
         FROM pg_catalog.pg_amop o JOIN pg_catalog.pg_operator r ON r.oid = o.amopopr \
         WHERE o.amopfamily = $1 \
         ORDER BY o.amoplefttype, o.amoprighttype, o.amopstrategy",
        &[oid_param(family)],
        true,
        0,
    )?;
    for r in &ops.rows {
        let strategy = r[0].as_ref().map_or(0, |d| d.as_i16());
        let name = text(&r[3]);
        if !(1..=BLOOM_NSTRATEGIES as i16).contains(&strategy) {
            info(report!(
                Info,
                sqlstate::INVALID_OBJECT_DEFINITION,
                "bloom opfamily %s contains operator %s with invalid strategy number %d",
                famname.as_str(),
                name.as_str(),
                strategy as i32
            ));
        }
        if text(&r[1]) != "s" || oid(&r[2]) != 0 {
            info(report!(
                Info,
                sqlstate::INVALID_OBJECT_DEFINITION,
                "bloom opfamily %s contains invalid ORDER BY specification for operator %s",
                famname.as_str(),
                name.as_str()
            ));
        }
        // check_amop_signature
        if !r[4].as_ref().is_some_and(|d| d.as_bool()) {
            info(report!(
                Info,
                sqlstate::INVALID_OBJECT_DEFINITION,
                "bloom opfamily %s contains operator %s with wrong signature",
                famname.as_str(),
                name.as_str()
            ));
        }
    }
    for i in 1..=BLOOM_NPROC {
        if have.contains(&i) || i == BLOOM_OPTIONS_PROC {
            continue;
        }
        info(report!(
            Info,
            sqlstate::INVALID_OBJECT_DEFINITION,
            "bloom opclass %s is missing support function %d",
            opcname.as_str(),
            i as i32
        ));
    }
    Ok(ok)
}

/// `VOIDOID`, `INTERNALOID`.
const VOID: Oid = 2278;
const INTERNAL: Oid = 2281;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metapage_layout_is_stocks() {
        assert_eq!(META_BLOCK_N, 2004);
        let mut p = vec![0u8; BLCKSZ];
        let o = Opts::from_reloptions(&[]);
        fill_metapage(&mut p, &o);
        assert_eq!(page_lower(&p), 8184);
        assert_eq!((u16_at(&p, 14), u16_at(&p, 16)), (8184, 8184));
        assert_eq!(meta_opts(&p).unwrap(), o);
        assert_eq!(o.length, 5);
        let o = Opts::from_reloptions(&["length=7".into(), "col1=4".into()]);
        assert_eq!((o.length, o.bits[0], o.bits[1]), (1, 4, 2));
    }
}
