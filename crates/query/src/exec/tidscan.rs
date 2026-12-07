//! TID scans: executor/nodeTidscan.c (`ctid = X`, `ctid = ANY (array)`, OR'ed)
//! and nodeTidrangescan.c (`ctid > X AND ctid <= Y`).
//!
//! A range scan reads the blocks in range (shared by the participants of
//! a Parallel TID Range Scan) and skips the tuples outside it.

use super::expr::{ExprState, Row, compile, layout_of, qual};
use super::indexscan::HeapCols;
use super::{ExecCx, typeio};
use crate::nodes::{Expr, Plan};
use errors::Result;
use storage::{HeapScan, Tid};
use types::Datum;

pub const TID_EQ: u32 = 387;
pub const TID_LT: u32 = 2799;
pub const TID_GT: u32 = 2800;
pub const TID_LE: u32 = 2801;
pub const TID_GE: u32 = 2802;

fn tid_of(d: &Datum) -> Tid {
    types::tid::tid_parts(d.as_bytes())
}

/// Whether `e` is the `ctid` column.
pub fn is_ctid(e: &Expr) -> bool {
    matches!(e, Expr::Var(v) if v.varattno == -1 && v.varlevelsup == 0)
}

enum TidArg {
    One(ExprState),
    Array(ExprState),
    /// `CURRENT OF cursor` on table (oid).
    Current(ExprState, storage::Oid),
}

pub struct TidNode {
    heap: HeapCols,
    filter: Vec<ExprState>,
    args: Vec<TidArg>,
    /// Range: (operator, the bound's expression) per qual, ctid on the left.
    bounds: Vec<(u32, ExprState)>,
    range: bool,
    /// The TIDs to fetch, sorted, once evaluated.
    tids: Option<std::vec::IntoIter<Tid>>,
    scan: Option<HeapScan<'static>>,
    lo: Option<(Tid, bool)>,
    hi: Option<(Tid, bool)>,
    /// A bound was NULL: no rows.
    empty: bool,
    started: bool,
    relid: storage::Oid,
    last: Option<Tid>,
    /// A Parallel TID Range Scan's shared block allocator.
    pscan: Option<std::sync::Arc<storage::ParallelBlocks>>,
}

impl TidNode {
    pub fn new(cx: &ExecCx, plan: &Plan) -> Result<TidNode> {
        let Plan::TidScan {
            relid,
            cols,
            qual: q,
            tidcond,
            range,
            ..
        } = plan
        else {
            unreachable!()
        };
        let l = layout_of(&plan.layout());
        let cat = cx.io.cat;
        let mut args = Vec::new();
        let mut bounds = Vec::new();
        let tidquals: Vec<&Expr> = match tidcond {
            Expr::Bool(b) => b.args.iter().collect(),
            e => vec![e],
        };
        for t in tidquals {
            match t {
                Expr::Op(o) if o.args.len() == 2 => {
                    let (other, left) = if is_ctid(&o.args[0]) {
                        (&o.args[1], true)
                    } else {
                        (&o.args[0], false)
                    };
                    let e = compile(cat, other, &l)?;
                    if *range {
                        // `X < ctid` is `ctid > X`
                        let op = match (o.opno, left) {
                            (op, true) => op,
                            (TID_LT, false) => TID_GT,
                            (TID_GT, false) => TID_LT,
                            (TID_LE, false) => TID_GE,
                            (TID_GE, false) => TID_LE,
                            (op, false) => op,
                        };
                        bounds.push((op, e));
                    } else {
                        args.push(TidArg::One(e));
                    }
                }
                Expr::CurrentOf(c) => args.push(TidArg::Current(
                    super::expr::current_of_name(cat, c, &l)?,
                    c.relid,
                )),
                Expr::ScalarArrayOp(s) => args.push(TidArg::Array(compile(cat, &s.args[1], &l)?)),
                // an OR arm that is an AND: its first usable qual was
                // chosen by the planner, so the arm is the qual itself
                _ => unreachable!("TID qual {t:?}"),
            }
        }
        Ok(TidNode {
            heap: HeapCols::new(cx, *relid, cols)?,
            filter: q
                .iter()
                .map(|e| compile(cat, e, &l))
                .collect::<Result<_>>()?,
            args,
            bounds,
            range: *range,
            tids: None,
            scan: None,
            lo: None,
            hi: None,
            empty: false,
            started: false,
            relid: *relid,
            last: None,
            pscan: match cx.shared(plan) {
                Some(super::parallel::Shared::Blocks(b)) => Some(b),
                _ => None,
            },
        })
    }

    /// The table row returned last, for `WHERE CURRENT OF`.
    pub fn current_tid(&self) -> Option<(storage::Oid, Tid)> {
        self.last.map(|t| (self.relid, t))
    }

    fn start(&mut self, cx: &ExecCx) -> Result<()> {
        if self.range {
            for (op, e) in &self.bounds {
                let Some(d) = e.eval(&[], cx, None)? else {
                    self.empty = true;
                    continue;
                };
                let t = tid_of(&d);
                // (bound, strict)
                match *op {
                    TID_GT | TID_GE => {
                        let b = (t, *op == TID_GT);
                        if self
                            .lo
                            .is_none_or(|l| b.0 > l.0 || (b.0 == l.0 && b.1 && !l.1))
                        {
                            self.lo = Some(b);
                        }
                    }
                    _ => {
                        let b = (t, *op == TID_LT);
                        if self
                            .hi
                            .is_none_or(|h| b.0 < h.0 || (b.0 == h.0 && b.1 && !h.1))
                        {
                            self.hi = Some(b);
                        }
                    }
                }
            }
            if !self.empty {
                let loc = cx.io.cat.locator(cx.cluster, self.heap.relid())?;
                let mut scan = HeapScan::shared(cx.xact.cluster().clone(), loc)?;
                scan.prune_on_access(cx.prune_opt(self.heap.relid()));
                // heapam.c heap_set_tidrange: only the blocks in range
                let lo = self.lo.map_or(0, |(t, _)| t.0);
                let hi = self.hi.map_or(u32::MAX, |(t, _)| t.0.saturating_add(1));
                scan.set_block_range(lo, hi);
                // nodeTidrangescan.c table_beginscan_parallel_tidrange:
                // participants share the blocks in range
                if let Some(b) = self.pscan.clone() {
                    scan.set_parallel(b);
                }
                // ponytail: SSI locks the whole relation (stock takes no
                // SIREAD lock for a TID range scan at all)
                storage::predicate::lock_relation(cx.xact, &loc);
                self.scan = Some(scan);
            }
            return Ok(());
        }
        let mut tids: Vec<Tid> = Vec::new();
        let elem = typeio::elem_info(cx.io.cat, typeio::oid::TID)?;
        for a in &self.args {
            match a {
                TidArg::One(e) => {
                    if let Some(d) = e.eval(&[], cx, None)? {
                        tids.push(tid_of(&d));
                    }
                }
                // matches execCurrentOf's "some other inheritance child
                // produced the row": nothing on this member
                TidArg::Current(name, relid) => {
                    let Some(name) = name.eval(&[], cx, None)? else {
                        continue;
                    };
                    let name = String::from_utf8_lossy(name.as_bytes());
                    if let Some((r, t)) = crate::portalcmds::current_of_tid(&cx.io, &name, *relid)?
                        && r == self.relid
                    {
                        tids.push(t);
                    }
                }
                TidArg::Array(e) => {
                    if let Some(d) = e.eval(&[], cx, None)? {
                        let arr = types::array::Array::decode(d.as_bytes(), &elem)?;
                        tids.extend(arr.items.iter().flatten().map(tid_of));
                    }
                }
            }
        }
        // TidListEval: sorted, duplicates removed
        tids.sort_unstable();
        tids.dedup();
        self.tids = Some(tids.into_iter());
        Ok(())
    }

    pub fn next(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        if !self.started {
            self.started = true;
            self.start(cx)?;
        }
        loop {
            cx.check_cancel()?;
            self.last = None;
            if self.range {
                let Some(scan) = self.scan.as_mut() else {
                    return Ok(None);
                };
                let Some(t) = scan.next().transpose()? else {
                    return Ok(None);
                };
                if self.lo.is_some_and(|(b, s)| t.tid < b || (s && t.tid == b))
                    || self.hi.is_some_and(|(b, s)| t.tid > b || (s && t.tid == b))
                {
                    continue;
                }
                let visible = storage::heap::satisfies_mvcc(&t, cx.snapshot, cx.xact)?;
                storage::predicate::check_conflict_out(cx.xact, visible, &t)?;
                if !visible {
                    continue;
                }
                let row = self.heap.row(cx, &t)?;
                if qual(&self.filter, &row, cx)? {
                    self.last = Some(t.tid);
                    return Ok(Some(row));
                }
                continue;
            }
            let Some(tid) = self.tids.as_mut().and_then(|t| t.next()) else {
                return Ok(None);
            };
            let Some(row) = self.heap.fetch_tid(cx, tid)? else {
                continue;
            };
            if qual(&self.filter, &row, cx)? {
                self.last = Some(tid);
                return Ok(Some(row));
            }
        }
    }
}
