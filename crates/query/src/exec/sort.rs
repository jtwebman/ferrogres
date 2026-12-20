//! Stock's in-memory tuplesort, so rows that tie on the sort keys come out
//! in the same order as stock 19.0: `qsort_tuple` (src/include/lib/
//! sort_template.h), the radix sort PG 19 uses for integer-like leading keys
//! (tuplesort.c `radix_sort_tuple`), the bounded heap for `ORDER BY ...
//! LIMIT` (`make_bounded_heap`/`sort_bounded_heap`) and the abbreviated keys
//! with their abort heuristics (varlena.c/bytea.c `*_abbrev_convert`/
//! `*_abbrev_abort`, lib/hyperloglog.c).
//!
//! Quicksort and the heap only look at the sign of each comparison, and an
//! abbreviated comparison always has the sign of the full one, so they use
//! the full comparator. The radix sort looks at the bits of `datum1`, so
//! those are stock's exactly: the value for int4/date (`ssup_datum_int32_cmp`)
//! and int8/timestamp/timestamptz (`ssup_datum_signed_cmp`), the abbreviated
//! key for text/varchar/bpchar (C collation) and bytea
//! (`ssup_datum_unsigned_cmp`). numeric's abbreviation has its own comparator
//! (never radix), so it can't change the order and isn't ported. uuid,
//! macaddr and inet/cidr abbreviate to `ssup_datum_unsigned_cmp` too.
//!
//! Past `work_mem` (stock's accounting: the `memtuples` array and each
//! tuple's MAXALIGNed size, [`mintuple_len`]) a Sort node's sort goes to
//! tapes as stock's does: each memory load is sorted as above and written
//! as a run, runs are merged in balanced passes of up to
//! `tuplesort_merge_order` tapes, and the last pass merges as rows are
//! read. The run boundaries follow stock's, so ties come out in its order
//! too (as far as [`mintuple_len`] gets the sizes right).
//!
//! With random access (`TUPLESORT_RANDOMACCESS`: a merge join's inner
//! Sort) the runs merge down to one sorted tape read at the end ("external
//! sort"), as stock's; readers only go forward (a merge join keeps its
//! own marked rows). ponytail: tapes are one temporary file each.

use super::compare;
use super::expr::Row;
use super::logtape::{LogSet, LogTape};
use super::spill::{self, Spill};
use crate::nodes::{Plan, SortKey};
use catalog::CatalogSnapshot;
use errors::Result;
use std::cmp::Ordering;
use std::mem::take;
use storage::BLCKSZ;
use storage::buffile::BufFile;
use types::{Datum, Support, SupportCx};

/// `QSORT_THRESHOLD`: below this, quicksort instead of radix sort.
const QSORT_THRESHOLD: usize = 40;

#[derive(Default)]
struct SortTuple {
    /// Leading key as an order-preserving unsigned word (ascending), for
    /// [`Lead::Int32`]/[`Lead::Signed`]/[`Lead::Abbrev`].
    datum1: u64,
    isnull1: bool,
    curbyte: u8,
    /// The input tape it was read from (`srctape`).
    src: usize,
    /// Stock's minimal tuple length of `row` ([`mintuple_len_ty`]), for a
    /// sort of rows (not datums): its memory and tape accounting, worked
    /// out once per tuple.
    mlen: u32,
    row: Row,
}

#[derive(Clone, Copy, PartialEq)]
enum Lead {
    /// Comparator isn't one of the `ssup_datum_*_cmp`: quicksort only.
    Full,
    Int32,
    Signed,
    /// Abbreviated (`ssup_datum_unsigned_cmp`) until aborted.
    Abbrev(Varlena),
}

#[derive(Clone, Copy, PartialEq)]
enum Varlena {
    Text,
    Bpchar,
    Bytea,
    /// Fixed-width types (uuid.c, mac.c, network.c `*_abbrev_convert`).
    Uuid,
    Mac,
    Inet,
}

fn lead_of(cmp_proc: u32) -> Lead {
    match cmp_proc {
        351 | 1092 => Lead::Int32,         // btint4cmp, date_cmp
        842 | 2045 | 1314 => Lead::Signed, // btint8cmp, timestamp_cmp, timestamptz_cmp
        // bttextcmp (our text compares under C only), bttext_pattern_cmp
        360 | 2166 => Lead::Abbrev(Varlena::Text),
        1078 | 2180 => Lead::Abbrev(Varlena::Bpchar), // bpcharcmp, btbpchar_pattern_cmp
        1954 => Lead::Abbrev(Varlena::Bytea),         // byteacmp
        2960 => Lead::Abbrev(Varlena::Uuid),          // uuid_cmp
        836 => Lead::Abbrev(Varlena::Mac),            // macaddr_cmp
        926 => Lead::Abbrev(Varlena::Inet),           // network_cmp
        _ => Lead::Full,
    }
}

/// `network_abbrev_convert`: `data` is the inet body (family, bits, address).
fn inet_abbrev(data: &[u8]) -> u64 {
    let ip = types::network::Inet::from_bytes(data);
    let v4 = ip.family == types::network::PGSQL_AF_INET;
    let bits = ip.bits as u32;
    let (mut res, ipaddr) = if v4 {
        (
            0u64,
            u32::from_be_bytes(ip.addr[..4].try_into().unwrap()) as u64,
        )
    } else {
        (
            1u64 << 63,
            u64::from_be_bytes(ip.addr[..8].try_into().unwrap()),
        )
    };
    let subnet_size = (if v4 { 32 } else { 128 } - bits) % 64;
    let (subnet_bitmask, network) = if bits == 0 {
        (u64::MAX, 0)
    } else if bits < 64 {
        let m = (1u64 << subnet_size) - 1;
        (m, ipaddr & !m)
    } else {
        (0, ipaddr)
    };
    if v4 {
        // 6 bits of netmask size, 25 bits of subnet
        let mut subnet = ipaddr & subnet_bitmask;
        if subnet_size > 25 {
            subnet >>= subnet_size - 25;
        }
        res |= (network << 31) | ((bits as u64) << 25) | subnet;
    } else {
        res |= network >> 1;
    }
    res
}

/// HyperLogLog (lib/hyperloglog.c): register width 10 for abbreviated
/// keys, 5 for hash aggregation's spill partitions.
pub(crate) struct Hll {
    regs: Vec<u8>,
    width: u32,
}

impl Hll {
    fn new() -> Hll {
        Hll::with_width(10)
    }

    /// `initHyperLogLog(state, bwidth)`.
    pub(crate) fn with_width(width: u32) -> Hll {
        Hll {
            regs: vec![0; 1 << width],
            width,
        }
    }

    pub(crate) fn add(&mut self, hash: u32) {
        let w = self.width;
        let index = (hash >> (32 - w)) as usize;
        // rho(hash << width, 32 - width)
        let x = hash << w;
        let b = (32 - w) as u8;
        let count = if x == 0 {
            b + 1
        } else {
            (x.leading_zeros() as u8 + 1).min(b + 1)
        };
        self.regs[index] = self.regs[index].max(count);
    }

    pub(crate) fn estimate(&self) -> f64 {
        let m = self.regs.len() as f64;
        let alpha = 0.7213 / (1.0 + 1.079 / m);
        let sum: f64 = self.regs.iter().map(|&r| 1.0 / 2f64.powi(r as i32)).sum();
        let mut result = alpha * m * m / sum;
        const POW_2_32: f64 = 4294967296.0;
        if result <= 2.5 * m {
            let zeros = self.regs.iter().filter(|&&r| r == 0).count();
            if zeros != 0 {
                result = m * (m / zeros as f64).ln();
            }
        } else if result > POW_2_32 / 30.0 {
            result = -POW_2_32 * (1.0 - result / POW_2_32).ln();
        }
        result
    }
}

/// `hash_bytes_uint32` (common/hashfn.c).
pub(crate) fn hash_uint32(k: u32) -> u32 {
    let mut a = 0x9e3779b9u32.wrapping_add(4).wrapping_add(3923095);
    let mut b = a;
    let mut c = a;
    a = a.wrapping_add(k);
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(14));
    a ^= c;
    a = a.wrapping_sub(c.rotate_left(11));
    b ^= a;
    b = b.wrapping_sub(a.rotate_left(25));
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(16));
    a ^= c;
    a = a.wrapping_sub(c.rotate_left(4));
    b ^= a;
    b = b.wrapping_sub(a.rotate_left(14));
    c ^= b;
    c = c.wrapping_sub(b.rotate_left(24));
    c
}

/// Abbreviation state (`VarStringSortSupport`/`ByteaSortSupport`).
struct Abbrev {
    abbr_card: Hll,
    full_card: Hll,
    prop_card: f64,
    /// uuid/inet: non-null values converted, and whether still counting.
    input_count: u64,
    estimating: bool,
}

impl Abbrev {
    /// `varstr_abbrev_convert` (C collation) / `bytea_abbrev_convert`.
    fn convert(&mut self, kind: Varlena, data: &[u8]) -> u64 {
        match kind {
            Varlena::Uuid => {
                let mut res = [0u8; 8];
                res.copy_from_slice(&data[..8]);
                self.input_count += 1;
                self.count_fixed(u64::from_le_bytes(res));
                return u64::from_be_bytes(res);
            }
            Varlena::Mac => {
                let mut res = [0u8; 8];
                res[..6].copy_from_slice(&data[..6]);
                return u64::from_be_bytes(res);
            }
            Varlena::Inet => {
                let res = inet_abbrev(data);
                self.input_count += 1;
                self.count_fixed(res);
                return res;
            }
            _ => {}
        }
        let mut len = data.len();
        if kind == Varlena::Bpchar {
            len = data[..len]
                .iter()
                .rposition(|&c| c != b' ')
                .map_or(0, |p| p + 1);
        }
        let mut res = [0u8; 8];
        let n = len.min(8);
        res[..n].copy_from_slice(&data[..n]);
        // PG_CACHE_LINE_SIZE
        let mut hash = types::hashfn::hash_bytes(&data[..len.min(128)]);
        if len > 128 {
            hash ^= hash_uint32(len as u32);
        }
        self.full_card.add(hash);
        let native = u64::from_le_bytes(res);
        self.abbr_card
            .add(hash_uint32(native as u32 ^ (native >> 32) as u32));
        u64::from_be_bytes(res)
    }

    fn count_fixed(&mut self, native: u64) {
        if self.estimating {
            self.abbr_card
                .add(hash_uint32(native as u32 ^ (native >> 32) as u32));
        }
    }

    /// `varstr_abbrev_abort` / `bytea_abbrev_abort` (same rules);
    /// `uuid_abbrev_abort` / `network_abbrev_abort`; macaddr never aborts.
    fn abort(&mut self, kind: Varlena, memtupcount: usize) -> bool {
        match kind {
            Varlena::Mac => return false,
            Varlena::Uuid | Varlena::Inet => {
                if memtupcount < 10000 || self.input_count < 10000 || !self.estimating {
                    return false;
                }
                let card = self.abbr_card.estimate();
                if card > 100000.0 {
                    self.estimating = false;
                    return false;
                }
                return card < self.input_count as f64 / 2000.0 + 0.5;
            }
            _ => {}
        }
        if memtupcount < 100 {
            return false;
        }
        let abbrev_distinct = self.abbr_card.estimate().max(1.0);
        let key_distinct = self.full_card.estimate().max(1.0);
        if abbrev_distinct > key_distinct * self.prop_card {
            if memtupcount > 10000 {
                self.prop_card *= 0.65;
            }
            return false;
        }
        true
    }
}

/// The comparator: `comparetup_heap`, reversed while the bounded heap is
/// built (`reversedirection` negates every key).
struct Cmp {
    keys: Vec<(SortKey, Support)>,
    /// Leading key's `datum1` is exact (int-like), so compare it directly.
    exact1: bool,
    reversed: bool,
}

impl Cmp {
    fn cmp(&self, scx: Option<&dyn SupportCx>, a: &SortTuple, b: &SortTuple) -> Result<Ordering> {
        let o = if self.exact1 && !a.isnull1 && !b.isnull1 {
            let k = &self.keys[0].0;
            let o = a.datum1.cmp(&b.datum1);
            let o = if k.reverse { o.reverse() } else { o };
            match o {
                Ordering::Equal => compare(scx, &self.keys[1..], &a.row, &b.row)?,
                o => o,
            }
        } else {
            compare(scx, &self.keys, &a.row, &b.row)?
        };
        Ok(if self.reversed { o.reverse() } else { o })
    }

    /// `qsort_tuple`: sort_template.h, comparisons by sign only.
    fn qsort(&self, scx: Option<&dyn SupportCx>, mut a: &mut [SortTuple]) -> Result<()> {
        loop {
            let n = a.len();
            if n < 7 {
                for pm in 1..n {
                    let mut pl = pm;
                    while pl > 0 && self.cmp(scx, &a[pl - 1], &a[pl])? == Ordering::Greater {
                        a.swap(pl, pl - 1);
                        pl -= 1;
                    }
                }
                return Ok(());
            }
            let mut presorted = true;
            for pm in 1..n {
                if self.cmp(scx, &a[pm - 1], &a[pm])? == Ordering::Greater {
                    presorted = false;
                    break;
                }
            }
            if presorted {
                return Ok(());
            }
            let mut pm = n / 2;
            if n > 7 {
                let mut pl = 0;
                let mut pn = n - 1;
                if n > 40 {
                    let d = n / 8;
                    pl = self.med3(scx, a, pl, pl + d, pl + 2 * d)?;
                    pm = self.med3(scx, a, pm - d, pm, pm + d)?;
                    pn = self.med3(scx, a, pn - 2 * d, pn - d, pn)?;
                }
                pm = self.med3(scx, a, pl, pm, pn)?;
            }
            a.swap(0, pm);
            let (mut pa, mut pb) = (1, 1);
            // pc/pd as one past, so they can't underflow
            let (mut pc, mut pd) = (n, n);
            loop {
                while pb < pc {
                    let r = self.cmp(scx, &a[pb], &a[0])?;
                    if r == Ordering::Greater {
                        break;
                    }
                    if r == Ordering::Equal {
                        a.swap(pa, pb);
                        pa += 1;
                    }
                    pb += 1;
                }
                while pb < pc {
                    let r = self.cmp(scx, &a[pc - 1], &a[0])?;
                    if r == Ordering::Less {
                        break;
                    }
                    if r == Ordering::Equal {
                        a.swap(pc - 1, pd - 1);
                        pd -= 1;
                    }
                    pc -= 1;
                }
                if pb >= pc {
                    break;
                }
                a.swap(pb, pc - 1);
                pb += 1;
                pc -= 1;
            }
            let d1 = pa.min(pb - pa);
            swapn(a, 0, pb - d1, d1);
            let d1 = (pd - pc).min(n - pd);
            swapn(a, pb, n - d1, d1);
            let d1 = pb - pa;
            let d2 = pd - pc;
            let rest = a;
            if d1 <= d2 {
                self.qsort(scx, &mut rest[..d1])?;
                a = &mut rest[n - d2..];
            } else {
                self.qsort(scx, &mut rest[n - d2..])?;
                a = &mut rest[..d1];
            }
        }
    }

    fn med3(
        &self,
        scx: Option<&dyn SupportCx>,
        v: &[SortTuple],
        a: usize,
        b: usize,
        c: usize,
    ) -> Result<usize> {
        use Ordering::{Greater, Less};
        Ok(if self.cmp(scx, &v[a], &v[b])? == Less {
            if self.cmp(scx, &v[b], &v[c])? == Less {
                b
            } else if self.cmp(scx, &v[a], &v[c])? == Less {
                c
            } else {
                a
            }
        } else if self.cmp(scx, &v[b], &v[c])? == Greater {
            b
        } else if self.cmp(scx, &v[a], &v[c])? == Less {
            a
        } else {
            c
        })
    }

    /// `tuplesort_heap_insert`.
    fn heap_insert(
        &self,
        scx: Option<&dyn SupportCx>,
        heap: &mut Vec<SortTuple>,
        t: SortTuple,
    ) -> Result<()> {
        let mut j = heap.len();
        heap.push(SortTuple::default());
        while j > 0 {
            let i = (j - 1) >> 1;
            if self.cmp(scx, &t, &heap[i])? != Ordering::Less {
                break;
            }
            heap[j] = take(&mut heap[i]);
            j = i;
        }
        heap[j] = t;
        Ok(())
    }

    /// `tuplesort_heap_delete_top`.
    fn heap_delete_top(
        &self,
        scx: Option<&dyn SupportCx>,
        heap: &mut Vec<SortTuple>,
    ) -> Result<()> {
        let last = heap.pop().unwrap();
        if !heap.is_empty() {
            self.heap_replace_top(scx, heap, last)?;
        }
        Ok(())
    }

    /// `tuplesort_heap_replace_top`: `heap[0]` is a hole.
    fn heap_replace_top(
        &self,
        scx: Option<&dyn SupportCx>,
        heap: &mut [SortTuple],
        t: SortTuple,
    ) -> Result<()> {
        let n = heap.len();
        let mut i = 0;
        loop {
            let mut j = 2 * i + 1;
            if j >= n {
                break;
            }
            if j + 1 < n && self.cmp(scx, &heap[j], &heap[j + 1])? == Ordering::Greater {
                j += 1;
            }
            if self.cmp(scx, &t, &heap[j])? != Ordering::Greater {
                break;
            }
            heap[i] = take(&mut heap[j]);
            i = j;
        }
        heap[i] = t;
        Ok(())
    }
}

fn swapn(a: &mut [SortTuple], x: usize, y: usize, n: usize) {
    for i in 0..n {
        a.swap(x + i, y + i);
    }
}

/// `INITIAL_MEMTUPSIZE`, `MINORDER`, `MAXORDER`, `TAPE_BUFFER_OVERHEAD`,
/// `MERGE_BUFFER_SIZE`, `sizeof(SortTuple)`.
const INITIAL_MEMTUPSIZE: usize = 1024;
const MINORDER: i64 = 6;
const MAXORDER: i64 = 500;
const TAPE_BUFFER_OVERHEAD: i64 = BLCKSZ as i64;
const MERGE_BUFFER_SIZE: i64 = BLCKSZ as i64 * 32;
const SORTTUPLE_SIZE: usize = 24;

pub(crate) fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

/// `GetMemoryChunkSpace` of an `n`-byte palloc in an AllocSet: a power
/// of two up to `ALLOC_CHUNK_LIMIT`, its own block past it, plus the
/// chunk header.
pub(crate) fn chunk_space(n: usize) -> i64 {
    (if n > 8192 {
        maxalign(n)
    } else {
        n.max(8).next_power_of_two()
    }) as i64
        + 8
}

/// A column's storage properties (`typlen`, `typalign`), as
/// `heap_compute_data_size` reads them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColTy {
    pub len: i16,
    pub align: u8,
}

/// The columns of a node's rows; a missing or `None` entry means the
/// type is unknown (the datum's own shape is guessed).
pub(crate) type RowTy = std::sync::Arc<[Option<ColTy>]>;

impl ColTy {
    pub(crate) fn of(len: i16, align: u8) -> ColTy {
        ColTy { len, align }
    }
    fn align(self) -> usize {
        match self.align {
            b'c' => 1,
            b's' => 2,
            b'd' => 8,
            _ => 4,
        }
    }
}

/// A type's storage properties.
pub(crate) fn type_ty(cat: &CatalogSnapshot, typ: storage::Oid) -> Option<ColTy> {
    cat.typ(typ).map(|t| ColTy::of(t.typlen, t.typalign))
}

/// The relation whose scan (below pass-through nodes) produces range
/// table entry `rti`'s columns.
fn scan_rel(plan: &Plan, rti: usize) -> Option<storage::Oid> {
    match plan {
        Plan::SeqScan {
            scanrelid, relid, ..
        }
        | Plan::IndexScan {
            scanrelid, relid, ..
        }
        | Plan::BitmapHeapScan {
            scanrelid, relid, ..
        }
        | Plan::TidScan {
            scanrelid, relid, ..
        } => (*scanrelid == rti).then_some(*relid),
        Plan::NestLoop { outer, inner, .. }
        | Plan::HashJoin { outer, inner, .. }
        | Plan::MergeJoin { outer, inner, .. } => {
            scan_rel(outer, rti).or_else(|| scan_rel(inner, rti))
        }
        Plan::Hash { child, .. }
        | Plan::Gather { child, .. }
        | Plan::Material { child, .. }
        | Plan::Memoize { child, .. }
        | Plan::Sort { child, .. }
        | Plan::Unique { child, .. }
        | Plan::LockRows { child, .. } => scan_rel(child, rti),
        _ => None,
    }
}

/// The storage properties of each output column of `plan` that is a
/// base table column (the rest: unknown).
pub(crate) fn plan_types(cat: &CatalogSnapshot, plan: &Plan) -> Vec<Option<ColTy>> {
    if let Plan::Result { tlist, .. } | Plan::Project { tlist, .. } = plan {
        return tlist.iter().map(|e| type_ty(cat, e.typ())).collect();
    }
    plan.layout()
        .into_iter()
        .map(|(rti, attno)| {
            let a = cat.attribute(scan_rel(plan, rti)?, attno)?;
            Some(ColTy::of(a.attlen, a.attalign))
        })
        .collect()
}

/// The columns of a Sort's rows: its child's, then the computed `exprs`.
pub(crate) fn sort_types(
    cat: &CatalogSnapshot,
    child: &Plan,
    exprs: &[crate::nodes::Expr],
) -> RowTy {
    let mut t = plan_types(cat, child);
    t.extend(exprs.iter().map(|e| type_ty(cat, e.typ())));
    t.into()
}

/// The bytes of `row`'s minimal tuple (`t_len`), as near as we can tell
/// without its column types.
pub(crate) fn mintuple_len(row: &[Option<Datum>]) -> usize {
    mintuple_len_ty(row, &[])
}

/// The bytes of `row`'s minimal tuple of columns `tys`
/// (`heap_compute_data_size` plus the minimal tuple header).
/// ponytail: a column with an unknown type counts as its datum looks: a
/// by-value one 4 bytes if its word fits in 32 bits and 8 if not,
/// by-reference values as varlenas (short header up to 126 bytes), a
/// TOAST pointer 18 bytes.
// matches src/backend/access/common/heaptuple.c heap_compute_data_size
pub(crate) fn mintuple_len_ty(row: &[Option<Datum>], tys: &[Option<ColTy>]) -> usize {
    let nulls = row.iter().any(|d| d.is_none());
    let hoff = maxalign(23 + if nulls { row.len().div_ceil(8) } else { 0 });
    // MINIMAL_TUPLE_OFFSET
    hoff - 8
        + row.iter().enumerate().fold(0, |off, (i, d)| match d {
            Some(d) => datum_end(off, d, tys.get(i).copied().flatten()),
            None => off,
        })
}

/// Where `d` ends when stored at offset `off` of a tuple's data.
pub(crate) fn datum_end(off: usize, d: &Datum, ty: Option<ColTy>) -> usize {
    match (d, ty) {
        (_, Some(t)) if t.len > 0 => off.next_multiple_of(t.align()) + t.len as usize,
        (_, Some(t)) if t.len == -2 => off + d.as_bytes().len() + 1,
        (Datum::ByVal(v), _) => {
            let n = if v >> 32 == 0 { 4 } else { 8 };
            off.next_multiple_of(n) + n
        }
        (Datum::Toasted(t), _) if t.chunk_id.is_some() => off + 18,
        (Datum::Toasted(t), ty) => {
            off.next_multiple_of(ty.map_or(4, ColTy::align)) + t.size as usize
        }
        (b, _) if b.as_bytes().len() <= 126 => off + 1 + b.as_bytes().len(),
        (b, ty) => off.next_multiple_of(ty.map_or(4, ColTy::align)) + 4 + b.as_bytes().len(),
    }
}

/// Bytes stock's `writetup_heap` / `writetup_datum` put on a tape for
/// `row`: a length word, the tuple without its header padding (10 bytes
/// of `MinimalTupleData`), and a second length word for random access.
fn disk_len(datum_sort: bool, random: bool, tys: &[Option<ColTy>], t: &SortTuple) -> usize {
    let body = if datum_sort {
        match t.row.first() {
            Some(Some(Datum::ByVal(_))) => 8,
            Some(Some(d)) => datum_end(0, d, tys.first().copied().flatten()),
            _ => 0,
        }
    } else {
        t.mlen as usize - 10
    };
    4 + body + if random { 4 } else { 0 }
}

/// Where a finished sort's rows come from.
enum Out {
    /// Not sorted yet.
    Pending,
    /// `TSS_SORTEDINMEM`.
    Mem(std::vec::IntoIter<SortTuple>),
    /// `TSS_FINALMERGE`: a heap of each input tape's next tuple.
    Merge(Vec<SortTuple>),
    /// `TSS_SORTEDONTAPE`: one run on the only input tape.
    Tape,
}

/// The tapes of an external sort (logtape.c's `LogicalTape`s, one
/// temporary file each).
struct Tapes {
    spill: Spill,
    max_tapes: usize,
    outputs: Vec<BufFile>,
    n_output_runs: usize,
    inputs: Vec<BufFile>,
    n_input_runs: usize,
    current_run: usize,
    dest: usize,
    /// Stock's block bookkeeping for the same tapes (`LogicalTapeSetBlocks`).
    set: LogSet,
    sout: Vec<LogTape>,
    sin: Vec<LogTape>,
}

impl Tapes {
    /// `selectnewtape`: a new tape up to `max_tapes`, then round robin.
    fn select_new_tape(&mut self) -> Result<()> {
        if self.outputs.len() < self.max_tapes {
            self.outputs.push(self.spill.tape_file()?);
            self.sout.push(LogTape::default());
            self.dest = self.outputs.len() - 1;
        } else {
            self.dest = self.n_output_runs % self.outputs.len();
        }
        self.n_output_runs += 1;
        Ok(())
    }
}

impl Tapes {
    /// Stock's read of the next tuple (or the run end) from input `i`.
    fn sim_read(
        &mut self,
        i: usize,
        t: Option<&SortTuple>,
        ds: bool,
        ra: bool,
        tys: &[Option<ColTy>],
    ) {
        let n = t.map_or(4, |t| disk_len(ds, ra, tys, t));
        self.sin[i].read(&mut self.set, n);
    }
}

/// A tuple for `row`, `datum1` set for an int-like leading key; `tys`:
/// the row's columns in a sort of rows (`None`: of datums).
fn make_tuple(cmp: &Cmp, lead: Lead, tys: Option<&[Option<ColTy>]>, row: Row) -> SortTuple {
    let mut t = SortTuple {
        mlen: tys.map_or(0, |tys| mintuple_len_ty(&row, tys) as u32),
        row,
        ..SortTuple::default()
    };
    if let Some((k, _)) = cmp.keys.first() {
        match &t.row[k.col] {
            None => t.isnull1 = true,
            Some(d) => match lead {
                Lead::Int32 => t.datum1 = (d.as_i32() as u32 ^ 0x8000_0000) as u64,
                Lead::Signed => t.datum1 = d.as_i64() as u64 ^ (1 << 63),
                _ => {}
            },
        }
    }
    t
}

/// The next tuple of the run on input tape `i` (`mergereadnext`), `None`
/// at the run's end.
fn read_tape(
    cmp: &Cmp,
    lead: Lead,
    tys: Option<&[Option<ColTy>]>,
    f: &mut BufFile,
    i: usize,
) -> Result<Option<SortTuple>> {
    Ok(spill::read_row::<0>(f)?.map(|(_, row)| SortTuple {
        src: i,
        ..make_tuple(cmp, lead, tys, row)
    }))
}

/// A sort in progress (`Tuplesortstate`): in memory while the rows fit
/// in `work_mem` (stock's accounting of them: `USEMEM`/`LACKMEM`), else
/// sorted runs on tapes merged at the end, as `tuplesort_puttuple_common`
/// / `dumptuples` / `mergeruns` do.
pub struct Tuplesort {
    cmp: Cmp,
    lead: Lead,
    abbrev: Option<Abbrev>,
    abbrev_next: usize,
    bound: Option<usize>,
    allow_bounded: bool,
    /// `TSS_BOUNDED`: `tuples` is a heap of the `bound` smallest.
    heap: bool,
    /// The last sort used the bounded heap (top-N heapsort).
    pub(crate) top_n: bool,
    tuples: Vec<SortTuple>,
    /// `allowedMem`, `availMem`, `memtupsize`, `growmemtuples`, `tupleMem`.
    allowed: i64,
    avail: i64,
    memtupsize: usize,
    grow: bool,
    tuple_mem: i64,
    /// `tuplesort_begin_datum`: one column, sorted on.
    datum_sort: bool,
    /// Where runs go past `work_mem` (`None`: never spill).
    spill: Option<Spill>,
    tapes: Option<Tapes>,
    out: Out,
    /// `tuplesort_updatemax`: the most memory used (bytes).
    max_mem: i64,
    /// `TUPLESORT_RANDOMACCESS`.
    pub(crate) random_access: bool,
    /// A datum sort of a by-value type (`!base.tuples`).
    byval_datum: bool,
    /// The rows' column types, for their stored sizes (may be empty).
    tys: RowTy,
}

impl Tuplesort {
    /// Say what types the rows' columns are (`tupDesc`).
    pub(crate) fn set_types(&mut self, tys: RowTy) {
        self.tys = tys;
    }

    /// An in-memory sort, whatever the size.
    pub(crate) fn new(keys: &[(SortKey, Support)]) -> Tuplesort {
        Tuplesort::with_mem(keys, i64::MAX / 4, None, false)
    }

    /// `tuplesort_begin_heap` / `tuplesort_begin_datum` with `work_mem`
    /// of `allowed` bytes, spilling to `spill`.
    pub(crate) fn with_mem(
        keys: &[(SortKey, Support)],
        allowed: i64,
        spill: Option<Spill>,
        datum_sort: bool,
    ) -> Tuplesort {
        let lead = keys.first().map_or(Lead::Full, |k| lead_of(k.0.cmp_proc));
        let memtupsize = INITIAL_MEMTUPSIZE;
        Tuplesort {
            cmp: Cmp {
                keys: keys.to_vec(),
                exact1: matches!(lead, Lead::Int32 | Lead::Signed),
                reversed: false,
            },
            lead,
            abbrev: matches!(lead, Lead::Abbrev(_)).then(|| Abbrev {
                abbr_card: Hll::new(),
                full_card: Hll::new(),
                prop_card: 0.20,
                input_count: 0,
                estimating: true,
            }),
            abbrev_next: 10,
            bound: None,
            allow_bounded: false,
            heap: false,
            top_n: false,
            tuples: Vec::new(),
            allowed,
            avail: allowed - chunk_space(memtupsize * SORTTUPLE_SIZE),
            memtupsize,
            grow: true,
            tuple_mem: 0,
            datum_sort,
            spill,
            tapes: None,
            out: Out::Pending,
            max_mem: 0,
            random_access: false,
            byval_datum: false,
            tys: RowTy::from(Vec::new()),
        }
    }

    /// `TUPLESORT_ALLOWBOUNDED`: tuples live in an AllocSet even if no bound is set.
    pub(crate) fn allow_bounded(&mut self) {
        self.allow_bounded = true;
    }

    /// `tuplesort_set_bound` (before any row): keep only the first `n`;
    /// `None` or negative = all.
    pub(crate) fn set_bound(&mut self, n: Option<i64>) {
        self.bound = match n {
            Some(n) if (1..=(i32::MAX / 2) as i64).contains(&n) => Some(n as usize),
            _ => None,
        };
        if self.bound.is_some() && self.abbrev.take().is_some() {
            // bounded sorts don't abbreviate
            self.lead = Lead::Full;
        }
    }

    fn lackmem(&self) -> bool {
        self.avail < 0
    }

    /// The memory stock charges for a tuple of `row` (`tuplen`): a bump
    /// context's MAXALIGNed size, an AllocSet chunk for bounded sorts.
    fn tuplen(&self, t: &SortTuple) -> i64 {
        let n = if self.datum_sort {
            match t.row.first() {
                Some(Some(Datum::ByVal(_))) | Some(None) | None => return 0,
                Some(Some(d)) => datum_end(0, d, self.tys.first().copied().flatten()),
            }
        } else {
            t.mlen as usize
        };
        if !self.allow_bounded && self.bound.is_none() {
            maxalign(n) as i64
        } else {
            chunk_space(n)
        }
    }

    /// `tuplesort_puttupleslot`.
    // matches src/backend/utils/sort/tuplesort.c tuplesort_puttuple_common
    pub(crate) fn put(&mut self, scx: Option<&dyn SupportCx>, row: Row) -> Result<()> {
        if self.datum_sort && matches!(row.first(), Some(Some(Datum::ByVal(_)))) {
            self.byval_datum = true;
        }
        let mut t = make_tuple(
            &self.cmp,
            self.lead,
            (!self.datum_sort).then_some(&self.tys[..]),
            row,
        );
        let tuplen = self.tuplen(&t);
        self.avail -= tuplen;
        self.tuple_mem += tuplen;
        if let (Lead::Abbrev(kind), false) = (self.lead, t.isnull1) {
            // consider_abort_common, only while all rows are in memory
            let n = self.tuples.len();
            let abort = self.tapes.is_none() && !self.heap && n >= self.abbrev_next && {
                self.abbrev_next *= 2;
                self.abbrev.as_mut().unwrap().abort(kind, n)
            };
            if abort {
                self.lead = Lead::Full;
                self.abbrev = None;
            } else {
                let d = t.row[self.cmp.keys[0].0.col].as_ref().unwrap();
                t.datum1 = self.abbrev.as_mut().unwrap().convert(kind, d.as_bytes());
            }
        }
        if self.tapes.is_some() {
            // TSS_BUILDRUNS
            self.tuples.push(t);
            return self.dump_tuples(scx, false);
        }
        if self.heap {
            // TSS_BOUNDED
            if self.cmp.cmp(scx, &t, &self.tuples[0])? != Ordering::Greater {
                // not among the `bound` smallest
                self.avail += tuplen;
            } else {
                self.avail += self.tuplen(&self.tuples[0]);
                self.cmp.heap_replace_top(scx, &mut self.tuples, t)?;
            }
            return Ok(());
        }
        // TSS_INITIAL
        if self.tuples.len() + 1 >= self.memtupsize {
            self.grow_memtuples();
        }
        self.tuples.push(t);
        let n = self.tuples.len();
        if let Some(b) = self.bound
            && (n > b * 2 || (n > b && self.lackmem()))
        {
            return self.make_bounded_heap(scx);
        }
        if n < self.memtupsize && !self.lackmem() {
            return Ok(());
        }
        let Some(spill) = self.spill.take() else {
            // nowhere to spill: stay in memory
            self.memtupsize = usize::MAX;
            return Ok(());
        };
        // inittapes / inittapestate
        let max_tapes = (self.allowed / (2 * TAPE_BUFFER_OVERHEAD + MERGE_BUFFER_SIZE))
            .clamp(MINORDER, MAXORDER) as usize;
        let tape_space = max_tapes as i64 * TAPE_BUFFER_OVERHEAD;
        if tape_space + chunk_space(self.memtupsize * SORTTUPLE_SIZE) < self.allowed {
            self.avail -= tape_space;
        }
        let set = LogSet::counted(spill.space());
        let mut tapes = Tapes {
            spill,
            max_tapes,
            outputs: Vec::new(),
            n_output_runs: 0,
            inputs: Vec::new(),
            n_input_runs: 0,
            current_run: 0,
            dest: 0,
            set,
            sout: Vec::new(),
            sin: Vec::new(),
        };
        tapes.select_new_tape()?;
        self.tapes = Some(tapes);
        self.dump_tuples(scx, false)
    }

    /// `grow_memtuples`: double the array while it's under half the
    /// memory, then one last step sized from the tuples so far.
    fn grow_memtuples(&mut self) {
        if !self.grow {
            return;
        }
        let used = self.allowed - self.avail;
        let size = self.memtupsize;
        let new = if used <= self.avail {
            size * 2
        } else {
            self.grow = false;
            (size as f64 * (self.allowed as f64 / used as f64)) as usize
        };
        if new <= size || self.avail < ((new - size) * SORTTUPLE_SIZE) as i64 {
            self.grow = false;
            return;
        }
        self.avail += chunk_space(size * SORTTUPLE_SIZE);
        self.memtupsize = new;
        self.avail -= chunk_space(new * SORTTUPLE_SIZE);
    }

    /// `dumptuples`: past memory (or at the end, `all`), sort the rows
    /// held and write them to the current tape as one run.
    fn dump_tuples(&mut self, scx: Option<&dyn SupportCx>, all: bool) -> Result<()> {
        if self.tuples.len() < self.memtupsize && !self.lackmem() && !all {
            return Ok(());
        }
        let tapes = self.tapes.as_mut().unwrap();
        if self.tuples.is_empty() && tapes.current_run > 0 {
            return Ok(());
        }
        if tapes.current_run > 0 {
            tapes.select_new_tape()?;
        }
        tapes.current_run += 1;
        let mut v = take(&mut self.tuples);
        self.sort_memtuples(scx, &mut v)?;
        let tapes = self.tapes.as_mut().unwrap();
        let f = &mut tapes.outputs[tapes.dest];
        let lt = &mut tapes.sout[tapes.dest];
        for t in &v {
            spill::write_row(f, &[], &t.row)?;
            lt.write(
                &mut tapes.set,
                disk_len(self.datum_sort, self.random_access, &self.tys, t),
            );
        }
        spill::write_run_end(f)?;
        lt.write(&mut tapes.set, 4);
        v.clear();
        self.tuples = v;
        self.avail += self.tuple_mem;
        self.tuple_mem = 0;
        Ok(())
    }

    fn make_bounded_heap(&mut self, scx: Option<&dyn SupportCx>) -> Result<()> {
        let bound = self.bound.unwrap();
        self.cmp.reversed = true;
        let all = take(&mut self.tuples);
        let mut heap = Vec::with_capacity(bound);
        for t in all {
            if heap.len() < bound {
                self.cmp.heap_insert(scx, &mut heap, t)?;
            } else if self.cmp.cmp(scx, &t, &heap[0])? == Ordering::Greater {
                // stock leaks the replaced top here: no FREEMEM
                // matches tuplesort.c make_bounded_heap
                self.cmp.heap_replace_top(scx, &mut heap, t)?;
            } else {
                self.avail += self.tuplen(&t);
            }
        }
        self.tuples = heap;
        self.heap = true;
        Ok(())
    }

    /// `tuplesort_sort_memtuples`.
    fn sort_memtuples(&self, scx: Option<&dyn SupportCx>, v: &mut [SortTuple]) -> Result<()> {
        if v.len() > 1 {
            if v.len() >= QSORT_THRESHOLD && self.lead != Lead::Full {
                self.radix_sort_tuple(scx, v)?;
            } else {
                self.cmp.qsort(scx, v)?;
            }
        }
        Ok(())
    }

    /// `tuplesort_performsort`.
    pub(crate) fn perform(&mut self, scx: Option<&dyn SupportCx>) -> Result<()> {
        self.max_mem = self.max_mem.max(self.allowed - self.avail);
        if self.tapes.is_some() {
            self.dump_tuples(scx, true)?;
            return self.merge_runs(scx);
        }
        let mut v = take(&mut self.tuples);
        self.top_n = self.heap;
        if self.heap {
            // sort_bounded_heap
            let mut n = v.len();
            while n > 1 {
                let top = take(&mut v[0]);
                n -= 1;
                let last = take(&mut v[n]);
                self.cmp.heap_replace_top(scx, &mut v[..n], last)?;
                v[n] = top;
            }
            self.cmp.reversed = false;
            self.heap = false;
        } else {
            self.sort_memtuples(scx, &mut v)?;
        }
        self.out = Out::Mem(v.into_iter());
        Ok(())
    }

    /// `mergeruns`: balanced merge passes of up to `max_tapes` runs, until
    /// each input tape holds one run; those merge as rows are read.
    // matches src/backend/utils/sort/tuplesort.c mergeruns, mergeonerun,
    // beginmerge, tuplesort_heap_delete_top
    fn merge_runs(&mut self, scx: Option<&dyn SupportCx>) -> Result<()> {
        // the tapes hold no abbreviated keys
        if matches!(self.lead, Lead::Abbrev(_)) {
            self.lead = Lead::Full;
            self.abbrev = None;
        }
        let mut tapes = self.tapes.take().unwrap();
        // tape_buffer_mem: what is left once the heap and slab are paid
        let tape_buffer_mem = self.avail + chunk_space(self.memtupsize * SORTTUPLE_SIZE)
            - chunk_space(tapes.outputs.len() * SORTTUPLE_SIZE)
            - if self.byval_datum {
                0
            } else {
                (tapes.outputs.len() as i64 + 1) * 1024
            };
        loop {
            if tapes.n_input_runs == 0 {
                tapes.inputs = take(&mut tapes.outputs);
                tapes.sin = take(&mut tapes.sout);
                tapes.n_input_runs = tapes.n_output_runs;
                tapes.n_output_runs = 0;
                for f in &mut tapes.inputs {
                    f.rewind()?;
                }
                // merge_read_buffer_size
                let (nin, nruns) = (tapes.inputs.len() as i64, tapes.n_input_runs as i64);
                let nout = ((nruns + nin - 1) / nin).min(tapes.max_tapes as i64);
                let bufsz = ((tape_buffer_mem - TAPE_BUFFER_OVERHEAD * nout) / nin).max(0);
                let set = &mut tapes.set;
                for t in &mut tapes.sin {
                    t.rewind_for_read(set, bufsz as usize);
                }
                if tapes.n_input_runs <= tapes.inputs.len() && !self.random_access {
                    tapes.set.forget_free_space();
                    let heap = self.begin_merge(scx, &mut tapes)?;
                    self.out = Out::Merge(heap);
                    self.tapes = Some(tapes);
                    return Ok(());
                }
            }
            tapes.select_new_tape()?;
            let mut heap = self.begin_merge(scx, &mut tapes)?;
            let (ds, ra, tys) = (self.datum_sort, self.random_access, self.tys.clone());
            while !heap.is_empty() {
                let i = heap[0].src;
                spill::write_row(&mut tapes.outputs[tapes.dest], &[], &heap[0].row)?;
                let n = disk_len(ds, ra, &tys, &heap[0]);
                tapes.sout[tapes.dest].write(&mut tapes.set, n);
                let next = read_tape(
                    &self.cmp,
                    self.lead,
                    (!self.datum_sort).then_some(&self.tys[..]),
                    &mut tapes.inputs[i],
                    i,
                )?;
                tapes.sim_read(i, next.as_ref(), ds, ra, &tys);
                match next {
                    Some(t) => self.cmp.heap_replace_top(scx, &mut heap, t)?,
                    None => {
                        self.cmp.heap_delete_top(scx, &mut heap)?;
                        tapes.n_input_runs -= 1;
                    }
                }
            }
            spill::write_run_end(&mut tapes.outputs[tapes.dest])?;
            tapes.sout[tapes.dest].write(&mut tapes.set, 4);
            if tapes.n_input_runs == 0 {
                // the emptied inputs go (LogicalTapeClose)
                tapes.inputs.clear();
                tapes.sin.clear();
                if self.random_access && tapes.n_output_runs <= 1 {
                    // the result is one run on one tape
                    tapes.inputs = take(&mut tapes.outputs);
                    tapes.sin = take(&mut tapes.sout);
                    tapes.sin[0].rewind_for_read(&mut tapes.set, BLCKSZ);
                    tapes.inputs[0].rewind()?;
                    self.out = Out::Tape;
                    self.tapes = Some(tapes);
                    return Ok(());
                }
            }
        }
    }

    /// `beginmerge`: a heap of the first tuple of each active input.
    fn begin_merge(
        &self,
        scx: Option<&dyn SupportCx>,
        tapes: &mut Tapes,
    ) -> Result<Vec<SortTuple>> {
        let active = tapes.inputs.len().min(tapes.n_input_runs);
        let mut heap = Vec::with_capacity(active);
        for i in 0..active {
            let t = read_tape(
                &self.cmp,
                self.lead,
                (!self.datum_sort).then_some(&self.tys[..]),
                &mut tapes.inputs[i],
                i,
            )?;
            {
                tapes.sim_read(
                    i,
                    t.as_ref(),
                    self.datum_sort,
                    self.random_access,
                    &self.tys,
                );
            }
            if let Some(t) = t {
                self.cmp.heap_insert(scx, &mut heap, t)?;
            }
        }
        Ok(heap)
    }

    /// `tuplesort_gettupleslot` (forward only).
    pub(crate) fn next(&mut self, scx: Option<&dyn SupportCx>) -> Result<Option<Row>> {
        match &mut self.out {
            Out::Pending => Ok(None),
            Out::Mem(it) => Ok(it.next().map(|t| t.row)),
            Out::Tape => {
                let tapes = self.tapes.as_mut().unwrap();
                let t = read_tape(
                    &self.cmp,
                    self.lead,
                    (!self.datum_sort).then_some(&self.tys[..]),
                    &mut tapes.inputs[0],
                    0,
                )?;
                let (ds, ra) = (self.datum_sort, self.random_access);
                tapes.sim_read(0, t.as_ref(), ds, ra, &self.tys);
                Ok(t.map(|t| t.row))
            }
            Out::Merge(heap) => {
                if heap.is_empty() {
                    return Ok(None);
                }
                let i = heap[0].src;
                let tapes = self.tapes.as_mut().unwrap();
                let next = read_tape(
                    &self.cmp,
                    self.lead,
                    (!self.datum_sort).then_some(&self.tys[..]),
                    &mut tapes.inputs[i],
                    i,
                )?;
                let (ds, ra) = (self.datum_sort, self.random_access);
                tapes.sim_read(i, next.as_ref(), ds, ra, &self.tys);
                let top = take(&mut heap[0]);
                match next {
                    Some(t) => self.cmp.heap_replace_top(scx, heap, t)?,
                    None => self.cmp.heap_delete_top(scx, heap)?,
                }
                Ok(Some(top.row))
            }
        }
    }

    /// `tuplesort_performsort`, then all rows in order.
    pub(crate) fn finish(&mut self, scx: Option<&dyn SupportCx>) -> Result<Vec<Row>> {
        self.perform(scx)?;
        let mut v = Vec::new();
        while let Some(r) = self.next(scx)? {
            v.push(r);
        }
        Ok(v)
    }

    /// `tuplesort_get_stats`: the method, whether on disk, and kB.
    pub(crate) fn stats(&self) -> (&'static str, bool, u64) {
        match &self.tapes {
            Some(t) => (
                if matches!(self.out, Out::Tape) {
                    "external sort"
                } else {
                    "external merge"
                },
                true,
                t.set.blocks() * (BLCKSZ as u64 / 1024),
            ),
            None => (
                if self.top_n {
                    "top-N heapsort"
                } else {
                    "quicksort"
                },
                false,
                (self.max_mem.max(0) as u64).div_ceil(1024),
            ),
        }
    }

    /// `base.onlyKey`: one key and no abbreviation, so ties need no
    /// tiebreak sort.
    fn only_key(&self) -> bool {
        self.cmp.keys.len() == 1 && !matches!(self.lead, Lead::Abbrev(_))
    }

    /// `normalize_datum`.
    fn norm(&self, d: u64) -> u64 {
        if self.cmp.keys[0].0.reverse { !d } else { d }
    }

    /// `radix_sort_tuple`: NULLs apart (branchless cyclic permutation),
    /// then radix sort the rest.
    fn radix_sort_tuple(&self, scx: Option<&dyn SupportCx>, data: &mut [SortTuple]) -> Result<()> {
        let n = data.len();
        let nulls_first = self.cmp.keys[0].0.nulls_first;
        let mut d1 = 0;
        while d1 < n && data[d1].isnull1 == nulls_first {
            d1 += 1;
        }
        if d1 + 1 < n {
            let (mut i, mut j) = (d1, d1);
            let tmp = take(&mut data[d1]);
            while j < n - 1 {
                data[j] = take(&mut data[i]);
                j += 1;
                data[i] = take(&mut data[j]);
                i += (data[i].isnull1 == nulls_first) as usize;
            }
            data[j] = take(&mut data[i]);
            data[i] = tmp;
            i += (data[i].isnull1 == nulls_first) as usize;
            d1 = i;
        }
        let (nulls, not_nulls) = if nulls_first {
            let (a, b) = data.split_at_mut(d1);
            (a, b)
        } else {
            let (a, b) = data.split_at_mut(d1);
            (b, a)
        };
        if !self.only_key() && nulls.len() > 1 {
            self.cmp.qsort(scx, nulls)?;
        }
        if not_nulls.len() < QSORT_THRESHOLD {
            self.cmp.qsort(scx, not_nulls)?;
        } else {
            for i in 1..not_nulls.len() {
                if self.cmp.cmp(scx, &not_nulls[i - 1], &not_nulls[i])? == Ordering::Greater {
                    return self.radix_sort_recursive(scx, not_nulls, 0);
                }
            }
        }
        Ok(())
    }

    /// `radix_sort_recursive` (after ska_byte_sort): one byte of the
    /// normalized `datum1` per level, MSB first.
    fn radix_sort_recursive(
        &self,
        scx: Option<&dyn SupportCx>,
        v: &mut [SortTuple],
        level: usize,
    ) -> Result<()> {
        let byte = |d: u64, level: usize| (d >> ((7 - level) * 8)) as u8;
        let mut offset = [0usize; 256];
        let mut next_offset = [0usize; 256];
        let mut remaining = [0u8; 256];
        let mut num_partitions = 0;
        let ref_datum = self.norm(v[0].datum1);
        let mut common_upper_bits = 0u64;
        for st in v.iter_mut() {
            let d = self.norm(st.datum1);
            common_upper_bits |= ref_datum ^ d;
            st.curbyte = byte(d, level);
            offset[st.curbyte as usize] += 1;
        }
        let mut total = 0;
        for i in 0..256 {
            let count = offset[i];
            if count != 0 {
                offset[i] = total;
                total += count;
                remaining[num_partitions] = i as u8;
                num_partitions += 1;
            }
            next_offset[i] = total;
        }
        let mut num_remaining = num_partitions;
        while num_remaining > 1 {
            num_remaining = num_partitions;
            for &idx in &remaining[..num_partitions] {
                let idx = idx as usize;
                for st in offset[idx]..next_offset[idx] {
                    let b = v[st].curbyte as usize;
                    let o = offset[b];
                    offset[b] += 1;
                    v.swap(st, o);
                }
                if offset[idx] == next_offset[idx] {
                    num_remaining -= 1;
                }
            }
        }
        let next_level = if num_partitions == 1 {
            if common_upper_bits == 0 {
                8
            } else {
                let diffpos = 63 - common_upper_bits.leading_zeros() as usize;
                7 - diffpos / 8
            }
        } else {
            level + 1
        };
        let mut start = 0;
        for &p in &remaining[..num_partitions] {
            let end = next_offset[p as usize];
            let part = &mut v[start..end];
            if part.len() > 1 {
                if next_level < 8 {
                    if part.len() < QSORT_THRESHOLD {
                        self.cmp.qsort(scx, part)?;
                    } else {
                        self.radix_sort_recursive(scx, part, next_level)?;
                    }
                } else if !self.only_key() {
                    self.cmp.qsort(scx, part)?;
                }
            }
            start = end;
        }
        Ok(())
    }
}

/// Sort `rows` on `keys` the way stock's tuplesort does.
pub(crate) fn sort_rows(
    rows: Vec<Row>,
    keys: &[(SortKey, Support)],
    scx: Option<&dyn SupportCx>,
) -> Result<Vec<Row>> {
    let mut s = Tuplesort::new(keys);
    for r in rows {
        s.put(scx, r)?;
    }
    s.finish(scx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use types::Datum;

    /// Every path (insertion, quicksort, radix, bounded heap, abbreviated
    /// text) returns the sorted rows; tie order is checked against stock in
    /// tests/stock.rs.
    #[test]
    fn sorts() {
        let int4 = types::builtin("btint4cmp").unwrap();
        let text = types::builtin("bttextcmp").unwrap();
        let mut seed = 12345u64;
        let mut rnd = |m: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % m
        };
        for n in [0usize, 1, 5, 7, 8, 39, 40, 41, 100, 1000, 3000] {
            let rows: Vec<Row> = (0..n)
                .map(|i| {
                    let v = rnd(20);
                    vec![
                        (v != 0).then(|| Datum::from_i32(v as i32 - 10)),
                        Some(Datum::from_bytes(format!("k{}", rnd(30)).into_bytes())),
                        Some(Datum::from_i32(i as i32)),
                    ]
                })
                .collect();
            let key = |col, cmp_proc, f, reverse, nulls_first| {
                let k = SortKey {
                    col,
                    cmp_proc,
                    opfamily: None,
                    reverse,
                    nulls_first,
                    collation: None,
                };
                (k, Support::from(f))
            };
            for (reverse, nulls_first) in [(false, false), (true, true), (true, false)] {
                for keys in [
                    vec![key(0, 351, int4, reverse, nulls_first)],
                    vec![key(1, 360, text, reverse, nulls_first)],
                    vec![
                        key(1, 360, text, reverse, nulls_first),
                        key(0, 351, int4, false, false),
                    ],
                    vec![
                        key(0, 351, int4, reverse, nulls_first),
                        key(2, 351, int4, true, false),
                    ],
                ] {
                    for bound in [None, Some(1), Some(10), Some(n as i64)] {
                        let mut s = Tuplesort::new(&keys);
                        s.set_bound(bound);
                        for r in &rows {
                            s.put(None, r.clone()).unwrap();
                        }
                        let got = s.finish(None).unwrap();
                        let mut want = rows.clone();
                        want.sort_by(|a, b| compare(None, &keys, a, b).unwrap());
                        want.truncate(bound.map_or(n, |b| (b as usize).max(1)));
                        let k =
                            |r: &Row| keys.iter().map(|k| r[k.0.col].clone()).collect::<Vec<_>>();
                        let ks = |v: &[Row]| v.iter().map(k).collect::<Vec<_>>();
                        assert_eq!(ks(&got), ks(&want), "n={n} bound={bound:?}");
                        let ids = |v: &[Row]| {
                            let mut x: Vec<i32> =
                                v.iter().map(|r| r[2].as_ref().unwrap().as_i32()).collect();
                            x.sort();
                            x
                        };
                        if bound.is_none() {
                            assert_eq!(ids(&got), ids(&want));
                        }
                    }
                }
            }
        }
    }

    /// Past work_mem: runs on tapes, merge passes (64kB: 6 tapes) and the
    /// final merge return every row in order; the tapes go afterwards.
    #[test]
    fn external_merge() {
        let int4 = types::builtin("btint4cmp").unwrap();
        let text = types::builtin("bttextcmp").unwrap();
        let root = std::env::temp_dir().join(format!("extsort-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let space =
            storage::buffile::TempFiles::new(&storage::Smgr::new(&root), 7, Box::new(|_, _, _| {}));
        let key = |col, cmp_proc, f, reverse| {
            let k = SortKey {
                col,
                cmp_proc,
                opfamily: None,
                reverse,
                nulls_first: false,
                collation: None,
            };
            (k, Support::from(f))
        };
        for n in [5000usize, 60000] {
            let rows: Vec<Row> = (0..n)
                .map(|i| {
                    let v = (i * 7919 % 1000) as i32;
                    vec![
                        (v % 13 != 0).then(|| Datum::from_i32(v)),
                        Some(Datum::from_bytes(format!("k{}", i * 31 % 977).into_bytes())),
                        Some(Datum::from_i32(i as i32)),
                    ]
                })
                .collect();
            for keys in [
                vec![key(0, 351, int4, false), key(2, 351, int4, true)],
                vec![key(1, 360, text, true), key(2, 351, int4, false)],
            ] {
                let spill = super::spill::Spill::for_test(space.clone());
                let mut s = Tuplesort::with_mem(&keys, 64 * 1024, Some(spill), false);
                for r in &rows {
                    s.put(None, r.clone()).unwrap();
                }
                let got = s.finish(None).unwrap();
                assert_eq!(s.stats().0, "external merge");
                let spill = super::spill::Spill::for_test(space.clone());
                let mut r = Tuplesort::with_mem(&keys, 64 * 1024, Some(spill), false);
                r.random_access = true;
                for row in &rows {
                    r.put(None, row.clone()).unwrap();
                }
                assert_eq!(r.finish(None).unwrap(), got);
                assert_eq!(r.stats().0, "external sort");
                drop(r);
                assert!(space.used() > 0);
                let mut want = rows.clone();
                want.sort_by(|a, b| compare(None, &keys, a, b).unwrap());
                assert_eq!(got, want, "n={n}");
                drop(s);
                assert_eq!(space.used(), 0);
            }
        }
        assert_eq!(
            std::fs::read_dir(root.join("base/pgsql_tmp"))
                .unwrap()
                .count(),
            0
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
