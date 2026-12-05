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
        let inner = match &**inner {
            Plan::Hash { child, .. } => child,
            other => other,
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
            let n = self.rows.len() as u64;
            let buckets = n.next_power_of_two().max(1024);
            let cells: u64 = self.rows.iter().map(|r| r.len() as u64).sum();
            i.with(self.hash_key, |i| {
                i.extra = super::instr::Extra::Hash {
                    buckets,
                    batches: 1,
                    kb: (n * 24 + cells * 8 + buckets * 8) / 1024 + 1,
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
