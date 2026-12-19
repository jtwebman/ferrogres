//! Hash join (src/backend/executor/nodeHashjoin.c, nodeHash.c): the inner
//! side is read into a hash table on the inner keys of the hash clauses,
//! then each outer row probes it.
//!
//! The hash functions are the hash support procedures (`HASHSTANDARD_PROC`)
//! of the join operators' hash opfamilies, combined like
//! `ExecHashGetHashValue`. Past `hash_mem` (work_mem ×
//! hash_mem_multiplier) the join runs in batches as stock's does: the
//! table is sized by `ExecChooseHashTableSize` from the planner's estimate,
//! rows of later batches go to temporary files (inner while building,
//! outer while probing), the batch count doubles when the table outgrows
//! its memory, and each batch is then reloaded and probed in turn. The
//! memory accounting is stock's (`HJTUPLE_OVERHEAD + t_len` per row, 32kB
//! chunks), and so are the bucket chains: a chain holds its newest row
//! first, and rebuilding the table (more batches, more buckets) walks the
//! chunks as `ExecHashIncreaseNumBatches` does. So EXPLAIN's batch counts
//! are the real ones and rows come out in stock's order.
//!
//! A join in batches keeps the inner rows whose hash value is that of one
//! of the outer key's most common values in skew buckets (up to
//! `SKEW_HASH_MEM_PERCENT` of the memory) for the first batch, so those
//! outer rows never go to a file (`ExecHashBuildSkewHash`).
//!
//! A Parallel Hash's table is the one its participants share ([`phj`]);
//! it has no skew buckets, as in stock.
//!
//! ponytail: the hash operators
//! are taken to be strict (NULL keys never match). RIGHT/FULL joins return
//! a batch's unmatched inner rows in stock's bucket order
//! (`ExecScanHashTableForUnmatched`), those with a NULL key after the
//! first batch's.

use super::expr::{ExprState, Layout, Row, compile, layout_of, qual_n};
use super::phj;
use super::spill::{self, Spill};
use super::tuplehash::{hash_datum, int4_hash};
use super::{ExecCx, Node, init};
use crate::nodes::{Expr, Plan};
use crate::plan::cost::Params;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::JoinType;
use std::cell::Cell;
use storage::Oid;
use storage::buffile::BufFile;
use types::Support;

const HASH_AM_OID: Oid = 405;
/// `HTEqualStrategyNumber`, `HASHSTANDARD_PROC`.
const HT_EQUAL: i16 = 1;
const HASHSTANDARD_PROC: i16 = 1;

/// The hash functions of hashable equality operator `opno` for its left
/// and right input types (`get_op_hash_functions`).
pub(crate) fn hash_procs(cat: &CatalogSnapshot, opno: Oid) -> Option<(Oid, Oid)> {
    let op = cat.oper(opno)?;
    if !op.oprcanhash {
        return None;
    }
    cat.amops_of(opno)
        .filter(|a| a.amopmethod == HASH_AM_OID && a.amopstrategy == HT_EQUAL)
        .find_map(|a| {
            let f = |t: Oid| {
                cat.amproc(a.amopfamily, t, t, HASHSTANDARD_PROC)
                    .map(|p| p.amproc)
            };
            Some((f(op.oprleft)?, f(op.oprright)?))
        })
}

/// A memory chunk of the table (`HashMemoryChunkData`): the bytes its rows
/// take and where their records are in [`Table::arena`] (start, end).
struct Chunk {
    ranges: Vec<(usize, usize)>,
    used: usize,
    maxlen: usize,
}

/// The end of a bucket chain.
const NONE: usize = usize::MAX;
/// A row's record in [`Table::arena`], stock's `HashJoinTuple` in a dense
/// chunk: the next row of its bucket chain (`hashchain.unshared`), then
/// the batch file's record as written (length word, hash value,
/// `HJTUPLE_OVERHEAD + t_len` with the match flag in its top bit, the row
/// in the spill format). Rows are decoded only when matched.
const REC_LEN: usize = 8;
const REC_HASH: usize = 12;
const REC_SIZE: usize = 16;
const REC_ROW: usize = 20;
/// `HeapTupleHeaderHasMatch`, in the size word.
const MATCHED: u32 = 1 << 31;

fn rd32(a: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(a[at..at + 4].try_into().unwrap())
}

fn rec_next(a: &[u8], at: usize) -> usize {
    u64::from_le_bytes(a[at..at + 8].try_into().unwrap()) as usize
}

fn rec_end(a: &[u8], at: usize) -> usize {
    at + REC_HASH + rd32(a, at + REC_LEN) as usize
}

fn rec_hash(a: &[u8], at: usize) -> u32 {
    rd32(a, at + REC_HASH)
}

fn rec_size(a: &[u8], at: usize) -> usize {
    (rd32(a, at + REC_SIZE) & !MATCHED) as usize
}

/// The hash table of the current batch (`HashJoinTableData`).
struct Table {
    nbuckets: usize,
    nbuckets_orig: usize,
    nbuckets_optimal: usize,
    nbatch: usize,
    nbatch_orig: usize,
    space_used: usize,
    space_allowed: usize,
    space_peak: usize,
    grow_enabled: bool,
    /// Rows hashed in while building (`totalTuples`).
    total_tuples: usize,
    /// The rows' records, oldest first (records of rows sent on to a later
    /// batch's file stay until the table is rebuilt or reset).
    arena: Vec<u8>,
    /// Per bucket (`hashvalue & (nbuckets - 1)`): its newest row's record,
    /// or [`NONE`].
    buckets: Vec<usize>,
    /// The chunks, the newest (`hashtable->chunks`) last.
    chunks: Vec<Chunk>,
    skew: Skew,
    /// The columns of the rows kept (for their stored sizes).
    tys: super::sort::RowTy,
}

/// Marks a row as one of [`Skew::rows`] (not [`NONE`]'s top bit).
const SKEW_ID: usize = 1 << (usize::BITS - 2);
/// `SKEW_BUCKET_OVERHEAD`, `SKEW_MIN_OUTER_FRACTION`.
const SKEW_BUCKET_OVERHEAD: usize = 16;
const SKEW_MIN_OUTER_FRACTION: f64 = 0.01;

/// The skew hash table (`skewBucket`, `skewBucketNums`); no buckets:
/// skew is off (`skewEnabled`).
#[derive(Default)]
struct Skew {
    /// Open addressing by hash value (`skewBucketLen` slots): the
    /// bucket in each, an index into `buckets`.
    slots: Vec<Option<usize>>,
    /// The buckets in the order made (most common value first): slot,
    /// hash value, newest row (`| SKEW_ID`, or [`NONE`]).
    buckets: Vec<(usize, u32, usize)>,
    /// The rows, each with the next row of its bucket.
    rows: Vec<Row>,
    next: Vec<usize>,
    sizes: Vec<usize>,
    matched: Vec<bool>,
    /// `skewTuples`, `spaceUsedSkew`, `spaceAllowedSkew`.
    tuples: usize,
    used: usize,
    allowed: usize,
}

impl Skew {
    /// `ExecHashGetSkewBucket`.
    fn bucket(&self, h: u32) -> Option<usize> {
        if self.buckets.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut s = h as usize & mask;
        while let Some(b) = self.slots[s] {
            if self.buckets[b].1 == h {
                return Some(b);
            }
            s = (s + 1) & mask;
        }
        None
    }
}

impl Table {
    /// `ExecHashGetBucketAndBatch`'s batch number.
    fn batch_of(&self, h: u32) -> usize {
        batch_of(h, self.nbuckets, self.nbatch)
    }

    /// Append a record of `row` (hash value `h`, `size` bytes) to the
    /// arena: where it starts.
    fn encode(&mut self, row: &[Option<types::Datum>], h: u32, size: usize) -> usize {
        let at = self.arena.len();
        self.arena.extend_from_slice(&[0; REC_LEN]);
        spill::encode_into(&mut self.arena, &inner_prefix(h, size), row);
        at
    }

    /// `dense_alloc` of the record at `at`.
    fn dense_alloc(&mut self, at: usize) {
        let end = rec_end(&self.arena, at);
        let size = rec_size(&self.arena, at).div_ceil(8) * 8;
        if size > HASH_CHUNK_THRESHOLD {
            let c = Chunk {
                ranges: vec![(at, end)],
                used: size,
                maxlen: size,
            };
            // after the current chunk, keeping its free space
            let i = self.chunks.len().saturating_sub(1);
            self.chunks.insert(i, c);
            return;
        }
        match self.chunks.last_mut() {
            Some(c) if c.maxlen - c.used >= size => {
                c.used += size;
                match c.ranges.last_mut() {
                    Some(r) if r.1 == at => r.1 = end,
                    _ => c.ranges.push((at, end)),
                }
            }
            _ => self.chunks.push(Chunk {
                ranges: vec![(at, end)],
                used: size,
                maxlen: HASH_CHUNK_SIZE,
            }),
        }
    }

    /// Put the record at `at` at the head of its bucket's chain.
    fn link(&mut self, at: usize) {
        let b = rec_hash(&self.arena, at) as usize & (self.nbuckets - 1);
        let head = std::mem::replace(&mut self.buckets[b], at);
        self.arena[at..at + REC_LEN].copy_from_slice(&(head as u64).to_le_bytes());
    }

    /// Put the record at `at` into the table (the in-memory half of
    /// `ExecHashTableInsert`, the copy loop of `ExecHashIncreaseNumBatches`).
    fn push(&mut self, at: usize) {
        if self.buckets.len() != self.nbuckets {
            self.buckets = vec![NONE; self.nbuckets];
        }
        self.dense_alloc(at);
        self.link(at);
    }

    /// The records in chunk order (newest chunk first, each in allocation
    /// order).
    fn walk(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for c in self.chunks.iter().rev() {
            for &(mut at, end) in &c.ranges {
                while at < end {
                    out.push(at);
                    at = rec_end(&self.arena, at);
                }
            }
        }
        out
    }

    /// Set the match flag of the record at `at`: whether it was set.
    fn mark(&mut self, at: usize) -> bool {
        let w = rd32(&self.arena, at + REC_SIZE);
        self.arena[at + REC_SIZE..at + REC_SIZE + 4].copy_from_slice(&(w | MATCHED).to_le_bytes());
        w & MATCHED != 0
    }

    /// `ExecHashTableReset`: empty for the next batch.
    fn reset(&mut self) {
        self.arena.clear();
        self.chunks.clear();
        self.buckets.clear();
        self.space_used = 0;
    }

    /// `ExecHashIncreaseNumBuckets`: relink the chains for the new bucket
    /// count, walking the chunks (the chunks stay as they are).
    fn increase_buckets(&mut self) {
        if self.nbuckets == self.nbuckets_optimal {
            return;
        }
        self.nbuckets = self.nbuckets_optimal;
        self.buckets = vec![NONE; self.nbuckets];
        for at in self.walk() {
            self.link(at);
        }
    }
    /// `ExecHashBuildSkewHash`: a skew bucket for the hash value (by the
    /// outer key's hash function `f`) of each of up to `mcvs` of the
    /// column's most common values, if they cover enough outer rows.
    // matches src/backend/executor/nodeHash.c ExecHashBuildSkewHash
    fn build_skew(
        &mut self,
        cat: &CatalogSnapshot,
        relid: Oid,
        attno: i16,
        inh: bool,
        mcvs: usize,
        f: &Support,
    ) -> Result<()> {
        if mcvs == 0 {
            return Ok(());
        }
        let mcv = crate::analyzestats::STATISTIC_KIND_MCV;
        let Some(sl) = crate::plan::selfuncs::slot(cat, relid, attno, inh, mcv) else {
            return Ok(());
        };
        let mcvs = mcvs.min(sl.values.len());
        let frac: f64 = sl.numbers.iter().take(mcvs).sum();
        if frac < SKEW_MIN_OUTER_FRACTION {
            return Ok(());
        }
        let nslots = (mcvs + 1).next_power_of_two() << 2;
        let s = &mut self.skew;
        s.slots = vec![None; nslots];
        s.used += nslots * PTR + mcvs * 4;
        self.space_used += nslots * PTR + mcvs * 4;
        self.space_peak = self.space_peak.max(self.space_used);
        for v in &sl.values[..mcvs] {
            let h = f.call(std::slice::from_ref(v))?.as_i32() as u32;
            let mut slot = h as usize & (nslots - 1);
            while let Some(b) = s.slots[slot] {
                if s.buckets[b].1 == h {
                    break;
                }
                slot = (slot + 1) & (nslots - 1);
            }
            if s.slots[slot].is_some() {
                continue;
            }
            s.slots[slot] = Some(s.buckets.len());
            s.buckets.push((slot, h, NONE));
            s.used += SKEW_BUCKET_OVERHEAD;
            self.space_used += SKEW_BUCKET_OVERHEAD;
            self.space_peak = self.space_peak.max(self.space_used);
        }
        Ok(())
    }
}

pub struct HashJoin {
    jointype: JoinType,
    /// `js.single_match`: an outer row joins its first matching inner row
    /// only (inner unique, semi join).
    single_match: bool,
    outer: Node,
    inner: Option<Node>,
    /// Where the Hash node's statistics go.
    hash_key: usize,
    /// Per hash clause: the outer key, the inner key, their hash functions.
    outer_keys: Vec<(ExprState, Support, bool)>,
    inner_keys: Vec<(ExprState, Support, bool)>,
    hashclauses: Vec<ExprState>,
    joinqual: Vec<ExprState>,
    qual: Vec<ExprState>,
    outer_width: usize,
    inner_width: usize,
    /// The inner columns the table keeps (positions in the inner row, the
    /// Hash's `cols`); `None`: all, in order.
    inner_cols: Option<Vec<usize>>,
    /// The Hash node's estimate: parallel, rows, width, other workers.
    size: (bool, f64, i32, u32),
    /// The planner named a column for skew buckets.
    useskew: bool,
    t: Table,
    /// Inner rows with a NULL key, kept for RIGHT/FULL joins
    /// (`null_tuple_store`).
    nulls: Vec<Row>,
    /// Where batches spill (`None`: no session, one batch).
    spill: Option<Spill>,
    /// Per batch: its inner and outer rows (`innerBatchFile`,
    /// `outerBatchFile`), each with its hash value.
    inner_files: Vec<Option<BufFile>>,
    outer_files: Vec<Option<BufFile>>,
    curbatch: usize,
    /// `nbatch_outstart`.
    nbatch_outstart: usize,
    /// The current outer row, its hash value, the next row of its chain
    /// to look at, whether it matched, and whether it lacks the columns
    /// the outer scan defers.
    cur: Option<(Row, u32, usize, bool, bool)>,
    /// The outer scan returns only the key columns until asked
    /// ([`Node::defer`]): rows from the plan are filled in where a row is
    /// needed whole (a candidate, an unmatched row, a batch file).
    lazy: bool,
    /// The outer keys over the outer scan's deformed tuple
    /// ([`Node::probe_col`]): rows without a candidate are left out in
    /// the scan ([`Node::next_probe`]).
    probe: Option<Vec<(ExprState, Support, bool)>>,
    /// Returning the batch's unmatched inner rows (RIGHT/FULL): the rows
    /// in stock's scan order, and the next one.
    tail: Option<(Vec<UnmatchedRef>, usize)>,
    /// A Parallel Hash: this participant's side of the shared table.
    par: Option<phj::Part>,
    /// Parallel Hash with several batches: this participant's outer rows
    /// with a NULL key, kept for LEFT/FULL joins (`hj_NullOuterTupleStore`).
    outer_nulls: Vec<Row>,
    /// The outer batch file's record being read.
    rec: Vec<u8>,
    /// A row buffer the parent handed back ([`HashJoin::recycle`]), for
    /// the next joined row.
    spare: Row,
}

/// A row [`HashJoin`] returns unmatched: in the table, or NULL-keyed.
#[derive(Clone, Copy)]
enum UnmatchedRef {
    Table(usize),
    Null(usize),
    OuterNull(usize),
}

/// The table [`HashJoin`] probes: its own, or the shared one's current
/// batch. A row is named by where it is: its record in the arena, a skew
/// row (`| SKEW_ID`), or a shared table's row number.
enum Tab<'t> {
    Own(&'t Table),
    Shared(&'t phj::Table),
}

impl<'t> Tab<'t> {
    fn of(t: &'t Table, par: &'t Option<phj::Part>) -> Tab<'t> {
        match par.as_ref().and_then(|p| p.table.as_deref()) {
            Some(s) => Tab::Shared(s),
            None => Tab::Own(t),
        }
    }

    /// The head of the chain hash value `h` is in: its skew bucket's if it
    /// has one, else its bucket's.
    fn head(&self, h: u32) -> usize {
        match self {
            Tab::Own(t) => match t.skew.bucket(h) {
                Some(b) => t.skew.buckets[b].2,
                None if t.buckets.is_empty() => NONE,
                None => t.buckets[h as usize & (t.nbuckets - 1)],
            },
            Tab::Shared(t) => t.head(h),
        }
    }

    /// The next row of `j`'s chain.
    fn next(&self, j: usize) -> usize {
        match self {
            Tab::Own(t) if j & SKEW_ID != 0 => t.skew.next[j ^ SKEW_ID],
            Tab::Own(t) => rec_next(&t.arena, j),
            Tab::Shared(t) => t.entries[j].next,
        }
    }

    /// The first row from `j` on along its chain of hash value `h`
    /// (`ExecScanHashBucket`).
    fn find(&self, h: u32, mut j: usize) -> usize {
        while j != NONE {
            let hj = match self {
                // (a skew bucket's rows all have its hash value)
                Tab::Own(_) if j & SKEW_ID != 0 => return j,
                Tab::Own(t) => rec_hash(&t.arena, j),
                Tab::Shared(t) => t.entries[j].hash,
            };
            if hj == h {
                return j;
            }
            j = self.next(j);
        }
        NONE
    }

    /// Append row `j`'s columns to `out`: with `cols` (the kept columns'
    /// positions), as an inner row of `width` columns, NULL where not kept.
    fn append(&self, j: usize, out: &mut Row, cols: Option<&[usize]>, width: usize) {
        let base = out.len();
        if cols.is_some() {
            out.resize(base + width, None);
        }
        match self {
            Tab::Own(t) if j & SKEW_ID != 0 => out.extend_from_slice(&t.skew.rows[j ^ SKEW_ID]),
            Tab::Own(t) => spill::decode_into(&t.arena[j + REC_ROW..rec_end(&t.arena, j)], out),
            Tab::Shared(t) => out.extend_from_slice(t.row(j)),
        }
        if let Some(cols) = cols {
            for &c in cols.iter().rev() {
                out[base + c] = out.pop().unwrap();
            }
        }
    }

    fn matched(&self, j: usize) -> bool {
        match self {
            Tab::Own(t) if j & SKEW_ID != 0 => t.skew.matched[j ^ SKEW_ID],
            Tab::Own(t) => rd32(&t.arena, j + REC_SIZE) & MATCHED != 0,
            Tab::Shared(t) => t.entries[j]
                .matched
                .load(std::sync::atomic::Ordering::Relaxed),
        }
    }

    /// The rows in the order stock scans for unmatched ones: bucket by
    /// bucket, each chain from its head; then the skew buckets'.
    fn bucket_order(&self) -> Vec<usize> {
        let (heads, skew): (&[usize], &[(usize, u32, usize)]) = match self {
            Tab::Own(t) => (&t.buckets, &t.skew.buckets),
            Tab::Shared(t) => (&t.buckets, &[]),
        };
        let mut out = Vec::new();
        for &head in heads.iter().chain(skew.iter().map(|b| &b.2)) {
            let mut j = head;
            while j != NONE {
                out.push(j);
                j = self.next(j);
            }
        }
        out
    }
}

/// Set row `j`'s match flag: whether it was set already.
fn mark(t: &mut Table, par: &Option<phj::Part>, j: usize) -> bool {
    match par.as_ref().and_then(|p| p.table.as_deref()) {
        // (read first, like stock's HeapTupleHeaderHasMatch: no write to
        // a line the other participants read, once it's set)
        Some(s) => {
            let m = &s.entries[j].matched;
            m.load(std::sync::atomic::Ordering::Relaxed)
                || m.swap(true, std::sync::atomic::Ordering::Relaxed)
        }
        None if j & SKEW_ID != 0 => std::mem::replace(&mut t.skew.matched[j ^ SKEW_ID], true),
        None => t.mark(j),
    }
}

/// `ExecHashGetHashValue`: the combined hash of `keys` over `row`, `None`
/// if one is NULL.
fn hash_value(
    keys: &[(ExprState, Support, bool)],
    row: &[Option<types::Datum>],
    cx: &ExecCx,
) -> Result<Option<u32>> {
    let mut h: u32 = 0;
    for (e, f, int4) in keys {
        // (a column key, the usual one: hashed where it is, no clone)
        let owned;
        let v = match e {
            ExprState::Slot(i) => row[*i].as_ref(),
            _ => {
                owned = e.eval(row, cx, None)?;
                owned.as_ref()
            }
        };
        let Some(v) = v else {
            return Ok(None);
        };
        h = h.rotate_left(1) ^ hash_datum(f, *int4, v)?;
    }
    Ok(Some(h))
}

/// What a batch file's record has before the row: the hash value, and in
/// an inner file the row's `HJTUPLE_OVERHEAD + t_len` (so a batch reads
/// back into the table without decoding its rows).
const INNER_PREFIX: usize = 8;
const OUTER_PREFIX: usize = 4;

/// `ExecHashJoinSaveTuple`: append outer `row` with hash value `h` to a
/// batch file, made on first use.
fn save(
    file: &mut Option<BufFile>,
    spill: &Spill,
    h: u32,
    row: &[Option<types::Datum>],
) -> Result<()> {
    if file.is_none() {
        *file = Some(spill.file()?);
    }
    spill::write_row(file.as_mut().unwrap(), &h.to_le_bytes(), row)
}

/// An inner file record's prefix.
fn inner_prefix(h: u32, size: usize) -> [u8; INNER_PREFIX] {
    let mut p = [0; INNER_PREFIX];
    p[..4].copy_from_slice(&h.to_le_bytes());
    p[4..].copy_from_slice(&(size as u32).to_le_bytes());
    p
}

/// [`save`] of an inner row: the record at `at` in `arena`, as it is.
fn save_inner(file: &mut Option<BufFile>, spill: &Spill, arena: &[u8], at: usize) -> Result<()> {
    if file.is_none() {
        *file = Some(spill.file()?);
    }
    file.as_mut()
        .unwrap()
        .write(&arena[at + REC_LEN..rec_end(arena, at)])
}

impl<'a> HashJoin {
    pub fn new(cx: &ExecCx<'a>, plan: &Plan) -> Result<HashJoin> {
        let Plan::HashJoin {
            jointype,
            outer,
            inner,
            hashclauses,
            joinqual,
            qual,
            inner_unique,
            ..
        } = plan
        else {
            unreachable!()
        };
        let cat = cx.io.cat;
        let hash_plan: &Plan = inner;
        let (inner, size, skew_col, keep): (&Plan, _, _, _) = match &**inner {
            Plan::Hash {
                child,
                parallel,
                rows,
                width,
                workers,
                skew,
                cols,
            } => (
                child,
                (*parallel, *rows, *width, *workers),
                *skew,
                cols.as_ref(),
            ),
            other => (other, (false, 0.0, 0, 0), None, None),
        };
        // (a column the plan names that the inner rows lack, or has twice:
        // keep all)
        let inner_cols = keep.and_then(|ks| {
            let l = inner.layout();
            let at: Vec<usize> = (ks.iter())
                .map(|k| l.iter().position(|c| c == k))
                .collect::<Option<_>>()?;
            (at.iter().enumerate())
                .all(|(i, a)| !at[..i].contains(a))
                .then_some(at)
        });
        let (ol, il) = (layout_of(&outer.layout()), layout_of(&inner.layout()));
        let jl = layout_of(&plan.layout());
        let quals = |q: &[Expr], l: &Layout| {
            q.iter()
                .map(|e| compile(cat, e, l))
                .collect::<Result<Vec<_>>>()
        };
        let (mut outer_keys, mut inner_keys) = (Vec::new(), Vec::new());
        for c in hashclauses {
            let Expr::Op(op) = c else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "hash clause is not an operator"
                ));
            };
            let (lf, rf) = hash_procs(cat, op.opno).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not find hash function for hash operator %u", op.opno
                )
            })?;
            let f = |p: Oid| super::expr::collated_support(cat, p, op.inputcollid);
            let (lf, rf) = (f(lf)?, f(rf)?);
            let (li, ri) = (int4_hash(&lf), int4_hash(&rf));
            outer_keys.push((compile(cat, &op.args[0], &ol)?, lf, li));
            inner_keys.push((compile(cat, &op.args[1], &il)?, rf, ri));
        }
        // ExecHashTableCreate
        let mut spill = Spill::new(cx)?;
        let mut tys = super::sort::plan_types(cat, inner);
        if let Some(at) = &inner_cols {
            tys = at.iter().map(|&i| tys[i]).collect();
        }
        let tys: super::sort::RowTy = tys.into();
        let par = match cx.shared(hash_plan) {
            Some(super::parallel::Shared::Hash(h)) => Some(h),
            // a Parallel Hash the leader runs alone
            _ if size.0 => Some(Default::default()),
            _ => None,
        }
        .map(|sh| {
            let mut p = phj::Part::new(sh, spill.take());
            p.tys = tys.clone();
            p
        });
        let cp =
            (cx.io.env.as_ref()).map_or_else(Params::default, |e| Params::from_guc(&e.guc.guc()));
        let useskew = skew_col.is_some();
        let (nbuckets, mut nbatch, mut space_allowed, skew_mcvs) =
            cp.hash_table_dims(size.1, size.2, None, useskew);
        if spill.is_none() {
            (nbatch, space_allowed) = (1, usize::MAX / 2);
        }
        let mut t = Table {
            nbuckets,
            nbuckets_orig: nbuckets,
            nbuckets_optimal: nbuckets,
            nbatch,
            nbatch_orig: nbatch,
            space_used: 0,
            space_allowed,
            space_peak: 0,
            grow_enabled: true,
            total_tuples: 0,
            arena: Vec::new(),
            buckets: Vec::new(),
            chunks: Vec::new(),
            skew: Skew {
                allowed: space_allowed * 2 / 100,
                ..Skew::default()
            },
            tys: tys.clone(),
        };
        // (in a one-batch join there's no point in it)
        if let Some((relid, attno, inh)) = skew_col
            && nbatch > 1
            && par.is_none()
        {
            t.build_skew(cat, relid, attno, inh, skew_mcvs, &outer_keys[0].1)?;
        }
        let mut outer_node = init(cx, outer)?;
        let mut keys = Vec::new();
        let lazy = outer_keys.iter().all(|k| k.0.slots(&mut keys)) && outer_node.defer(&keys);
        let probe = (outer_keys.iter())
            .map(|(e, f, i)| match e {
                ExprState::Slot(j) => {
                    Some((ExprState::Slot(outer_node.probe_col(*j)?), f.clone(), *i))
                }
                _ => None,
            })
            .collect::<Option<Vec<_>>>();
        if let Some([(ExprState::Slot(i), _, true)]) = probe.as_deref() {
            outer_node.probe_int4(*i);
        }
        Ok(HashJoin {
            jointype: *jointype,
            single_match: inner_unique.is_some() || *jointype == JoinType::Semi,
            outer: outer_node,
            lazy,
            probe,
            inner: Some(init(cx, hash_plan)?),
            hash_key: cx.instr.as_ref().map_or(0, |i| i.resolve(hash_plan)),
            outer_keys,
            inner_keys,
            hashclauses: quals(hashclauses, &jl)?,
            joinqual: quals(joinqual, &jl)?,
            qual: quals(qual, &jl)?,
            outer_width: outer.layout().len(),
            inner_width: inner.layout().len(),
            inner_cols,
            size,
            useskew,
            t,
            nulls: Vec::new(),
            spill,
            inner_files: (0..nbatch).map(|_| None).collect(),
            outer_files: (0..nbatch).map(|_| None).collect(),
            curbatch: 0,
            nbatch_outstart: nbatch,
            cur: None,
            tail: None,
            par,
            outer_nulls: Vec::new(),
            rec: Vec::new(),
            spare: Vec::new(),
        })
    }

    fn fill_inner(&self) -> bool {
        matches!(
            self.jointype,
            JoinType::Right | JoinType::Full | JoinType::RightAnti
        )
    }

    fn fill_outer(&self) -> bool {
        matches!(
            self.jointype,
            JoinType::Left | JoinType::Full | JoinType::Anti
        )
    }

    /// `ExecHashTableInsert` of the record at `at`, the arena's last: into
    /// the table if the row is of the current batch (more batches if that
    /// overfills it), else into its batch's file.
    // matches src/backend/executor/nodeHash.c ExecHashTableInsert
    fn insert(&mut self, at: usize) -> Result<()> {
        let t = &mut self.t;
        let (h, size) = (rec_hash(&t.arena, at), rec_size(&t.arena, at));
        let b = t.batch_of(h);
        if b != self.curbatch {
            let spill = self.spill.as_ref().unwrap();
            save_inner(&mut self.inner_files[b], spill, &t.arena, at)?;
            t.arena.truncate(at);
            return Ok(());
        }
        t.push(at);
        if t.nbatch == 1 && t.total_tuples - t.skew.tuples > t.nbuckets_optimal {
            t.nbuckets_optimal *= 2;
        }
        t.space_used += size;
        t.space_peak = t.space_peak.max(t.space_used);
        if t.space_used + t.nbuckets_optimal * PTR > t.space_allowed {
            self.increase_batches()?;
        }
        Ok(())
    }

    /// `ExecHashSkewTableInsert`: into skew bucket `b`, giving buckets up
    /// (least common value first) while they take too much memory.
    // matches src/backend/executor/nodeHash.c ExecHashSkewTableInsert
    fn skew_insert(&mut self, row: Row, b: usize) -> Result<()> {
        let size = hash_tuple_size(&row, &self.t.tys);
        let t = &mut self.t;
        let s = &mut t.skew;
        let head = std::mem::replace(&mut s.buckets[b].2, s.rows.len() | SKEW_ID);
        s.next.push(head);
        s.rows.push(row);
        s.sizes.push(size);
        s.matched.push(false);
        s.tuples += 1;
        s.used += size;
        t.space_used += size;
        t.space_peak = t.space_peak.max(t.space_used);
        while self.t.skew.used > self.t.skew.allowed {
            self.remove_next_skew_bucket()?;
        }
        if self.t.space_used > self.t.space_allowed {
            self.increase_batches()?;
        }
        Ok(())
    }

    /// `ExecHashRemoveNextSkewBucket`: move the last skew bucket's rows
    /// into the main table (or their batch's file).
    // matches src/backend/executor/nodeHash.c ExecHashRemoveNextSkewBucket
    fn remove_next_skew_bucket(&mut self) -> Result<()> {
        let (slot, h, mut j) = self.t.skew.buckets.pop().unwrap();
        self.t.skew.slots[slot] = None;
        let b = self.t.batch_of(h);
        while j != NONE {
            let t = &mut self.t;
            let i = j ^ SKEW_ID;
            j = t.skew.next[i];
            let (row, size) = (std::mem::take(&mut t.skew.rows[i]), t.skew.sizes[i]);
            t.skew.used -= size;
            t.skew.tuples -= 1;
            let at = t.encode(&row, h, size);
            if b == self.curbatch {
                t.push(at);
            } else {
                let spill = self.spill.as_ref().unwrap();
                save_inner(&mut self.inner_files[b], spill, &t.arena, at)?;
                t.arena.truncate(at);
                t.space_used -= size;
            }
        }
        let t = &mut self.t;
        t.space_used -= SKEW_BUCKET_OVERHEAD;
        t.skew.used -= SKEW_BUCKET_OVERHEAD;
        if t.skew.buckets.is_empty() {
            t.space_used -= t.skew.used;
            t.skew = Skew::default();
        }
        Ok(())
    }

    /// `ExecHashIncreaseNumBatches`: double the batches (unless doubling
    /// the memory is cheaper, `ExecHashIncreaseBatchSize`) and move the
    /// table's rows of later batches out to their files, the rest copied
    /// into new chunks; give up on more batches if that moved all or none.
    // matches src/backend/executor/nodeHash.c ExecHashIncreaseNumBatches,
    // ExecHashIncreaseBatchSize
    fn increase_batches(&mut self) -> Result<()> {
        let t = &mut self.t;
        if !t.grow_enabled || self.spill.is_none() {
            return Ok(());
        }
        if t.space_allowed <= t.nbatch * 2 * storage::BLCKSZ {
            t.space_allowed *= 2;
            return Ok(());
        }
        t.nbatch *= 2;
        self.inner_files.resize_with(t.nbatch, || None);
        self.outer_files.resize_with(t.nbatch, || None);
        t.nbuckets = t.nbuckets_optimal;
        let all = t.walk();
        let old = std::mem::take(&mut t.arena);
        t.chunks.clear();
        t.buckets.clear();
        let (ninmemory, mut nfreed) = (all.len(), 0);
        for at in all {
            let t = &mut self.t;
            let b = t.batch_of(rec_hash(&old, at));
            if b == self.curbatch {
                let to = t.arena.len();
                t.arena.extend_from_slice(&old[at..rec_end(&old, at)]);
                t.push(to);
            } else {
                let spill = self.spill.as_ref().unwrap();
                save_inner(&mut self.inner_files[b], spill, &old, at)?;
                t.space_used -= rec_size(&old, at);
                nfreed += 1;
            }
        }
        if nfreed == 0 || nfreed == ninmemory {
            self.t.grow_enabled = false;
        }
        Ok(())
    }

    /// `MultiExecPrivateHash`: hash the inner side into the table and the
    /// later batches' files.
    fn build(&mut self, mut inner: Node, cx: &ExecCx<'a>) -> Result<()> {
        let keep = self.fill_inner();
        if let Some(p) = &mut self.par {
            let (keys, nulls) = (&self.inner_keys, &mut self.nulls);
            let cols = self.inner_cols.as_deref();
            let dims = (self.size.1, self.size.2, self.size.3);
            p.build(cx, dims, self.useskew, || {
                while let Some(r) = inner.next(cx)? {
                    cx.check_cancel()?;
                    match hash_value(keys, &r, cx)? {
                        Some(h) => return Ok(Some((project(r, cols), h))),
                        None if keep => nulls.push(r),
                        None => {}
                    }
                }
                Ok(None)
            })?;
            self.t.total_tuples = p.total_tuples;
            self.report(cx);
            return Ok(());
        }
        let keep_nulls = self.fill_inner();
        while let Some(r) = inner.next(cx)? {
            cx.check_cancel()?;
            match hash_value(&self.inner_keys, &r, cx)? {
                Some(h) => {
                    let r = project(r, self.inner_cols.as_deref());
                    match self.t.skew.bucket(h) {
                        Some(b) => self.skew_insert(r, b)?,
                        None => {
                            let at = self.t.encode(&r, h, hash_tuple_size(&r, &self.t.tys));
                            self.insert(at)?
                        }
                    }
                    self.t.total_tuples += 1;
                }
                None if keep_nulls => self.nulls.push(r),
                None => {}
            }
        }
        self.built(cx)
    }

    /// The end of the build: the final bucket count and its memory.
    fn built(&mut self, cx: &ExecCx<'a>) -> Result<()> {
        self.t.increase_buckets();
        let t = &mut self.t;
        t.space_used += t.nbuckets * PTR;
        t.space_peak = t.space_peak.max(t.space_used);
        self.nbatch_outstart = t.nbatch;
        self.report(cx);
        Ok(())
    }

    /// EXPLAIN ANALYZE's `Buckets: ... Batches: ... Memory Usage: ...`
    /// (`ExecHashAccumInstrumentation`), as of now.
    fn report(&self, cx: &ExecCx<'a>) {
        let Some(i) = &cx.instr else {
            return;
        };
        let t = &self.t;
        let d = match &self.par {
            Some(p) => p.dims(),
            None => Dims {
                buckets: t.nbuckets,
                buckets_orig: t.nbuckets_orig,
                batches: t.nbatch,
                batches_orig: t.nbatch_orig,
                peak: t.space_peak,
            },
        };
        i.with(self.hash_key, |i| {
            i.extra = super::instr::Extra::Hash {
                buckets: d.buckets as u64,
                buckets_orig: d.buckets_orig as u64,
                batches: d.batches as u64,
                batches_orig: d.batches_orig as u64,
                kb: d.peak.div_ceil(1024) as u64,
            }
        });
    }

    /// `ExecHashJoinNewBatch`: on to the next batch that has work, its
    /// inner rows loaded into the table; false when none is left.
    // matches src/backend/executor/nodeHashjoin.c ExecHashJoinNewBatch
    fn new_batch(&mut self, cx: &ExecCx<'a>) -> Result<bool> {
        if let Some(p) = &mut self.par {
            let more = p.new_batch(cx)?;
            if !more {
                p.detach();
            }
            self.report(cx);
            return Ok(more);
        }
        let nbatch = self.t.nbatch;
        if self.curbatch > 0 {
            self.outer_files[self.curbatch] = None;
        } else {
            // skew buckets are only for the first batch
            self.t.skew = Skew::default();
        }
        let (fill_outer, fill_inner) = (self.fill_outer(), self.fill_inner());
        let mut b = self.curbatch + 1;
        while b < nbatch && (self.outer_files[b].is_none() || self.inner_files[b].is_none()) {
            let (o, i) = (self.outer_files[b].is_some(), self.inner_files[b].is_some());
            if (o && fill_outer)
                || (i && fill_inner)
                || (i && nbatch != self.t.nbatch_orig)
                || (o && nbatch != self.nbatch_outstart)
            {
                break;
            }
            self.inner_files[b] = None;
            self.outer_files[b] = None;
            b += 1;
        }
        if b >= nbatch {
            return Ok(false);
        }
        self.curbatch = b;
        self.t.reset();
        if let Some(mut f) = self.inner_files[b].take() {
            f.rewind()?;
            loop {
                let at = self.t.arena.len();
                self.t.arena.extend_from_slice(&[0; REC_LEN]);
                if !spill::read_record(&mut f, &mut self.t.arena)? {
                    self.t.arena.truncate(at);
                    break;
                }
                cx.check_cancel()?;
                self.insert(at)?;
            }
        }
        if let Some(f) = &mut self.outer_files[b] {
            f.rewind()?;
        }
        self.report(cx);
        Ok(true)
    }

    /// `ExecHashJoinOuterGetTuple`: the next outer row of this batch and
    /// its hash value (`None`: a NULL key, only kept for outer joins).
    // matches src/backend/executor/nodeHashjoin.c ExecHashJoinOuterGetTuple,
    // ExecParallelHashJoinOuterGetTuple
    fn next_outer(&mut self, cx: &ExecCx<'a>) -> Result<Option<(Row, Option<u32>)>> {
        if self.outer_from_plan() {
            if let Some(keys) = &self.probe
                && !self.fill_outer()
            {
                // what the caller would do with the row: on to the next
                // one where its chain has no candidate
                // (the hash value of the row kept last: the one returned)
                let (t, par, curbatch, kept) = (&self.t, &self.par, self.curbatch, Cell::new(0));
                let mut keep = |vals: &[Option<types::Datum>], key: Option<i32>| {
                    // (a lone int4 key the scan read: `hashint4`)
                    let h = match key {
                        Some(v) => types::hashfn::hash_uint32(v as u32),
                        None => match hash_value(keys, vals, cx)? {
                            Some(h) => h,
                            None => return Ok(false),
                        },
                    };
                    kept.set(h);
                    if par.is_none() && t.batch_of(h) != curbatch && t.skew.bucket(h).is_none() {
                        return Ok(true);
                    }
                    let tab = Tab::of(t, par);
                    Ok(tab.find(h, tab.head(h)) != NONE)
                };
                if let Some(r) = self.outer.next_probe(cx, &mut keep)? {
                    return Ok(Some((r, Some(kept.get()))));
                }
                if let Some(p) = &mut self.par {
                    p.outer_eof = true;
                }
                return Ok(None);
            }
            while let Some(r) = self.outer.next(cx)? {
                match hash_value(&self.outer_keys, &r, cx)? {
                    Some(h) => return Ok(Some((r, Some(h)))),
                    None if self.fill_outer() => return Ok(Some((r, None))),
                    None => {}
                }
            }
            if let Some(p) = &mut self.par {
                p.outer_eof = true;
            }
            return Ok(None);
        }
        if let Some(p) = &mut self.par {
            let r = p.next_outer()?;
            p.outer_eof = r.is_none();
            return Ok(r.map(|(r, h)| (r, Some(h))));
        }
        // ExecHashJoinGetSavedTuple
        let Some(f) = &mut self.outer_files[self.curbatch] else {
            return Ok(None);
        };
        self.rec.clear();
        if !spill::read_record(f, &mut self.rec)? {
            return Ok(None);
        }
        let (h, r) = spill::decode_row::<OUTER_PREFIX>(&self.rec[4..]);
        Ok(Some((r, Some(u32::from_le_bytes(h)))))
    }

    /// The outer rows come from the plan (not a batch file).
    fn outer_from_plan(&self) -> bool {
        match &self.par {
            Some(p) => p.nbatch == 1,
            None => self.curbatch == 0,
        }
    }

    /// The batch's inner rows in the order stock looks for unmatched ones:
    /// bucket by bucket (`hashvalue & (nbuckets - 1)`), each chain newest
    /// first; after the first batch's, the NULL-keyed ones in input order.
    // matches src/backend/executor/nodeHash.c ExecScanHashTableForUnmatched
    // matches src/backend/executor/nodeHash.c ExecScanHashTableForUnmatched,
    // ExecParallelScanHashTableForUnmatched
    fn unmatched_order(&mut self) -> Vec<UnmatchedRef> {
        if !self.fill_inner() {
            return Vec::new();
        }
        if let Some(p) = &mut self.par {
            // (the participant's NULL-keyed rows went first)
            return match p.prep_unmatched() {
                true => {
                    let t = p.table.as_ref().unwrap();
                    let order = Tab::Shared(t).bucket_order();
                    order.into_iter().map(UnmatchedRef::Table).collect()
                }
                false => Vec::new(),
            };
        }
        let nulls = if self.curbatch == 0 {
            self.nulls.len()
        } else {
            0
        };
        (Tab::Own(&self.t).bucket_order().into_iter())
            .map(UnmatchedRef::Table)
            .chain((0..nulls).map(UnmatchedRef::Null))
            .collect()
    }

    pub fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        let fill_outer = self.fill_outer();
        if let Some(inner) = self.inner.take() {
            self.build(inner, cx)?;
            // An empty inner side: nothing to join unless outer rows are
            // kept.
            if self.t.total_tuples == 0 && self.nulls.is_empty() && !fill_outer {
                if let Some(p) = &mut self.par {
                    p.skip_to_run(cx)?;
                }
                return Ok(None);
            }
            if let Some(p) = &mut self.par {
                let (keys, outer, nulls) =
                    (&self.outer_keys, &mut self.outer, &mut self.outer_nulls);
                let lazy = self.lazy;
                p.partition_outer(cx, || {
                    while let Some(mut r) = outer.next(cx)? {
                        cx.check_cancel()?;
                        let h = hash_value(keys, &r, cx)?;
                        if lazy && (h.is_some() || fill_outer) {
                            outer.fill(cx, &mut r)?;
                        }
                        match h {
                            Some(h) => return Ok(Some((r, h))),
                            None if fill_outer => nulls.push(r),
                            None => {}
                        }
                    }
                    Ok(None)
                })?;
                // PHJ_BUILD_RUN: this participant's NULL-keyed rows, then
                // the batches
                let order = (0..self.outer_nulls.len()).map(UnmatchedRef::OuterNull);
                let order = order.chain((0..self.nulls.len()).map(UnmatchedRef::Null));
                self.tail = Some((order.collect(), 0));
            }
        }
        loop {
            if let Some((order, i)) = &mut self.tail {
                while *i < order.len() {
                    let u = order[*i];
                    *i += 1;
                    let tab = Tab::of(&self.t, &self.par);
                    let mut row = vec![None; self.outer_width];
                    match u {
                        UnmatchedRef::Table(j) if !tab.matched(j) => {
                            tab.append(j, &mut row, self.inner_cols.as_deref(), self.inner_width)
                        }
                        UnmatchedRef::Table(_) => continue,
                        UnmatchedRef::Null(j) => row.extend_from_slice(&self.nulls[j]),
                        UnmatchedRef::OuterNull(j) => {
                            let mut row = self.outer_nulls[j].clone();
                            row.extend(std::iter::repeat_n(None, self.inner_width));
                            if qual_n(&self.qual, &row, cx, 2)? {
                                return Ok(Some(row));
                            }
                            continue;
                        }
                    }
                    if qual_n(&self.qual, &row, cx, 2)? {
                        return Ok(Some(row));
                    }
                }
                self.tail = None;
                if !self.new_batch(cx)? {
                    return Ok(None);
                }
                continue;
            }
            if self.cur.is_none() {
                cx.check_cancel()?;
                let lazy = self.lazy && self.outer_from_plan();
                let Some((mut r, h)) = self.next_outer(cx)? else {
                    // end of the batch
                    self.tail = Some((self.unmatched_order(), 0));
                    continue;
                };
                let Some(h) = h else {
                    // a NULL key matches nothing
                    if lazy {
                        self.outer.fill(cx, &mut r)?;
                    }
                    let mut row = r;
                    row.extend(std::iter::repeat_n(None, self.inner_width));
                    if qual_n(&self.qual, &row, cx, 2)? {
                        return Ok(Some(row));
                    }
                    continue;
                };
                // (the current batch includes the skew buckets)
                let b = self.t.batch_of(h);
                if self.par.is_none() && b != self.curbatch && self.t.skew.bucket(h).is_none() {
                    if lazy {
                        self.outer.fill(cx, &mut r)?;
                    }
                    save(
                        &mut self.outer_files[b],
                        self.spill.as_ref().unwrap(),
                        h,
                        &r,
                    )?;
                    self.outer.recycle(r);
                    continue;
                }
                let tab = Tab::of(&self.t, &self.par);
                let first = tab.find(h, tab.head(h));
                if first == NONE && !fill_outer {
                    // no candidate, the usual outer row of a selective
                    // join: on to the next one
                    if r.capacity() > 0 {
                        self.outer.recycle(r);
                    }
                    continue;
                }
                self.cur = Some((r, h, first, false, lazy));
            }
            let (outer, h, pos, matched, lacks) = self.cur.as_mut().unwrap();
            loop {
                let tab = Tab::of(&self.t, &self.par);
                let j = tab.find(*h, *pos);
                if j == NONE {
                    break;
                }
                if *lacks {
                    *lacks = false;
                    self.outer.fill(cx, outer)?;
                }
                // The outer row's last candidate takes the outer row (no
                // clone of its values); the others get a copy in a
                // recycled buffer. Put back below when not returned.
                // With single_match every candidate may be the last: the
                // next is looked for only when this one doesn't match.
                let single = self.single_match;
                *pos = match single {
                    true => j,
                    false => tab.find(*h, tab.next(j)),
                };
                let last = single || *pos == NONE;
                let olen = outer.len();
                let mut row = match last {
                    true => std::mem::take(outer),
                    false => {
                        let mut r = std::mem::take(&mut self.spare);
                        r.clear();
                        r.extend_from_slice(outer);
                        r
                    }
                };
                row.reserve(self.inner_width);
                tab.append(j, &mut row, self.inner_cols.as_deref(), self.inner_width);
                let mut put_back = |row: Row| match last {
                    true => {
                        let mut row = row;
                        row.truncate(olen);
                        *outer = row;
                    }
                    false => self.spare = row,
                };
                if qual_n(&self.hashclauses, &row, cx, 0)? && qual_n(&self.joinqual, &row, cx, 1)? {
                    *matched = true;
                    // matches nodeHashjoin.c ExecHashJoinImpl HJ_SCAN_BUCKET
                    let seen = mark(&mut self.t, &self.par, j);
                    let jt = self.jointype;
                    if !(jt == JoinType::RightSemi && seen) {
                        // ExecHashJoinImpl: anti joins and single_match go
                        // on with the next outer row
                        if jt == JoinType::Anti || single {
                            *pos = NONE;
                        }
                        if !matches!(jt, JoinType::Anti | JoinType::RightAnti)
                            && qual_n(&self.qual, &row, cx, 2)?
                        {
                            return Ok(Some(row));
                        }
                    }
                }
                put_back(row);
                if *pos == j {
                    let tab = Tab::of(&self.t, &self.par);
                    *pos = tab.find(*h, tab.next(j));
                }
            }
            let (outer, _, _, matched, lacks) = self.cur.take().unwrap();
            if fill_outer && !matched {
                let mut row = outer;
                if lacks {
                    self.outer.fill(cx, &mut row)?;
                }
                row.extend(std::iter::repeat_n(None, self.inner_width));
                if qual_n(&self.qual, &row, cx, 2)? {
                    return Ok(Some(row));
                }
            } else if outer.capacity() > 0 {
                self.outer.recycle(outer);
            }
        }
    }

    /// Take back a row this join returned, done with: the buffer for the
    /// next joined row, or the outer side's.
    pub fn recycle(&mut self, r: Row) {
        match self.spare.capacity() {
            0 => self.spare = r,
            _ => self.outer.recycle(r),
        }
    }
}

/// What EXPLAIN ANALYZE shows of a hash table (`HashInstrumentation`).
#[derive(Debug, PartialEq)]
pub(super) struct Dims {
    pub buckets: usize,
    pub buckets_orig: usize,
    pub batches: usize,
    pub batches_orig: usize,
    pub peak: usize,
}

pub(super) const PTR: usize = 8;
pub(super) const HASH_CHUNK_SIZE: usize = 32 * 1024;
pub(super) const HASH_CHUNK_HEADER_SIZE: usize = 32;
pub(super) const HASH_CHUNK_THRESHOLD: usize = HASH_CHUNK_SIZE / 4;

/// The columns of inner row `r` the table keeps (at positions `cols`).
fn project(mut r: Row, cols: Option<&[usize]>) -> Row {
    match cols {
        Some(cols) => cols.iter().map(|&i| r[i].take()).collect(),
        None => r,
    }
}

/// `HJTUPLE_OVERHEAD + t_len` of a minimal tuple of `r`.
pub(super) fn hash_tuple_size(r: &[Option<types::Datum>], tys: &super::sort::RowTy) -> usize {
    16 + super::sort::mintuple_len_ty(r, tys)
}

/// `ExecHashGetBucketAndBatch`'s batch number.
pub(super) fn batch_of(h: u32, nbuckets: usize, nbatch: usize) -> usize {
    if nbatch > 1 {
        h.rotate_right(nbuckets.trailing_zeros()) as usize & (nbatch - 1)
    } else {
        0
    }
}
