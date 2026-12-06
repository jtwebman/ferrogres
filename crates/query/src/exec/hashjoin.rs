//! Hash join (src/backend/executor/nodeHashjoin.c, nodeHash.c): the inner
//! side is read into an in-memory hash table on the inner keys of the
//! hash clauses, then each outer row probes it.
//!
//! The hash functions are the hash support procedures (`HASHSTANDARD_PROC`)
//! of the join operators' hash opfamilies, combined like
//! `ExecHashGetHashValue`. A bucket's rows come back newest first, as in
//! stock's bucket chains, so one outer row's matches have stock's order.
//!
//! ponytail: one batch, whatever the size (no spilling to disk), and
//! the hash operators are taken to be strict (NULL keys never match).
//! RIGHT/FULL joins return the unmatched inner rows in stock's bucket
//! order (`ExecScanHashTableForUnmatched`), then those with a NULL key.

use super::expr::{ExprState, Layout, Row, compile, layout_of, qual_n};
use super::{ExecCx, Node, init};
use crate::nodes::{Expr, Plan};
use crate::plan::cost::Params;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::JoinType;
use std::collections::HashMap;
use storage::Oid;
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
    /// The inner rows; `table` maps a hash value to its rows (oldest
    /// first). Rows with a NULL key are kept only to be returned unmatched.
    rows: Vec<Row>,
    table: HashMap<u32, Vec<usize>>,
    matched: Vec<bool>,
    /// The current outer row, its candidates left (popped from the end)
    /// and whether it matched.
    cur: Option<(Row, Vec<usize>, bool)>,
    /// Per inner row: its hash value (`None`: a NULL key).
    hashes: Vec<Option<u32>>,
    /// Returning unmatched inner rows (RIGHT/FULL): the rows in stock's
    /// scan order, and the next one.
    tail: Option<(Vec<usize>, usize)>,
    /// The Hash node's estimate: parallel, rows, width, other workers.
    size: (bool, f64, i32, u32),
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
        let (inner, size): (&Plan, _) = match &**inner {
            Plan::Hash {
                child,
                parallel,
                rows,
                width,
                workers,
            } => (child, (*parallel, *rows, *width, *workers)),
            other => (other, (false, 0.0, 0, 0)),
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
            rows: Vec::new(),
            table: HashMap::new(),
            matched: Vec::new(),
            cur: None,
            hashes: Vec::new(),
            tail: None,
            size,
        })
    }

    /// `MultiExecHash`: read the inner side into the table.
    fn build(&mut self, mut inner: Node, cx: &ExecCx<'a>) -> Result<()> {
        let keep_nulls = matches!(
            self.jointype,
            JoinType::Right | JoinType::Full | JoinType::RightAnti
        );
        while let Some(r) = inner.next(cx)? {
            cx.check_cancel()?;
            let h = hash_value(&self.inner_keys, &r, cx)?;
            match h {
                Some(h) => self.table.entry(h).or_default().push(self.rows.len()),
                None if keep_nulls => {}
                None => continue,
            }
            self.hashes.push(h);
            self.rows.push(r);
        }
        self.matched = vec![false; self.rows.len()];
        if let Some(i) = &cx.instr {
            let tuples: Vec<(u32, usize)> = (self.hashes.iter().zip(&self.rows))
                .filter_map(|(h, r)| Some(((*h)?, hash_tuple_size(r))))
                .collect();
            let cp = (cx.io.env.as_ref())
                .map_or_else(Params::default, |e| Params::from_guc(&e.guc.guc()));
            let (parallel, rows, width, workers) = self.size;
            let d = if parallel {
                parallel_dims(&cp, rows, width, workers, &tuples)
            } else {
                private_dims(&cp, rows, width, &tuples)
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
        Ok(())
    }

    /// The inner rows in the order stock looks for unmatched ones: bucket
    /// by bucket (`hashvalue & (nbuckets - 1)`, nbuckets as
    /// `ExecChooseHashTableSize` and the growth while loading make it for
    /// one batch), each bucket's newest first; then the NULL-keyed ones
    /// (`null_tuple_store`) in input order.
    // matches src/backend/executor/nodeHash.c ExecScanHashTableForUnmatched
    fn unmatched_order(&self, fill_inner: bool) -> Vec<usize> {
        if !fill_inner {
            return Vec::new();
        }
        let nb = (self.rows.len() as u64).next_power_of_two().max(1024) - 1;
        let mut keyed: Vec<(u64, std::cmp::Reverse<usize>)> = (self.hashes.iter().enumerate())
            .filter_map(|(i, h)| h.map(|h| (h as u64 & nb, std::cmp::Reverse(i))))
            .collect();
        keyed.sort_unstable();
        (keyed.into_iter().map(|(_, i)| i.0))
            .chain((0..self.rows.len()).filter(|&i| self.hashes[i].is_none()))
            .collect()
    }

    pub fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        let fill_inner = matches!(
            self.jointype,
            JoinType::Right | JoinType::Full | JoinType::RightAnti
        );
        let fill_outer = matches!(
            self.jointype,
            JoinType::Left | JoinType::Full | JoinType::Anti
        );
        if let Some(inner) = self.inner.take() {
            self.build(inner, cx)?;
            // An empty inner side: nothing to join unless outer rows are
            // kept.
            if self.rows.is_empty() && !fill_outer {
                self.tail = Some((Vec::new(), 0));
            }
        }
        loop {
            if let Some((order, i)) = &mut self.tail {
                while *i < order.len() {
                    let j = order[*i];
                    *i += 1;
                    if fill_inner && !self.matched[j] {
                        let mut row = vec![None; self.outer_width];
                        row.extend(self.rows[j].iter().cloned());
                        if qual_n(&self.qual, &row, cx, 2)? {
                            return Ok(Some(row));
                        }
                    }
                }
                return Ok(None);
            }
            if self.cur.is_none() {
                let Some(r) = self.outer.next(cx)? else {
                    self.tail = Some((self.unmatched_order(fill_inner), 0));
                    continue;
                };
                let cands = match hash_value(&self.outer_keys, &r, cx)? {
                    Some(h) => self.table.get(&h).cloned().unwrap_or_default(),
                    None => Vec::new(),
                };
                self.cur = Some((r, cands, false));
            }
            let (outer, cands, matched) = self.cur.as_mut().unwrap();
            while let Some(j) = cands.pop() {
                cx.check_cancel()?;
                let mut row = outer.clone();
                row.extend(self.rows[j].iter().cloned());
                if qual_n(&self.hashclauses, &row, cx, 0)? && qual_n(&self.joinqual, &row, cx, 1)? {
                    *matched = true;
                    // matches nodeHashjoin.c ExecHashJoinImpl HJ_SCAN_BUCKET
                    let seen = std::mem::replace(&mut self.matched[j], true);
                    match self.jointype {
                        JoinType::RightSemi if seen => continue,
                        JoinType::Anti => {
                            cands.clear();
                            continue;
                        }
                        JoinType::RightAnti => continue,
                        JoinType::Semi => cands.clear(),
                        _ => {}
                    }
                    if qual_n(&self.qual, &row, cx, 2)? {
                        return Ok(Some(row));
                    }
                }
            }
            let (outer, _, matched) = self.cur.take().unwrap();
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
struct Dims {
    buckets: usize,
    buckets_orig: usize,
    batches: usize,
    batches_orig: usize,
    peak: usize,
}

const PTR: usize = 8;
const HASH_CHUNK_SIZE: usize = 32 * 1024;
const HASH_CHUNK_HEADER_SIZE: usize = 32;
const HASH_CHUNK_THRESHOLD: usize = HASH_CHUNK_SIZE / 4;

/// `HJTUPLE_OVERHEAD + t_len` of a minimal tuple of `r`, roughly: a
/// MAXALIGNed header, by-value columns as 8 bytes, others their bytes
/// (a TOAST pointer 18).
fn hash_tuple_size(r: &[Option<types::Datum>]) -> usize {
    let data: usize = (r.iter().flatten())
        .map(|d| match d {
            types::Datum::ByVal(_) => 8,
            types::Datum::Toasted(_) => 18,
            b => b.as_bytes().len(),
        })
        .sum();
    16 + 16 + data
}

/// `ExecHashGetBucketAndBatch`'s batch number.
fn batch_of(h: u32, nbuckets: usize, nbatch: usize) -> usize {
    if nbatch > 1 {
        h.rotate_right(nbuckets.trailing_zeros()) as usize & (nbatch - 1)
    } else {
        0
    }
}

/// The memory accounting of a private hash table's build over the inner
/// rows' (hash value, size): the batch count grows while batch 0 passes
/// `space_allowed`, until rebatching moves all or none of its rows.
/// ponytail: the join itself stays one in-memory batch, and batches past
/// 0 are taken to fit (they do unless the keys are skewed).
// matches src/backend/executor/nodeHash.c MultiExecPrivateHash,
// ExecHashTableInsert, ExecHashIncreaseBatchSize, ExecHashIncreaseNumBatches
fn private_dims(cp: &Params, rows: f64, width: i32, tuples: &[(u32, usize)]) -> Dims {
    let (buckets_orig, batches_orig, mut allowed) = cp.hash_table_dims(rows, width, None);
    let (mut nbuckets, mut optimal, mut nbatch) = (buckets_orig, buckets_orig, batches_orig);
    let (mut grow, mut used, mut peak) = (true, 0usize, 0usize);
    let mut mem: Vec<(u32, usize)> = Vec::new();
    for (total, &(h, size)) in tuples.iter().enumerate() {
        if batch_of(h, nbuckets, nbatch) != 0 {
            continue;
        }
        mem.push((h, size));
        if nbatch == 1 && total > optimal {
            optimal *= 2;
        }
        used += size;
        peak = peak.max(used);
        if !grow || used + optimal * PTR <= allowed {
            continue;
        }
        if allowed <= nbatch * 2 * storage::BLCKSZ {
            allowed *= 2;
            continue;
        }
        nbatch *= 2;
        nbuckets = optimal;
        let n = mem.len();
        let (keep, gone): (Vec<_>, Vec<_>) =
            (mem.into_iter()).partition(|&(h, _)| batch_of(h, nbuckets, nbatch) == 0);
        used -= gone.iter().map(|g| g.1).sum::<usize>();
        mem = keep;
        if gone.is_empty() || gone.len() == n {
            grow = false;
        }
    }
    nbuckets = nbuckets.max(optimal);
    Dims {
        buckets: nbuckets,
        buckets_orig,
        batches: nbatch,
        batches_orig,
        peak: peak.max(used + nbuckets * PTR),
    }
}

/// A Parallel Hash batch: batch 0's chunk bytes, the others'
/// `estimated_size`; its rows, those it had before repartitioning
/// (`old_ntuples`), whether it ran out of room, has a chunk yet, and
/// bytes preallocated.
#[derive(Clone, Default)]
struct PBatch {
    size: usize,
    ntuples: usize,
    old_ntuples: usize,
    exhausted: bool,
    one_chunk: bool,
    prealloc: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Growth {
    Ok,
    NeedBatches,
    NeedBuckets,
    Disabled,
}

/// Batch 0 takes a new chunk for a tuple of `size` (`free`: the room
/// left in the current one).
fn new_chunk(b: &mut PBatch, free: &mut usize, size: usize) {
    if size > HASH_CHUNK_THRESHOLD {
        b.size += size + HASH_CHUNK_HEADER_SIZE;
    } else {
        b.size += HASH_CHUNK_SIZE;
        *free = HASH_CHUNK_SIZE - HASH_CHUNK_HEADER_SIZE - size;
    }
    b.one_chunk = true;
}

/// A Parallel Hash's build, run as one participant of `workers + 1`:
/// first the combined hash_mem of all of them; past it, two batches per
/// participant, then doubling while a batch would not fit, until one
/// batch gets all of its parent's rows (extreme skew).
// matches src/backend/executor/nodeHash.c MultiExecParallelHash,
// ExecParallelHashTableInsert, ExecParallelHashTupleAlloc,
// ExecParallelHashTuplePrealloc, ExecParallelHashIncreaseNumBatches
fn parallel_dims(
    cp: &Params,
    rows: f64,
    width: i32,
    workers: u32,
    tuples: &[(u32, usize)],
) -> Dims {
    let (buckets_orig, batches_orig, mut allowed) = cp.hash_table_dims(rows, width, Some(workers));
    let (mut nbuckets, mut nbatch) = (buckets_orig, batches_orig);
    let mut batches = vec![PBatch::default(); nbatch];
    let mut growth = Growth::Ok;
    let mut free = 0usize;
    let mut seen: Vec<(u32, usize)> = Vec::new();
    for &(h, size) in tuples {
        let size = size.div_ceil(8) * 8;
        loop {
            let b = batch_of(h, nbuckets, nbatch);
            // the fast paths: room in this participant's chunk or preallocation
            if b == 0 && size <= HASH_CHUNK_THRESHOLD && free >= size {
                free -= size;
                batches[0].ntuples += 1;
                break;
            }
            if b != 0 && batches[b].prealloc >= size {
                batches[b].prealloc -= size;
                batches[b].ntuples += 1;
                break;
            }
            match growth {
                Growth::NeedBuckets => {
                    nbuckets *= 2;
                    growth = Growth::Ok;
                    free = 0;
                    continue;
                }
                Growth::NeedBatches => {
                    free = 0;
                    let (old_n, old_buckets) = (nbatch, nbuckets);
                    let old = std::mem::take(&mut batches);
                    if old_n == 1 {
                        allowed = cp.hash_mem() as usize;
                        nbatch = ((workers as usize + 1) * 2).next_power_of_two();
                        let t = (old[0].ntuples * 2).div_ceil(nbatch);
                        nbuckets = t.max(1024).next_power_of_two();
                    } else {
                        nbatch = old_n * 2;
                    }
                    batches = vec![PBatch::default(); nbatch];
                    // ExecParallelHashRepartitionFirst, ...Rest
                    for &(h2, s2) in &seen {
                        let from = batch_of(h2, old_buckets, old_n);
                        let to = batch_of(h2, nbuckets, nbatch);
                        if to != 0 {
                            batches[to].size += s2;
                        } else if s2 <= HASH_CHUNK_THRESHOLD && free >= s2 {
                            free -= s2;
                        } else {
                            new_chunk(&mut batches[0], &mut free, s2);
                        }
                        batches[from].old_ntuples += 1;
                        batches[to].ntuples += 1;
                    }
                    let (mut exhausted, mut skew) = (false, false);
                    for (i, bt) in batches.iter().enumerate() {
                        let over = i != 0 && bt.size > allowed;
                        exhausted |= bt.exhausted || over;
                        let parent = i % old_n;
                        if (old[parent].exhausted || over)
                            && bt.ntuples == batches[parent].old_ntuples
                        {
                            skew = true;
                        }
                    }
                    growth = if skew {
                        Growth::Disabled
                    } else if exhausted {
                        Growth::NeedBatches
                    } else {
                        Growth::Ok
                    };
                    continue;
                }
                _ => {}
            }
            if b != 0 {
                let want = size.max(HASH_CHUNK_SIZE - HASH_CHUNK_HEADER_SIZE);
                let bt = &mut batches[b];
                if growth != Growth::Disabled
                    && bt.one_chunk
                    && bt.size + want + HASH_CHUNK_HEADER_SIZE > allowed
                {
                    bt.exhausted = true;
                    growth = Growth::NeedBatches;
                    continue;
                }
                bt.one_chunk = true;
                bt.size += want + HASH_CHUNK_HEADER_SIZE;
                bt.prealloc = want;
                continue;
            }
            if growth != Growth::Disabled {
                let chunk = if size > HASH_CHUNK_THRESHOLD {
                    size + HASH_CHUNK_HEADER_SIZE
                } else {
                    HASH_CHUNK_SIZE
                };
                if batches[0].one_chunk && batches[0].size + chunk > allowed {
                    batches[0].exhausted = true;
                    growth = Growth::NeedBatches;
                    continue;
                }
                if nbatch == 1 && batches[0].ntuples + 1 > nbuckets {
                    growth = Growth::NeedBuckets;
                    continue;
                }
            }
            new_chunk(&mut batches[0], &mut free, size);
            batches[0].ntuples += 1;
            break;
        }
        seen.push((h, size));
    }
    let biggest = batches.iter().map(|b| b.size).max().unwrap_or(0);
    Dims {
        buckets: nbuckets,
        buckets_orig,
        batches: nbatch,
        batches_orig,
        peak: biggest + nbuckets * PTR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(work_mem_kb: f64) -> Params {
        Params {
            work_mem: work_mem_kb,
            hash_mem_multiplier: 1.0,
            ..Params::default()
        }
    }

    /// join_hash's cases: 20000 int keys (well spread hash values), or
    /// 20000 rows of one key.
    #[test]
    fn batches_as_join_hash_expects() {
        let spread: Vec<(u32, usize)> = (0..20000u32)
            .map(|i| (i.wrapping_mul(0x9e37_79b9), 40))
            .collect();
        let same: Vec<(u32, usize)> = (0..20000).map(|_| (0x1234_5678, 72)).collect();
        // planned right: several batches, no growth
        let d = private_dims(&p(128.0), 20000.0, 4, &spread);
        assert!(d.batches_orig > 1 && d.batches == d.batches_orig, "{d:?}");
        let d = parallel_dims(&p(192.0), 20000.0, 4, 2, &spread);
        assert!(d.batches_orig > 1 && d.batches == d.batches_orig, "{d:?}");
        // underestimated: one batch planned, grows
        let d = private_dims(&p(128.0), 1000.0, 4, &spread);
        assert!(d.batches_orig == 1 && d.batches > 1, "{d:?}");
        let d = parallel_dims(&p(192.0), 1000.0, 4, 1, &spread);
        assert!(d.batches_orig == 1 && d.batches > 1, "{d:?}");
        // skewed: grows once, then gives up
        assert_eq!(private_dims(&p(128.0), 2.0, 38, &same).batches, 2);
        assert_eq!(parallel_dims(&p(128.0), 2.0, 38, 1, &same).batches, 4);
        // fits
        let d = private_dims(&p(4096.0), 20000.0, 4, &spread);
        assert_eq!((d.batches_orig, d.batches), (1, 1));
    }
}
