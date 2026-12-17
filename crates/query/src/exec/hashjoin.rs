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
use super::{ExecCx, Node, init};
use crate::nodes::{Expr, Plan};
use crate::plan::cost::Params;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::JoinType;
/// Chains by hash value: the keys are already hashes, so FxHash, not SipHash.
type HashMap<K, V> = std::collections::HashMap<K, V, catalog::FastHash>;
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

/// A memory chunk of the table (`HashMemoryChunkData`): its rows and the
/// bytes they take.
struct Chunk {
    ids: Vec<usize>,
    used: usize,
    maxlen: usize,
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
    /// The rows in the order they were pushed onto their bucket chains,
    /// with their hash values, `HJTUPLE_OVERHEAD + t_len`, match flags.
    rows: Vec<Slot>,
    /// The batch's rows read back from its file, as written (stock's
    /// minimal tuples in dense chunks): decoded when first matched,
    /// freed all at once when the batch ends.
    arena: Vec<u8>,
    hashes: Vec<u32>,
    sizes: Vec<usize>,
    matched: Vec<bool>,
    /// Hash value → its rows, oldest first (a chain read from its end is
    /// stock's bucket chain for that hash value).
    chains: HashMap<u32, Vec<usize>>,
    /// The chunks, the newest (`hashtable->chunks`) last.
    chunks: Vec<Chunk>,
    skew: Skew,
}

/// A row of the table: decoded, or a record in [`Table::arena`] (start,
/// length) not decoded yet.
enum Slot {
    Row(Row),
    Enc(usize, usize),
}

/// Marks a row id as one of [`Skew::rows`].
const SKEW_ID: usize = 1 << (usize::BITS - 1);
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
    /// hash value, row ids (oldest first, each `| SKEW_ID`).
    buckets: Vec<(usize, u32, Vec<usize>)>,
    rows: Vec<Row>,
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

    /// `dense_alloc` of row `id`.
    fn dense_alloc(&mut self, id: usize, size: usize) {
        let size = size.div_ceil(8) * 8;
        if size > HASH_CHUNK_THRESHOLD {
            let c = Chunk {
                ids: vec![id],
                used: size,
                maxlen: size,
            };
            // after the current chunk, keeping its free space
            let at = self.chunks.len().saturating_sub(1);
            self.chunks.insert(at, c);
            return;
        }
        match self.chunks.last_mut() {
            Some(c) if c.maxlen - c.used >= size => {
                c.used += size;
                c.ids.push(id);
            }
            _ => self.chunks.push(Chunk {
                ids: vec![id],
                used: size,
                maxlen: HASH_CHUNK_SIZE,
            }),
        }
    }

    /// Put a row into the table (the in-memory half of
    /// `ExecHashTableInsert`, the copy loop of `ExecHashIncreaseNumBatches`).
    fn push(&mut self, row: Slot, h: u32, size: usize) {
        let id = self.rows.len();
        self.dense_alloc(id, size);
        self.chains.entry(h).or_default().push(id);
        self.rows.push(row);
        self.hashes.push(h);
        self.sizes.push(size);
        self.matched.push(false);
    }

    /// The rows in chunk order (newest chunk first, each in allocation
    /// order), taking them out of the table (the arena stays: rows put
    /// back still point into it).
    fn walk(&mut self) -> Vec<(Slot, u32, usize)> {
        let order: Vec<usize> = (self.chunks.iter().rev())
            .flat_map(|c| c.ids.iter().copied())
            .collect();
        let mut rows: Vec<Option<Slot>> = std::mem::take(&mut self.rows)
            .into_iter()
            .map(Some)
            .collect();
        let out = (order.into_iter())
            .map(|i| (rows[i].take().unwrap(), self.hashes[i], self.sizes[i]))
            .collect();
        self.clear();
        out
    }

    /// Decode row `j` if it is still a record in the arena.
    fn materialize(&mut self, j: usize) {
        if let Slot::Enc(at, n) = self.rows[j] {
            self.rows[j] =
                Slot::Row(spill::decode_row::<INNER_PREFIX>(&self.arena[at + 4..at + n]).1);
        }
    }

    /// `ExecHashTableReset`: empty for the next batch.
    fn reset(&mut self) {
        self.clear();
        self.arena.clear();
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.hashes.clear();
        self.sizes.clear();
        self.matched.clear();
        self.chains.clear();
        self.chunks.clear();
        self.space_used = 0;
    }

    /// `ExecHashIncreaseNumBuckets`: relink the chains for the new bucket
    /// count, walking the chunks (the chunks stay as they are).
    fn increase_buckets(&mut self) {
        if self.nbuckets == self.nbuckets_optimal {
            return;
        }
        self.nbuckets = self.nbuckets_optimal;
        let order: Vec<usize> = (self.chunks.iter().rev())
            .flat_map(|c| c.ids.iter().copied())
            .collect();
        let mut new_id = vec![0; self.rows.len()];
        for (n, &i) in order.iter().enumerate() {
            new_id[i] = n;
        }
        let mut rows: Vec<Option<Slot>> = std::mem::take(&mut self.rows)
            .into_iter()
            .map(Some)
            .collect();
        let (hashes, sizes) = (
            std::mem::take(&mut self.hashes),
            std::mem::take(&mut self.sizes),
        );
        self.chains.clear();
        for &i in &order {
            self.chains.entry(hashes[i]).or_default().push(new_id[i]);
            self.rows.push(rows[i].take().unwrap());
            self.hashes.push(hashes[i]);
            self.sizes.push(sizes[i]);
        }
        for c in &mut self.chunks {
            c.ids.iter_mut().for_each(|i| *i = new_id[*i]);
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
            s.buckets.push((slot, h, Vec::new()));
            s.used += SKEW_BUCKET_OVERHEAD;
            self.space_used += SKEW_BUCKET_OVERHEAD;
            self.space_peak = self.space_peak.max(self.space_used);
        }
        Ok(())
    }
}

pub struct HashJoin {
    jointype: JoinType,
    outer: Node,
    inner: Option<Node>,
    /// Where the Hash node's statistics go.
    hash_key: usize,
    /// Per hash clause: the outer key, the inner key, their hash functions.
    outer_keys: Vec<(ExprState, Support)>,
    inner_keys: Vec<(ExprState, Support)>,
    hashclauses: Vec<ExprState>,
    joinqual: Vec<ExprState>,
    qual: Vec<ExprState>,
    outer_width: usize,
    inner_width: usize,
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
    /// The current outer row, its hash value, how many of its chain's
    /// rows are left to look at (from the end), and whether it matched.
    cur: Option<(Row, u32, usize, bool)>,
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
}

/// A row [`HashJoin`] returns unmatched: in the table, or NULL-keyed.
#[derive(Clone, Copy)]
enum UnmatchedRef {
    Table(usize),
    Null(usize),
    OuterNull(usize),
}

/// The table [`HashJoin`] probes: its own, or the shared one's current
/// batch.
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

    /// The rows of hash value `h`: its skew bucket's if it has one
    /// (`ExecScanHashBucket`).
    fn chain(&self, h: u32) -> &'t [usize] {
        let c = match self {
            Tab::Own(t) => match t.skew.bucket(h) {
                Some(b) => return &t.skew.buckets[b].2,
                None => t.chains.get(&h),
            },
            Tab::Shared(t) => t.chains.get(&h),
        };
        c.map_or(&[], |c| c.as_slice())
    }

    fn row(&self, j: usize) -> &'t Row {
        match self {
            Tab::Own(t) if j & SKEW_ID != 0 => &t.skew.rows[j ^ SKEW_ID],
            Tab::Own(t) => match &t.rows[j] {
                Slot::Row(r) => r,
                Slot::Enc(..) => unreachable!("hash join row read before it was decoded"),
            },
            Tab::Shared(t) => &t.rows[j],
        }
    }

    fn matched(&self, j: usize) -> bool {
        match self {
            Tab::Own(t) if j & SKEW_ID != 0 => t.skew.matched[j ^ SKEW_ID],
            Tab::Own(t) => t.matched[j],
            Tab::Shared(t) => t.matched[j].load(std::sync::atomic::Ordering::Relaxed),
        }
    }
}

/// Set row `j`'s match flag: whether it was set already.
fn mark(t: &mut Table, par: &Option<phj::Part>, j: usize) -> bool {
    match par.as_ref().and_then(|p| p.table.as_deref()) {
        Some(s) => s.matched[j].swap(true, std::sync::atomic::Ordering::Relaxed),
        None if j & SKEW_ID != 0 => std::mem::replace(&mut t.skew.matched[j ^ SKEW_ID], true),
        None => std::mem::replace(&mut t.matched[j], true),
    }
}

/// Rows of hash values `hashes` in the order stock scans buckets
/// (`hashvalue & (nbuckets - 1)`), each chain newest first.
fn bucket_order(hashes: &[u32], nbuckets: usize) -> impl Iterator<Item = usize> {
    let nb = nbuckets as u64 - 1;
    let mut keyed: Vec<(u64, std::cmp::Reverse<usize>)> = (hashes.iter().enumerate())
        .map(|(i, &h)| (h as u64 & nb, std::cmp::Reverse(i)))
        .collect();
    keyed.sort_unstable();
    keyed.into_iter().map(|(_, i)| i.0)
}

/// `ExecHashGetHashValue`: the combined hash of `keys` over `row`, `None`
/// if one is NULL.
fn hash_value(
    keys: &[(ExprState, Support)],
    row: &[Option<types::Datum>],
    cx: &ExecCx,
) -> Result<Option<u32>> {
    let mut h: u32 = 0;
    for (e, f) in keys {
        let Some(v) = e.eval(row, cx, None)? else {
            return Ok(None);
        };
        h = h.rotate_left(1) ^ f.call(std::slice::from_ref(&v))?.as_i32() as u32;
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

/// [`save`] of an inner row, a record of `arena` as it is.
fn save_inner(
    file: &mut Option<BufFile>,
    spill: &Spill,
    arena: &[u8],
    (row, h, size): (&Slot, u32, usize),
) -> Result<()> {
    if file.is_none() {
        *file = Some(spill.file()?);
    }
    let f = file.as_mut().unwrap();
    match row {
        Slot::Row(r) => {
            let mut p = [0; INNER_PREFIX];
            p[..4].copy_from_slice(&h.to_le_bytes());
            p[4..].copy_from_slice(&(size as u32).to_le_bytes());
            spill::write_row(f, &p, r)
        }
        Slot::Enc(at, n) => f.write(&arena[*at..at + n]),
    }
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
            ..
        } = plan
        else {
            unreachable!()
        };
        let cat = cx.io.cat;
        let hash_plan: &Plan = inner;
        let (inner, size, skew_col): (&Plan, _, _) = match &**inner {
            Plan::Hash {
                child,
                parallel,
                rows,
                width,
                workers,
                skew,
            } => (child, (*parallel, *rows, *width, *workers), *skew),
            other => (other, (false, 0.0, 0, 0), None),
        };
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
            outer_keys.push((compile(cat, &op.args[0], &ol)?, f(lf)?));
            inner_keys.push((compile(cat, &op.args[1], &il)?, f(rf)?));
        }
        // ExecHashTableCreate
        let mut spill = Spill::new(cx)?;
        let par = match cx.shared(hash_plan) {
            Some(super::parallel::Shared::Hash(h)) => Some(h),
            // a Parallel Hash the leader runs alone
            _ if size.0 => Some(Default::default()),
            _ => None,
        }
        .map(|sh| phj::Part::new(sh, spill.take()));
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
            rows: Vec::new(),
            arena: Vec::new(),
            hashes: Vec::new(),
            sizes: Vec::new(),
            matched: Vec::new(),
            chains: HashMap::default(),
            chunks: Vec::new(),
            skew: Skew {
                allowed: space_allowed * 2 / 100,
                ..Skew::default()
            },
        };
        // (in a one-batch join there's no point in it)
        if let Some((relid, attno, inh)) = skew_col
            && nbatch > 1
            && par.is_none()
        {
            t.build_skew(cat, relid, attno, inh, skew_mcvs, &outer_keys[0].1)?;
        }
        Ok(HashJoin {
            jointype: *jointype,
            outer: init(cx, outer)?,
            inner: Some(init(cx, hash_plan)?),
            hash_key: cx.instr.as_ref().map_or(0, |i| i.resolve(hash_plan)),
            outer_keys,
            inner_keys,
            hashclauses: quals(hashclauses, &jl)?,
            joinqual: quals(joinqual, &jl)?,
            qual: quals(qual, &jl)?,
            outer_width: outer.layout().len(),
            inner_width: inner.layout().len(),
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

    /// `ExecHashTableInsert`: into the table if the row is of the current
    /// batch (more batches if that overfills it), else into its batch's
    /// file.
    // matches src/backend/executor/nodeHash.c ExecHashTableInsert
    fn insert(&mut self, row: Slot, h: u32, size: usize) -> Result<()> {
        let b = self.t.batch_of(h);
        if b != self.curbatch {
            let t = &mut self.t;
            let spill = self.spill.as_ref().unwrap();
            save_inner(&mut self.inner_files[b], spill, &t.arena, (&row, h, size))?;
            // (a record just read back that goes to a later batch's file)
            if let Slot::Enc(at, n) = row
                && at + n == t.arena.len()
            {
                t.arena.truncate(at);
            }
            return Ok(());
        }
        self.t.push(row, h, size);
        let t = &mut self.t;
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
        let size = hash_tuple_size(&row);
        let t = &mut self.t;
        let s = &mut t.skew;
        s.buckets[b].2.push(s.rows.len() | SKEW_ID);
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
        let (slot, h, ids) = self.t.skew.buckets.pop().unwrap();
        self.t.skew.slots[slot] = None;
        let b = self.t.batch_of(h);
        for id in ids.into_iter().rev() {
            let s = &mut self.t.skew;
            let (row, size) = (
                std::mem::take(&mut s.rows[id ^ SKEW_ID]),
                s.sizes[id ^ SKEW_ID],
            );
            s.used -= size;
            s.tuples -= 1;
            if b == self.curbatch {
                self.t.push(Slot::Row(row), h, size);
            } else {
                let spill = self.spill.as_ref().unwrap();
                let row = Slot::Row(row);
                save_inner(&mut self.inner_files[b], spill, &[], (&row, h, size))?;
                self.t.space_used -= size;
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
    /// table's rows of later batches out to their files; give up on more
    /// batches if that moved all or none.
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
        let (used, peak) = (t.space_used, t.space_peak);
        let all = t.walk();
        let (ninmemory, mut nfreed) = (all.len(), 0);
        self.t.space_used = used;
        self.t.space_peak = peak;
        for (row, h, size) in all {
            let b = self.t.batch_of(h);
            if b == self.curbatch {
                self.t.push(row, h, size);
            } else {
                let spill = self.spill.as_ref().unwrap();
                save_inner(
                    &mut self.inner_files[b],
                    spill,
                    &self.t.arena,
                    (&row, h, size),
                )?;
                self.t.space_used -= size;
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
            let dims = (self.size.1, self.size.2, self.size.3);
            p.build(cx, dims, self.useskew, || {
                while let Some(r) = inner.next(cx)? {
                    cx.check_cancel()?;
                    match hash_value(keys, &r, cx)? {
                        Some(h) => return Ok(Some((r, h))),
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
                    match self.t.skew.bucket(h) {
                        Some(b) => self.skew_insert(r, b)?,
                        None => {
                            let size = hash_tuple_size(&r);
                            self.insert(Slot::Row(r), h, size)?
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
                if !spill::read_record(&mut f, &mut self.t.arena)? {
                    break;
                }
                cx.check_cancel()?;
                let r = &self.t.arena[at + 4..];
                let h = u32::from_le_bytes(r[..4].try_into().unwrap());
                let size = u32::from_le_bytes(r[4..8].try_into().unwrap()) as usize;
                let n = self.t.arena.len() - at;
                self.insert(Slot::Enc(at, n), h, size)?;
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
        let from_plan = match &self.par {
            Some(p) => p.nbatch == 1,
            None => self.curbatch == 0,
        };
        if from_plan {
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
                    (bucket_order(&t.hashes, t.nbuckets).map(UnmatchedRef::Table)).collect()
                }
                false => Vec::new(),
            };
        }
        let nulls = if self.curbatch == 0 {
            self.nulls.len()
        } else {
            0
        };
        let skew = (self.t.skew.buckets.iter()).flat_map(|b| b.2.iter().rev().copied());
        (bucket_order(&self.t.hashes, self.t.nbuckets).chain(skew))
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
                p.partition_outer(cx, || {
                    while let Some(r) = outer.next(cx)? {
                        cx.check_cancel()?;
                        match hash_value(keys, &r, cx)? {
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
                    if let UnmatchedRef::Table(j) = u
                        && self.par.is_none()
                        && j & SKEW_ID == 0
                    {
                        self.t.materialize(j);
                    }
                    let tab = Tab::of(&self.t, &self.par);
                    let inner = match u {
                        UnmatchedRef::Table(j) if !tab.matched(j) => tab.row(j),
                        UnmatchedRef::Table(_) => continue,
                        UnmatchedRef::Null(j) => &self.nulls[j],
                        UnmatchedRef::OuterNull(j) => {
                            let mut row = self.outer_nulls[j].clone();
                            row.extend(std::iter::repeat_n(None, self.inner_width));
                            if qual_n(&self.qual, &row, cx, 2)? {
                                return Ok(Some(row));
                            }
                            continue;
                        }
                    };
                    let mut row = vec![None; self.outer_width];
                    row.extend(inner.iter().cloned());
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
                let Some((r, h)) = self.next_outer(cx)? else {
                    // end of the batch
                    self.tail = Some((self.unmatched_order(), 0));
                    continue;
                };
                let Some(h) = h else {
                    // a NULL key matches nothing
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
                    save(
                        &mut self.outer_files[b],
                        self.spill.as_ref().unwrap(),
                        h,
                        &r,
                    )?;
                    continue;
                }
                let n = Tab::of(&self.t, &self.par).chain(h).len();
                self.cur = Some((r, h, n, false));
            }
            let (outer, h, left, matched) = self.cur.as_mut().unwrap();
            while *left > 0 {
                *left -= 1;
                let j = Tab::of(&self.t, &self.par).chain(*h)[*left];
                if self.par.is_none() && j & SKEW_ID == 0 {
                    self.t.materialize(j);
                }
                let tab = Tab::of(&self.t, &self.par);
                let inner = tab.row(j);
                // (one allocation of the joined width, not a clone that regrows)
                let mut row = Vec::with_capacity(outer.len() + inner.len());
                row.extend_from_slice(outer);
                row.extend_from_slice(inner);
                if qual_n(&self.hashclauses, &row, cx, 0)? && qual_n(&self.joinqual, &row, cx, 1)? {
                    *matched = true;
                    // matches nodeHashjoin.c ExecHashJoinImpl HJ_SCAN_BUCKET
                    let seen = mark(&mut self.t, &self.par, j);
                    match self.jointype {
                        JoinType::RightSemi if seen => continue,
                        JoinType::Anti => {
                            *left = 0;
                            continue;
                        }
                        JoinType::RightAnti => continue,
                        JoinType::Semi => *left = 0,
                        _ => {}
                    }
                    if qual_n(&self.qual, &row, cx, 2)? {
                        return Ok(Some(row));
                    }
                }
            }
            let (outer, _, _, matched) = self.cur.take().unwrap();
            if fill_outer && !matched {
                let mut row = outer;
                row.extend(std::iter::repeat_n(None, self.inner_width));
                if qual_n(&self.qual, &row, cx, 2)? {
                    return Ok(Some(row));
                }
            }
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

/// `HJTUPLE_OVERHEAD + t_len` of a minimal tuple of `r`.
pub(super) fn hash_tuple_size(r: &[Option<types::Datum>]) -> usize {
    16 + super::sort::mintuple_len(r)
}

/// `ExecHashGetBucketAndBatch`'s batch number.
pub(super) fn batch_of(h: u32, nbuckets: usize, nbatch: usize) -> usize {
    if nbatch > 1 {
        h.rotate_right(nbuckets.trailing_zeros()) as usize & (nbatch - 1)
    } else {
        0
    }
}
