//! Window functions: src/backend/executor/nodeWindowAgg.c (partitions,
//! peers, frames, exclusion) and src/backend/utils/adt/windowfuncs.c (the
//! built-in window functions). A partition is read whole into a
//! tuplestore (`winstate->buffer`, spilling past `work_mem`), then every
//! row's results are computed into a second one, read out from there.
//! ponytail: stock reads a partition only as far as the frames need and
//! trims what they left behind, so a ROWS frame over a big partition
//! stays in memory there (EXPLAIN's Storage line) and spills here.
//!
//! Aggregates over a frame: when the frame keeps its head and grows (the
//! default frame, and any frame starting UNBOUNDED PRECEDING without
//! exclusion) the transition state carries over. When the head moves, an
//! aggregate in moving-aggregate mode removes the rows that left with its
//! inverse transition function (as eval_windowaggregates); otherwise the
//! frame is aggregated again. ponytail: built-ins whose inverse needs a
//! native state (int4_avg_accum_inv, numeric_accum_inv, ...) aggregate
//! again, O(rows × frame); their inverses are exact, so results agree.
//!
//! Peers (rows equal on the window's ORDER BY) come in the order our
//! stable `Sort` leaves them; stock's tuplesort isn't stable, so answers
//! that depend on the order among peers (row_number, ROWS frames, lag)
//! can differ from stock's until `Sort` sorts the way tuplesort does.

use super::agg::{AggRun, Call, State};
use super::expr::{ExprState, Layout, Row, compile};
use super::tuplestore::Tuplestore;
use super::{ExecCx, Node, compare, instr};
use crate::nodes::{Aggref, Loc, SortKey, TargetEntry, WindowClause, WindowFunc};
use errors::{Result, error, sqlstate};
use parser::ast::{
    FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_OFFSET_PRECEDING,
    FRAMEOPTION_END_UNBOUNDED_FOLLOWING, FRAMEOPTION_EXCLUDE_CURRENT_ROW,
    FRAMEOPTION_EXCLUDE_GROUP, FRAMEOPTION_EXCLUDE_TIES, FRAMEOPTION_GROUPS, FRAMEOPTION_RANGE,
    FRAMEOPTION_ROWS, FRAMEOPTION_START_CURRENT_ROW, FRAMEOPTION_START_OFFSET_PRECEDING,
    FRAMEOPTION_START_UNBOUNDED_PRECEDING, NO_NULLTREATMENT, PARSER_IGNORE_NULLS,
};
use std::cell::RefCell;
use std::cmp::Ordering;
use types::{Datum, Support};

const EXCLUSION: i32 =
    FRAMEOPTION_EXCLUDE_CURRENT_ROW | FRAMEOPTION_EXCLUDE_GROUP | FRAMEOPTION_EXCLUDE_TIES;

/// A built-in window function (windowfuncs.c), or an aggregate.
enum Kind {
    RowNumber,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    Ntile,
    LeadLag {
        forward: bool,
        offset: bool,
        default: bool,
    },
    FirstValue,
    LastValue,
    NthValue,
    Agg(Box<AggRun>),
}

struct Func {
    kind: Kind,
    args: Vec<ExprState>,
    name: String,
    ignore_nulls: i32,
}

/// `ntile_context`.
#[derive(Default)]
struct Ntile {
    ntile: i32,
    rows_per_bucket: i64,
    boundary: i64,
    remainder: i64,
}

/// An aggregate's running state: over frame rows `[head, upto)`.
struct AggCache {
    state: State,
    head: usize,
    upto: usize,
    /// `transValueCount`: rows in the state (moving-aggregate mode).
    count: usize,
}

/// The `WindowAgg` node's run-time state.
pub struct WindowNode {
    child: Node,
    part: Vec<(SortKey, Support)>,
    order: Vec<(SortKey, Support)>,
    opts: i32,
    start: Option<ExprState>,
    end: Option<ExprState>,
    /// The in_range support functions (any of them read session state).
    start_fn: Option<Call>,
    end_fn: Option<Call>,
    asc: bool,
    nulls_first: bool,
    funcs: Vec<Func>,
    /// The frame offsets, evaluated on the first call.
    offsets: Option<(Option<Datum>, Option<Datum>)>,
    pending: Option<Row>,
    /// The partition's rows, and its result rows with the next to return.
    buf: RefCell<Tuplestore>,
    out: RefCell<Tuplestore>,
    out_pos: usize,
    done: bool,
    /// `runcondition`, the top window's `qual`, `top_window`.
    run_condition: Vec<ExprState>,
    qual: Vec<ExprState>,
    top: bool,
}

fn keys(cat: &catalog::CatalogSnapshot, k: &[SortKey]) -> Result<Vec<(SortKey, Support)>> {
    k.iter().map(|k| super::sort_fn(cat, k)).collect()
}

impl<'a> WindowNode {
    pub(super) fn new(
        cx: &ExecCx<'a>,
        funcs: &[WindowFunc],
        partition: &[SortKey],
        order: &[SortKey],
        wc: &WindowClause,
        layout: &Layout,
        child: Node,
    ) -> Result<WindowNode> {
        let cat = cx.io.cat;
        let mut fs = Vec::new();
        for w in funcs {
            let p = cat.proc(w.winfnoid).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for function %u", w.winfnoid
                )
            })?;
            let n = w.args.len();
            let kind = if w.winagg {
                let a = Aggref {
                    aggfnoid: w.winfnoid,
                    aggdirectargs: Vec::new(),
                    aggtype: w.wintype,
                    aggcollid: w.wincollid,
                    inputcollid: w.inputcollid,
                    aggargtypes: w.args.iter().map(|e| e.typ()).collect(),
                    args: w
                        .args
                        .iter()
                        .enumerate()
                        .map(|(i, e)| TargetEntry {
                            expr: e.clone(),
                            resno: i as i16 + 1,
                            resname: None,
                            ressortgroupref: 0,
                            resorigtbl: 0,
                            resorigcol: 0,
                            resjunk: false,
                        })
                        .collect(),
                    aggorder: Vec::new(),
                    aggdistinct: Vec::new(),
                    aggfilter: w.aggfilter.clone(),
                    aggstar: w.winstar,
                    aggkind: b'n',
                    aggpresorted: false,
                    agglevelsup: 0,
                    location: Loc(-1),
                };
                // initialize_peragg's use_ma_code: a frame head that can
                // move, no volatile arguments or FILTER
                let volatile = (w.args.iter().chain(&w.aggfilter))
                    .any(|e| crate::plan::cost::func_volatility(cat, e, b'v'));
                let moving =
                    wc.frame_options & FRAMEOPTION_START_UNBOUNDED_PRECEDING == 0 && !volatile;
                Kind::Agg(Box::new(AggRun::new_window(&cx.io, &a, layout, moving)?))
            } else {
                match p.prosrc.as_str() {
                    "window_row_number" => Kind::RowNumber,
                    "window_rank" => Kind::Rank,
                    "window_dense_rank" => Kind::DenseRank,
                    "window_percent_rank" => Kind::PercentRank,
                    "window_cume_dist" => Kind::CumeDist,
                    "window_ntile" => Kind::Ntile,
                    s @ ("window_lag"
                    | "window_lag_with_offset"
                    | "window_lag_with_offset_and_default"
                    | "window_lead"
                    | "window_lead_with_offset"
                    | "window_lead_with_offset_and_default") => Kind::LeadLag {
                        forward: s.starts_with("window_lead"),
                        offset: n >= 2,
                        default: n >= 3,
                    },
                    "window_first_value" => Kind::FirstValue,
                    "window_last_value" => Kind::LastValue,
                    "window_nth_value" => Kind::NthValue,
                    _ => {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "function %s is not implemented yet", &p.proname
                        ));
                    }
                }
            };
            fs.push(Func {
                kind,
                args: w
                    .args
                    .iter()
                    .map(|e| compile(cat, e, layout))
                    .collect::<Result<_>>()?,
                name: p.proname.clone(),
                ignore_nulls: w.ignore_nulls,
            });
        }
        let none = Layout::new();
        let off = |e: &Option<crate::nodes::Expr>| e.as_ref().map(|e| compile(cat, e, &none));
        let in_range = |f: storage::Oid| {
            (f != 0)
                .then(|| {
                    let argtypes = cat.proc(f).map_or(vec![], |p| p.proargtypes.clone());
                    Call::new(cat, f, &argtypes, types::typoid::BOOL, 0)
                })
                .transpose()
        };
        Ok(WindowNode {
            child,
            part: keys(cat, partition)?,
            order: keys(cat, order)?,
            opts: wc.frame_options,
            start: off(&wc.start_offset).transpose()?,
            end: off(&wc.end_offset).transpose()?,
            start_fn: in_range(wc.start_in_range_func)?,
            end_fn: in_range(wc.end_in_range_func)?,
            asc: wc.in_range_asc,
            nulls_first: wc.in_range_nulls_first,
            funcs: fs,
            offsets: None,
            pending: None,
            buf: RefCell::new(Tuplestore::new(cx)?),
            out: RefCell::new(Tuplestore::new(cx)?),
            out_pos: 0,
            done: false,
            run_condition: Vec::new(),
            qual: Vec::new(),
            top: true,
        })
    }

    pub(super) fn set_run_condition(
        &mut self,
        rc: Vec<ExprState>,
        qual: Vec<ExprState>,
        top: bool,
    ) {
        self.run_condition = rc;
        self.qual = qual;
        self.top = top;
    }

    /// `calculate_frame_offsets`.
    fn offsets(&self, cx: &ExecCx) -> Result<(Option<Datum>, Option<Datum>)> {
        let rows_or_groups = self.opts & (FRAMEOPTION_ROWS | FRAMEOPTION_GROUPS) != 0;
        let mut out = [None, None];
        for (i, (e, what)) in [(&self.start, "starting"), (&self.end, "ending")]
            .into_iter()
            .enumerate()
        {
            let Some(e) = e else { continue };
            let Some(v) = e.eval(&[], cx, None)? else {
                let m = if i == 0 {
                    "frame starting offset must not be null"
                } else {
                    "frame ending offset must not be null"
                };
                return Err(plain(sqlstate::NULL_VALUE_NOT_ALLOWED, m));
            };
            if rows_or_groups && v.as_i64() < 0 {
                let m = if what == "starting" {
                    "frame starting offset must not be negative"
                } else {
                    "frame ending offset must not be negative"
                };
                return Err(plain(sqlstate::INVALID_PRECEDING_OR_FOLLOWING_SIZE, m));
            }
            out[i] = Some(v);
        }
        let [a, b] = out;
        Ok((a, b))
    }

    /// `ExecWindowAgg`.
    pub fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        if self.offsets.is_none() {
            self.offsets = Some(self.offsets(cx)?);
        }
        loop {
            if let Some(r) = self.out.get_mut().get(self.out_pos)? {
                self.out_pos += 1;
                return Ok(Some(r));
            }
            if self.done {
                return Ok(None);
            }
            let first = match self.pending.take() {
                Some(r) => r,
                None => match self.child.next(cx)? {
                    Some(r) => r,
                    None => {
                        self.done = true;
                        return Ok(None);
                    }
                },
            };
            // begin_partition / spool_tuples
            let buf = self.buf.get_mut();
            buf.clear();
            let head = first.clone();
            buf.put(first)?;
            loop {
                cx.check_cancel()?;
                match self.child.next(cx)? {
                    None => {
                        self.done = true;
                        break;
                    }
                    Some(r) if compare(&self.part, &head, &r)? == Ordering::Equal => buf.put(r)?,
                    Some(r) => {
                        self.pending = Some(r);
                        break;
                    }
                }
            }
            if cx.instr.is_some() {
                // show_windowagg_info
                let (disk, bytes) = buf.stats();
                cx.instr(|i| i.extra = instr::Extra::Storage { disk, bytes });
            }
            self.out.get_mut().clear();
            self.out_pos = 0;
            let stop = self.partition(cx)?;
            if stop {
                // nothing after this can match the run condition
                self.done = true;
                self.pending = None;
            }
        }
    }

    /// Every row of one partition, with the window functions' values,
    /// and whether the run condition ended the whole scan. Once the run
    /// condition fails, the functions aren't evaluated for the rest of the
    /// partition: the top window drops those rows, a lower one returns
    /// them with NULLs for the window functions (pass-through modes).
    fn partition(&self, cx: &ExecCx) -> Result<bool> {
        let n = self.buf.borrow().len();
        let mut group = vec![0; n];
        let mut gstart = vec![0];
        if !self.order.is_empty() && n > 0 {
            let mut prev = self.buf.borrow_mut().get(0)?.unwrap();
            for (i, g) in group.iter_mut().enumerate().skip(1) {
                let r = self.buf.borrow_mut().get(i)?.unwrap();
                if compare(&self.order, &prev, &r)? != Ordering::Equal {
                    gstart.push(i);
                }
                *g = gstart.len() - 1;
                prev = r;
            }
        }
        let mut gend: Vec<usize> = gstart[1..].to_vec();
        gend.push(n);
        let (start, end) = self.offsets.clone().unwrap_or_default();
        let mut p = Part {
            w: self,
            rows: &self.buf,
            cx,
            group,
            gstart,
            gend,
            start,
            end,
            head: 0,
            tail: 0,
            frame_of: None,
        };
        let nf = p.w.funcs.len();
        let mut ntile: Vec<Ntile> = (0..nf).map(|_| Ntile::default()).collect();
        let mut caches: Vec<Option<AggCache>> = (0..nf).map(|_| None).collect();
        // use_pass_through
        let pass_through = !self.top || !self.part.is_empty();
        let mut run = true;
        let mut out = self.out.borrow_mut();
        for cur in 0..n {
            cx.check_cancel()?;
            let mut v = vec![None; nf];
            if run {
                for i in 0..nf {
                    if !matches!(p.w.funcs[i].kind, Kind::Agg(_)) {
                        v[i] = p.func(i, cur, &mut ntile[i])?;
                    }
                }
                for i in 0..nf {
                    if matches!(p.w.funcs[i].kind, Kind::Agg(_)) {
                        v[i] = p.agg(i, cur, &mut caches[i])?;
                    }
                }
            }
            // Frame bounds are kept up to date for every row (their
            // in_range calls can fail even when nothing reads them).
            p.frame(cur)?;
            let mut r = p.row(cur)?;
            r.extend(v);
            if run {
                if !super::expr::qual(&self.run_condition, &r, cx)? {
                    if !pass_through {
                        return Ok(true);
                    }
                    if self.top {
                        // WINDOWAGG_PASSTHROUGH_STRICT
                        break;
                    }
                    // WINDOWAGG_PASSTHROUGH: stale values become NULL
                    run = false;
                    let w = r.len() - nf;
                    r[w..].iter_mut().for_each(|d| *d = None);
                } else if !super::expr::qual_n(&self.qual, &r, cx, 1)? {
                    continue;
                }
            }
            out.put(r)?;
        }
        Ok(false)
    }
}

fn plain(code: errors::SqlState, m: &'static str) -> errors::PgError {
    errors::PgError::new(errors::Severity::Error, code, m, vec![])
}

/// One partition being evaluated.
struct Part<'p, 'c> {
    w: &'p WindowNode,
    rows: &'p RefCell<Tuplestore>,
    cx: &'p ExecCx<'c>,
    /// Each row's peer group, and each group's first row and end.
    group: Vec<usize>,
    gstart: Vec<usize>,
    gend: Vec<usize>,
    start: Option<Datum>,
    end: Option<Datum>,
    /// Frame head and tail (one past the end), moving forward only like
    /// upstream's, for the row `frame_of`.
    head: usize,
    tail: usize,
    frame_of: Option<usize>,
}

impl Part<'_, '_> {
    fn n(&self) -> usize {
        self.rows.borrow().len()
    }

    /// Row `pos` of the partition.
    fn row(&self, pos: usize) -> Result<Row> {
        Ok(self.rows.borrow_mut().get(pos)?.unwrap_or_default())
    }

    fn eval(&self, f: usize, arg: usize, pos: usize) -> Result<Option<Datum>> {
        self.w.funcs[f].args[arg].eval(&self.row(pos)?, self.cx, None)
    }

    /// `[groupheadpos, grouptailpos)` of row `cur`.
    fn peers(&self, cur: usize) -> (usize, usize) {
        let g = self.group[cur];
        (self.gstart[g], self.gend[g])
    }

    /// `in_range(val, base, offset, sub, less)`.
    fn in_range(
        &self,
        f: &Option<Call>,
        val: &Datum,
        base: &Datum,
        off: &Datum,
        sub: bool,
        less: bool,
    ) -> Result<bool> {
        let f = f.as_ref().expect("RANGE offset without in_range function");
        let args = [
            Some(val.clone()),
            Some(base.clone()),
            Some(off.clone()),
            Some(Datum::from_bool(sub)),
            Some(Datum::from_bool(less)),
        ];
        Ok(f.call(self.cx, &args)?.is_some_and(|v| v.as_bool()))
    }

    /// `update_frameheadpos` + `update_frametailpos` for row `cur`.
    fn frame(&mut self, cur: usize) -> Result<(usize, usize)> {
        if self.frame_of == Some(cur) {
            return Ok((self.head, self.tail));
        }
        let opts = self.w.opts;
        let n = self.n();
        let (gh, gt) = self.peers(cur);
        let rows = opts & FRAMEOPTION_ROWS != 0;
        let off = |d: &Option<Datum>, preceding: bool| {
            let v = d.as_ref().map_or(0, Datum::as_i64);
            if preceding { -v } else { v }
        };
        // Head.
        if opts & FRAMEOPTION_START_UNBOUNDED_PRECEDING != 0 {
            self.head = 0;
        } else if opts & FRAMEOPTION_START_CURRENT_ROW != 0 {
            self.head = if rows { cur } else { gh };
        } else if rows {
            let o = off(&self.start, opts & FRAMEOPTION_START_OFFSET_PRECEDING != 0);
            self.head = (cur as i64)
                .checked_add(o)
                .map_or(n, |h| h.clamp(0, n as i64) as usize);
        } else if opts & FRAMEOPTION_RANGE != 0 {
            let mut sub = opts & FRAMEOPTION_START_OFFSET_PRECEDING != 0;
            let mut less = false;
            if !self.w.asc {
                sub = !sub;
                less = true;
            }
            let col = self.w.order[0].0.col;
            let offv = self.start.clone().expect("frame offset");
            while self.head < n {
                let (hr, cr) = (self.row(self.head)?, self.row(cur)?);
                let (hv, cv) = (&hr[col], &cr[col]);
                let ok = match (hv, cv) {
                    (Some(h), Some(c)) => {
                        self.in_range(&self.w.start_fn, h, c, &offv, sub, less)?
                    }
                    _ if self.w.nulls_first => hv.is_some() || cv.is_none(),
                    _ => hv.is_none() || cv.is_some(),
                };
                if ok {
                    break;
                }
                self.head += 1;
            }
        } else {
            // GROUPS offset: the first row of group current ± offset.
            let o = off(&self.start, opts & FRAMEOPTION_START_OFFSET_PRECEDING != 0);
            let g = (self.group[cur] as i64).saturating_add(o).max(0);
            self.head = self.gstart.get(g as usize).copied().unwrap_or(n);
        }
        // Tail.
        if opts & FRAMEOPTION_END_UNBOUNDED_FOLLOWING != 0 {
            self.tail = n;
        } else if opts & FRAMEOPTION_END_CURRENT_ROW != 0 {
            self.tail = if rows { cur + 1 } else { gt };
        } else if rows {
            let o = off(&self.end, opts & FRAMEOPTION_END_OFFSET_PRECEDING != 0);
            self.tail = (cur as i64)
                .checked_add(o)
                .and_then(|t| t.checked_add(1))
                .map_or(n, |t| t.clamp(0, n as i64) as usize);
        } else if opts & FRAMEOPTION_RANGE != 0 {
            let mut sub = opts & FRAMEOPTION_END_OFFSET_PRECEDING != 0;
            let mut less = true;
            if !self.w.asc {
                sub = !sub;
                less = false;
            }
            let col = self.w.order[0].0.col;
            let offv = self.end.clone().expect("frame offset");
            while self.tail < n {
                let (tr, cr) = (self.row(self.tail)?, self.row(cur)?);
                let (tv, cv) = (&tr[col], &cr[col]);
                let inside = match (tv, cv) {
                    (Some(t), Some(c)) => self.in_range(&self.w.end_fn, t, c, &offv, sub, less)?,
                    _ if self.w.nulls_first => tv.is_none(),
                    _ => cv.is_none(),
                };
                if !inside {
                    break;
                }
                self.tail += 1;
            }
        } else {
            let o = off(&self.end, opts & FRAMEOPTION_END_OFFSET_PRECEDING != 0);
            let g = (self.group[cur] as i64).saturating_add(o);
            self.tail = if g < 0 {
                0
            } else {
                self.gend.get(g as usize).copied().unwrap_or(n)
            };
        }
        self.frame_of = Some(cur);
        Ok((self.head, self.tail))
    }

    /// `row_is_in_frame`: 1 in the frame, 0 not (before it or excluded),
    /// -1 past its end.
    fn in_frame(&mut self, pos: usize, cur: usize) -> Result<i32> {
        let (head, tail) = self.frame(cur)?;
        if pos < head {
            return Ok(0);
        }
        if pos >= tail {
            return Ok(-1);
        }
        let (gh, gt) = self.peers(cur);
        let in_group = gh <= pos && pos < gt;
        let excluded = match self.w.opts & EXCLUSION {
            FRAMEOPTION_EXCLUDE_CURRENT_ROW => pos == cur,
            FRAMEOPTION_EXCLUDE_GROUP => in_group,
            FRAMEOPTION_EXCLUDE_TIES => pos != cur && in_group,
            _ => false,
        };
        Ok(if excluded { 0 } else { 1 })
    }

    /// An aggregate's arguments at row `pos`; `None` if FILTERed out.
    fn agg_args(&self, a: &AggRun, pos: usize) -> Result<Option<Row>> {
        let row = &self.row(pos)?;
        if let Some(f) = &a.filter
            && !f.eval(row, self.cx, None)?.is_some_and(|v| v.as_bool())
        {
            return Ok(None);
        }
        a.args[..a.nargs]
            .iter()
            .map(|e| e.eval(row, self.cx, None))
            .collect::<Result<_>>()
            .map(Some)
    }

    /// One aggregate's value for row `cur`.
    fn agg(&mut self, i: usize, cur: usize, cache: &mut Option<AggCache>) -> Result<Option<Datum>> {
        let (head, tail) = self.frame(cur)?;
        let Kind::Agg(a) = &self.w.funcs[i].kind else {
            unreachable!()
        };
        let exclusion = self.w.opts & EXCLUSION != 0;
        // eval_windowaggregates' restart rules
        let mut reuse = !exclusion
            && cache.as_ref().is_some_and(|c| {
                c.upto <= tail && (c.head == head || (a.inv.is_some() && c.upto > head))
            });
        if reuse {
            // advance_windowaggregate_base for the rows that left the frame
            let c = cache.as_mut().unwrap();
            while c.head < head {
                let Some(vals) = self.agg_args(a, c.head)? else {
                    c.head += 1;
                    continue;
                };
                c.head += 1;
                if a.inv.as_ref().is_some_and(|i| i.1) && vals.iter().any(Option::is_none) {
                    continue;
                }
                if c.count == 1 {
                    // the last input: back to the initial state
                    c.state = a.new_state();
                    c.count = 0;
                } else if a.retreat(self.cx, &mut c.state, &vals)? {
                    c.count -= 1;
                } else {
                    reuse = false;
                    break;
                }
            }
        }
        if !reuse {
            *cache = Some(AggCache {
                state: a.new_state(),
                head,
                upto: head,
                count: 0,
            });
        }
        let c = cache.as_mut().unwrap();
        for pos in c.upto..tail.max(c.upto) {
            if exclusion && self.in_frame(pos, cur)? != 1 {
                continue;
            }
            let Some(vals) = self.agg_args(a, pos)? else {
                continue;
            };
            c.count += a.counts(&vals) as usize;
            a.advance(self.cx, &mut c.state, &vals)?;
        }
        c.upto = c.upto.max(tail);
        a.finish(self.cx, c.state.clone())
    }

    /// One real window function's value for row `cur` (windowfuncs.c).
    fn func(&mut self, i: usize, cur: usize, nt: &mut Ntile) -> Result<Option<Datum>> {
        let f = &self.w.funcs[i];
        let n = self.n();
        let allows_nulls = matches!(
            f.kind,
            Kind::LeadLag { .. } | Kind::FirstValue | Kind::LastValue | Kind::NthValue
        );
        // WinCheckAndInitializeNullTreatment
        if f.ignore_nulls != NO_NULLTREATMENT && !allows_nulls {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "function %s does not allow RESPECT/IGNORE NULLS", &f.name
            ));
        }
        let ignore = f.ignore_nulls == PARSER_IGNORE_NULLS;
        let (gh, gt) = self.peers(cur);
        Ok(match f.kind {
            Kind::RowNumber => Some(Datum::from_i64(cur as i64 + 1)),
            Kind::Rank => Some(Datum::from_i64(gh as i64 + 1)),
            Kind::DenseRank => Some(Datum::from_i64(self.group[cur] as i64 + 1)),
            Kind::PercentRank => Some(Datum::from_f64(if n > 1 {
                gh as f64 / (n - 1) as f64
            } else {
                0.0
            })),
            Kind::CumeDist => Some(Datum::from_f64(gt as f64 / n as f64)),
            Kind::Ntile => {
                if nt.ntile == 0 {
                    let Some(v) = self.eval(i, 0, cur)? else {
                        return Ok(None);
                    };
                    let nb = v.as_i32();
                    if nb <= 0 {
                        return Err(plain(
                            sqlstate::INVALID_ARGUMENT_FOR_NTILE,
                            "argument of ntile must be greater than zero",
                        ));
                    }
                    let total = n as i64;
                    nt.ntile = 1;
                    nt.rows_per_bucket = 0;
                    nt.boundary = total / nb as i64;
                    if nt.boundary <= 0 {
                        nt.boundary = 1;
                    } else {
                        nt.remainder = total % nb as i64;
                        if nt.remainder != 0 {
                            nt.boundary += 1;
                        }
                    }
                }
                nt.rows_per_bucket += 1;
                if nt.boundary < nt.rows_per_bucket {
                    if nt.remainder != 0 && nt.ntile as i64 == nt.remainder {
                        nt.remainder = 0;
                        nt.boundary -= 1;
                    }
                    nt.ntile += 1;
                    nt.rows_per_bucket = 1;
                }
                Some(Datum::from_i32(nt.ntile))
            }
            Kind::LeadLag {
                forward,
                offset,
                default,
            } => {
                let off = if offset {
                    match self.eval(i, 1, cur)? {
                        Some(v) => v.as_i32() as i64,
                        None => return Ok(None),
                    }
                } else {
                    1
                };
                let relpos = if forward { off } else { -off };
                let target = if ignore && relpos != 0 {
                    // The |relpos|-th row with a non-NULL value that way.
                    let (dir, want) = (relpos.signum(), relpos.abs());
                    let (mut pos, mut seen, mut hit) = (cur as i64, 0, None);
                    loop {
                        pos += dir;
                        if pos < 0 || pos >= n as i64 {
                            break;
                        }
                        let v = self.eval(i, 0, pos as usize)?;
                        if v.is_some() {
                            seen += 1;
                            if seen >= want {
                                hit = Some(v);
                                break;
                            }
                        }
                    }
                    hit
                } else {
                    let pos = cur as i64 + relpos;
                    if (0..n as i64).contains(&pos) {
                        Some(self.eval(i, 0, pos as usize)?)
                    } else {
                        None
                    }
                };
                match target {
                    Some(v) => v,
                    None if default => self.eval(i, 2, cur)?,
                    None => None,
                }
            }
            Kind::FirstValue => self.in_frame_value(i, cur, 0, true, ignore)?,
            Kind::LastValue => self.in_frame_value(i, cur, 0, false, ignore)?,
            Kind::NthValue => {
                let Some(v) = self.eval(i, 1, cur)? else {
                    return Ok(None);
                };
                let nth = v.as_i32();
                if nth <= 0 {
                    return Err(plain(
                        sqlstate::INVALID_ARGUMENT_FOR_NTH_VALUE,
                        "argument of nth_value must be greater than zero",
                    ));
                }
                self.in_frame_value(i, cur, nth as i64 - 1, true, ignore)?
            }
            Kind::Agg(_) => unreachable!(),
        })
    }

    /// `WinGetFuncArgInFrame` (argument 0) at `relpos` from the frame's
    /// head (`from_head`) or tail; NULL if there's no such row.
    fn in_frame_value(
        &mut self,
        i: usize,
        cur: usize,
        relpos: i64,
        from_head: bool,
        ignore: bool,
    ) -> Result<Option<Datum>> {
        let (head, tail) = self.frame(cur)?;
        let n = self.n() as i64;
        let (gh, gt) = self.peers(cur);
        let (head, tail, cur_i, gh, gt) =
            (head as i64, tail as i64, cur as i64, gh as i64, gt as i64);
        if ignore {
            // ignorenulls_getfuncarginframe
            let (mut pos, dir) = if from_head { (head, 1) } else { (tail - 1, -1) };
            let mut seen = 0;
            loop {
                if pos < 0 || pos >= n {
                    return Ok(None);
                }
                match self.in_frame(pos as usize, cur)? {
                    -1 => return Ok(None),
                    0 => {}
                    _ => {
                        let v = self.eval(i, 0, pos as usize)?;
                        if v.is_some() {
                            seen += 1;
                            if seen > relpos {
                                return Ok(v);
                            }
                        }
                    }
                }
                pos += dir;
            }
        }
        let excl = self.w.opts & EXCLUSION;
        let mut pos;
        if from_head {
            pos = head + relpos;
            match excl {
                FRAMEOPTION_EXCLUDE_CURRENT_ROW => {
                    if pos >= cur_i && cur_i >= head {
                        pos += 1;
                    }
                }
                FRAMEOPTION_EXCLUDE_GROUP if pos >= gh && gt > head => {
                    pos += gt - gh.max(head);
                }
                FRAMEOPTION_EXCLUDE_TIES if pos >= gh && gt > head => {
                    let start = gh.max(head);
                    if pos == start {
                        pos = cur_i;
                    } else {
                        pos += gt - start - 1;
                    }
                }
                _ => {}
            }
        } else {
            pos = tail - 1 + relpos;
            match excl {
                0 => {}
                FRAMEOPTION_EXCLUDE_CURRENT_ROW => {
                    if pos <= cur_i && cur_i < tail {
                        pos -= 1;
                    }
                }
                FRAMEOPTION_EXCLUDE_GROUP => {
                    if pos < gt && gh < tail {
                        pos -= gt.min(tail) - gh;
                    }
                }
                _ => {
                    if pos < gt && gh < tail {
                        let end = gt.min(tail);
                        if pos == end - 1 {
                            pos = cur_i;
                        } else {
                            pos -= end - 1 - gh;
                        }
                    }
                }
            }
            if excl != 0 && pos < head {
                return Ok(None);
            }
        }
        if pos < 0 || pos >= n || self.in_frame(pos as usize, cur)? != 1 {
            return Ok(None);
        }
        self.eval(i, 0, pos as usize)
    }
}
