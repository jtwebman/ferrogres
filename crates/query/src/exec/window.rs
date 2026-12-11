//! Window functions: src/backend/executor/nodeWindowAgg.c (partitions,
//! peers, frames, exclusion) and src/backend/utils/adt/windowfuncs.c (the
//! built-in window functions). A partition is read into a tuplestore
//! (`winstate->buffer`, spilling past `work_mem`) only as far as the
//! current row's frame and functions need (`spool_tuples`), and the rows
//! before the oldest one still needed go (`tuplestore_trim` behind the
//! functions' marks, `WinSetMarkPosition`), so a small frame over a big
//! partition stays in memory, as stock's.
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
    FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_OFFSET_FOLLOWING,
    FRAMEOPTION_END_OFFSET_PRECEDING, FRAMEOPTION_END_UNBOUNDED_FOLLOWING,
    FRAMEOPTION_EXCLUDE_CURRENT_ROW, FRAMEOPTION_EXCLUDE_GROUP, FRAMEOPTION_EXCLUDE_TIES,
    FRAMEOPTION_GROUPS, FRAMEOPTION_RANGE, FRAMEOPTION_ROWS, FRAMEOPTION_START_CURRENT_ROW,
    FRAMEOPTION_START_OFFSET_FOLLOWING, FRAMEOPTION_START_OFFSET_PRECEDING,
    FRAMEOPTION_START_UNBOUNDED_PRECEDING, NO_NULLTREATMENT, PARSER_IGNORE_NULLS,
};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::VecDeque;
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
    /// Argument 1 (lead/lag's offset, nth_value's n) is a constant: the
    /// function moves its mark.
    const_arg: bool,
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
    w: Def,
    sp: RefCell<Spool>,
    /// The partition being returned (`None`: begin the next one).
    st: Option<PartState>,
    done: bool,
}

/// What stays the same while it runs.
struct Def {
    order: Vec<(SortKey, Support)>,
    partitioned: bool,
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
    /// `runcondition`, the top window's `qual`, `top_window`.
    run_condition: Vec<ExprState>,
    qual: Vec<ExprState>,
    top: bool,
}

/// The partition's rows as far as they were read (`spool_tuples`), in a
/// tuplestore trimmed behind the oldest row still needed, and the first
/// row of each peer group from group `g0` on.
struct Spool {
    child: Node,
    part: Vec<(SortKey, Support)>,
    order: Vec<(SortKey, Support)>,
    buf: Tuplestore,
    /// The next partition's first row (`first_part_slot`).
    pending: Option<Row>,
    /// The partition's first row, and the last one read.
    first: Option<Row>,
    last: Option<Row>,
    /// `partition_spooled`; the child ran out.
    spooled: bool,
    child_done: bool,
    gstarts: VecDeque<usize>,
    g0: usize,
}

impl Spool {
    /// `begin_partition`: false when there are no more rows.
    fn begin(&mut self, cx: &ExecCx) -> Result<bool> {
        self.buf.clear();
        self.gstarts.clear();
        self.g0 = 0;
        self.last = None;
        self.spooled = false;
        let first = match self.pending.take() {
            Some(r) => r,
            None if self.child_done => return Ok(false),
            None => match self.child.next(cx)? {
                Some(r) => r,
                None => {
                    self.child_done = true;
                    return Ok(false);
                }
            },
        };
        if !self.part.is_empty() {
            self.first = Some(first.clone());
        }
        self.push(first, cx)?;
        Ok(true)
    }

    /// The next row of the partition from the child, if there is one:
    /// `keep` it, or drop it (`WINDOWAGG_PASSTHROUGH_STRICT`).
    fn read(&mut self, cx: &ExecCx, keep: bool) -> Result<bool> {
        if self.spooled {
            return Ok(false);
        }
        cx.check_cancel()?;
        let Some(r) = self.child.next(cx)? else {
            self.spooled = true;
            self.child_done = true;
            return Ok(false);
        };
        if let Some(f) = &self.first
            && compare(Some(cx), &self.part, f, &r)? != Ordering::Equal
        {
            self.pending = Some(r);
            self.spooled = true;
            return Ok(false);
        }
        if keep {
            self.push(r, cx)?;
        }
        Ok(true)
    }

    fn push(&mut self, r: Row, cx: &ExecCx) -> Result<()> {
        let i = self.buf.len();
        if i == 0 {
            self.gstarts.push_back(0);
        } else if let Some(l) = &self.last
            && compare(Some(cx), &self.order, l, &r)? != Ordering::Equal
        {
            self.gstarts.push_back(i);
        }
        if !self.order.is_empty() {
            self.last = Some(r.clone());
        }
        self.buf.put(r)
    }

    /// Whether row `pos` is in the partition, reading up to it. Once the
    /// store is on disk the whole partition is read at once, as stock's.
    fn exists(&mut self, cx: &ExecCx, pos: usize) -> Result<bool> {
        let all = !self.buf.is_in_memory();
        while (all || self.buf.len() <= pos) && self.read(cx, true)? {}
        Ok(self.buf.len() > pos)
    }

    /// `WinGetPartitionRowCount`: the whole partition read.
    fn count(&mut self, cx: &ExecCx) -> Result<usize> {
        while self.read(cx, true)? {}
        Ok(self.buf.len())
    }

    /// The peer group of row `pos` (read already).
    fn group_of(&self, pos: usize) -> usize {
        self.g0 + self.gstarts.partition_point(|&s| s <= pos).max(1) - 1
    }

    /// The first row of peer group `g`, `None` past the last group.
    fn gstart(&mut self, cx: &ExecCx, g: usize) -> Result<Option<usize>> {
        loop {
            if let Some(&s) = self.gstarts.get(g.saturating_sub(self.g0)) {
                return Ok(Some(s));
            }
            if !self.read(cx, true)? {
                return Ok(None);
            }
        }
    }

    /// `tuplestore_trim`: forget the rows before `keep`, and the groups
    /// that end before it.
    fn trim(&mut self, keep: usize) {
        self.buf.trim(keep);
        while self.gstarts.len() > 1 && self.gstarts[1] <= keep {
            self.gstarts.pop_front();
            self.g0 += 1;
        }
    }
}

/// Per partition: the current row, the frame, and what the functions
/// keep from row to row.
struct PartState {
    cur: usize,
    head: usize,
    tail: usize,
    frame_of: Option<usize>,
    ntile: Vec<Ntile>,
    caches: Vec<Option<AggCache>>,
    /// Each function's mark (`WinSetMarkPosition`; for the aggregates,
    /// the frame head or the next row to aggregate): it reads no row
    /// before it again.
    marks: Vec<usize>,
    /// `WINDOWAGG_RUN`, and `WINDOWAGG_PASSTHROUGH_STRICT` (the rest of
    /// the partition is skipped).
    run: bool,
    strict: bool,
}

/// What one row of [`Def::eval_row`] came to.
enum Step {
    Row(Row),
    Skip,
    Stop,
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
                    aggvariadic: false,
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
                // get_fn_expr_arg_stable of argument 1 (none: the default)
                const_arg: w
                    .args
                    .get(1)
                    .is_none_or(|e| matches!(e, crate::nodes::Expr::Const(_))),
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
            w: Def {
                order: keys(cat, order)?,
                partitioned: !partition.is_empty(),
                opts: wc.frame_options,
                start: off(&wc.start_offset).transpose()?,
                end: off(&wc.end_offset).transpose()?,
                start_fn: in_range(wc.start_in_range_func)?,
                end_fn: in_range(wc.end_in_range_func)?,
                asc: wc.in_range_asc,
                nulls_first: wc.in_range_nulls_first,
                funcs: fs,
                offsets: None,
                run_condition: Vec::new(),
                qual: Vec::new(),
                top: true,
            },
            sp: RefCell::new(Spool {
                child,
                part: keys(cat, partition)?,
                order: keys(cat, order)?,
                buf: Tuplestore::new(cx)?,
                pending: None,
                first: None,
                last: None,
                spooled: false,
                child_done: false,
                gstarts: VecDeque::new(),
                g0: 0,
            }),
            st: None,
            done: false,
        })
    }

    pub(super) fn set_run_condition(
        &mut self,
        rc: Vec<ExprState>,
        qual: Vec<ExprState>,
        top: bool,
    ) {
        self.w.run_condition = rc;
        self.w.qual = qual;
        self.w.top = top;
    }

    /// `ExecWindowAgg`: the partition is read only as far as the current
    /// row's frame and functions need.
    pub fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        let WindowNode { w, sp, st, done } = self;
        if w.offsets.is_none() {
            w.offsets = Some(w.offsets(cx)?);
        }
        loop {
            if *done {
                return Ok(None);
            }
            let Some(s) = st else {
                if !sp.get_mut().begin(cx)? {
                    *done = true;
                    return Ok(None);
                }
                let nf = w.funcs.len();
                *st = Some(PartState {
                    cur: 0,
                    head: 0,
                    tail: 0,
                    frame_of: None,
                    ntile: (0..nf).map(|_| Ntile::default()).collect(),
                    caches: (0..nf).map(|_| None).collect(),
                    marks: vec![0; nf],
                    run: true,
                    strict: false,
                });
                continue;
            };
            let cur = s.cur;
            if s.strict {
                while sp.get_mut().read(cx, false)? {}
                *st = None;
                continue;
            }
            if !sp.get_mut().exists(cx, cur)? {
                // release_partition
                *st = None;
                continue;
            }
            s.cur += 1;
            let step = w.eval_row(cx, sp, s, cur)?;
            if cx.instr.is_some() {
                // show_windowagg_info
                let (disk, bytes) = sp.get_mut().buf.stats();
                cx.instr(|i| i.extra = instr::Extra::Storage { disk, bytes });
            }
            match step {
                Step::Row(r) => return Ok(Some(r)),
                Step::Skip => {}
                Step::Stop => {
                    // nothing after this can match the run condition
                    *done = true;
                    return Ok(None);
                }
            }
        }
    }
}

impl Def {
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

    /// Row `cur` of the partition with the window functions' values,
    /// then the rows no longer needed trimmed. Once the run condition
    /// fails, the functions aren't evaluated for the rest of the
    /// partition: the top window drops those rows, a lower one returns
    /// them with NULLs for the window functions (pass-through modes).
    fn eval_row(
        &self,
        cx: &ExecCx,
        sp: &RefCell<Spool>,
        s: &mut PartState,
        cur: usize,
    ) -> Result<Step> {
        let nf = self.funcs.len();
        let (start, end) = self.offsets.clone().unwrap_or_default();
        let mut p = Part {
            w: self,
            sp,
            cx,
            start,
            end,
            head: s.head,
            tail: s.tail,
            frame_of: s.frame_of,
        };
        let mut v = vec![None; nf];
        let opts = self.opts;
        if s.run {
            for (i, vi) in v.iter_mut().enumerate() {
                if !matches!(self.funcs[i].kind, Kind::Agg(_)) {
                    *vi = p.func(i, cur, &mut s.ntile[i], &mut s.marks[i])?;
                }
            }
            // the aggregates' mark is the frame head when it can move
            let movable =
                opts & FRAMEOPTION_START_UNBOUNDED_PRECEDING == 0 || opts & EXCLUSION != 0;
            for (i, vi) in v.iter_mut().enumerate() {
                if matches!(self.funcs[i].kind, Kind::Agg(_)) {
                    *vi = p.agg(i, cur, &mut s.caches[i])?;
                    let c = s.caches[i].as_ref().unwrap();
                    s.marks[i] = if movable { c.head } else { c.upto };
                }
            }
        }
        // Frame bounds are kept up to date for every row (their
        // in_range calls can fail even when nothing reads them).
        p.frame(cur)?;
        let mut r = p.row(cur)?;
        (s.head, s.tail, s.frame_of) = (p.head, p.tail, p.frame_of);
        // tuplestore_trim: before the oldest read pointer (the current
        // row's is past it; RANGE/GROUPS frames keep pointers at their
        // ends), keeping one more row as stock's does
        let mut oldest = s.marks.iter().fold(cur + 1, |a, &m| a.min(m));
        if opts & (FRAMEOPTION_RANGE | FRAMEOPTION_GROUPS) != 0 {
            let ordered = !self.order.is_empty();
            let start_off = FRAMEOPTION_START_OFFSET_PRECEDING | FRAMEOPTION_START_OFFSET_FOLLOWING;
            let end_off = FRAMEOPTION_END_OFFSET_PRECEDING | FRAMEOPTION_END_OFFSET_FOLLOWING;
            if (opts & FRAMEOPTION_START_CURRENT_ROW != 0 && ordered) || opts & start_off != 0 {
                oldest = oldest.min(s.head);
            }
            if (opts & FRAMEOPTION_END_CURRENT_ROW != 0 && ordered) || opts & end_off != 0 {
                oldest = oldest.min(s.tail);
            }
        }
        sp.borrow_mut().trim(oldest.saturating_sub(1));
        r.extend(v);
        if s.run {
            if !super::expr::qual(&self.run_condition, &r, cx)? {
                // use_pass_through
                if self.top && !self.partitioned {
                    return Ok(Step::Stop);
                }
                if self.top {
                    s.strict = true;
                    return Ok(Step::Skip);
                }
                // WINDOWAGG_PASSTHROUGH: stale values become NULL, the
                // rest of the partition is read at once
                s.run = false;
                let w = r.len() - nf;
                r[w..].iter_mut().for_each(|d| *d = None);
                sp.borrow_mut().count(cx)?;
            } else if !super::expr::qual_n(&self.qual, &r, cx, 1)? {
                return Ok(Step::Skip);
            }
        }
        Ok(Step::Row(r))
    }
}

fn plain(code: errors::SqlState, m: &'static str) -> errors::PgError {
    errors::PgError::new(errors::Severity::Error, code, m, vec![])
}

/// One row of a partition being evaluated.
struct Part<'p, 'c> {
    w: &'p Def,
    sp: &'p RefCell<Spool>,
    cx: &'p ExecCx<'c>,
    start: Option<Datum>,
    end: Option<Datum>,
    /// Frame head and tail (one past the end), moving forward only like
    /// upstream's, for the row `frame_of`.
    head: usize,
    tail: usize,
    frame_of: Option<usize>,
}

impl Part<'_, '_> {
    /// The partition's row count (all of it read).
    fn n(&self) -> Result<usize> {
        self.sp.borrow_mut().count(self.cx)
    }

    /// Whether row `pos` is in the partition.
    fn exists(&self, pos: i64) -> Result<bool> {
        Ok(pos >= 0 && self.sp.borrow_mut().exists(self.cx, pos as usize)?)
    }

    /// `pos`, or the partition's row count if it has fewer rows (reading
    /// up to row `pos - 1`).
    fn upto(&self, pos: usize) -> Result<usize> {
        let mut sp = self.sp.borrow_mut();
        Ok(if pos == 0 || sp.exists(self.cx, pos - 1)? {
            pos
        } else {
            sp.buf.len()
        })
    }

    /// Row `pos` of the partition.
    fn row(&self, pos: usize) -> Result<Row> {
        let mut sp = self.sp.borrow_mut();
        sp.exists(self.cx, pos)?;
        Ok(sp.buf.get(pos)?.unwrap_or_default())
    }

    fn group_of(&self, pos: usize) -> usize {
        self.sp.borrow().group_of(pos)
    }

    /// The first row of peer group `g`, or the row count past the last.
    fn gstart(&self, g: usize) -> Result<usize> {
        let mut sp = self.sp.borrow_mut();
        Ok(match sp.gstart(self.cx, g)? {
            Some(s) => s,
            None => sp.buf.len(),
        })
    }

    fn eval(&self, f: usize, arg: usize, pos: usize) -> Result<Option<Datum>> {
        self.w.funcs[f].args[arg].eval(&self.row(pos)?, self.cx, None)
    }

    /// `[groupheadpos, grouptailpos)` of row `cur` (reading to the end of
    /// its peers).
    fn peers(&self, cur: usize) -> Result<(usize, usize)> {
        let g = self.group_of(cur);
        Ok((self.gstart(g)?, self.gstart(g + 1)?))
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
        let rows = opts & FRAMEOPTION_ROWS != 0;
        let off = |d: &Option<Datum>, preceding: bool| {
            let v = d.as_ref().map_or(0, Datum::as_i64);
            if preceding { -v } else { v }
        };
        // Head.
        if opts & FRAMEOPTION_START_UNBOUNDED_PRECEDING != 0 {
            self.head = 0;
        } else if opts & FRAMEOPTION_START_CURRENT_ROW != 0 {
            self.head = if rows {
                cur
            } else {
                self.gstart(self.group_of(cur))?
            };
        } else if rows {
            let o = off(&self.start, opts & FRAMEOPTION_START_OFFSET_PRECEDING != 0);
            self.head = match (cur as i64).checked_add(o) {
                Some(h) => self.upto(h.max(0) as usize)?,
                None => self.n()?,
            };
        } else if opts & FRAMEOPTION_RANGE != 0 {
            let mut sub = opts & FRAMEOPTION_START_OFFSET_PRECEDING != 0;
            let mut less = false;
            if !self.w.asc {
                sub = !sub;
                less = true;
            }
            let col = self.w.order[0].0.col;
            let offv = self.start.clone().expect("frame offset");
            while self.exists(self.head as i64)? {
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
            let g = (self.group_of(cur) as i64).saturating_add(o).max(0);
            self.head = self.gstart(g as usize)?;
        }
        // Tail.
        if opts & FRAMEOPTION_END_UNBOUNDED_FOLLOWING != 0 {
            self.tail = self.n()?;
        } else if opts & FRAMEOPTION_END_CURRENT_ROW != 0 {
            self.tail = if rows {
                cur + 1
            } else {
                self.gstart(self.group_of(cur) + 1)?
            };
        } else if rows {
            let o = off(&self.end, opts & FRAMEOPTION_END_OFFSET_PRECEDING != 0);
            self.tail = match (cur as i64).checked_add(o).and_then(|t| t.checked_add(1)) {
                Some(t) => self.upto(t.max(0) as usize)?,
                None => self.n()?,
            };
        } else if opts & FRAMEOPTION_RANGE != 0 {
            let mut sub = opts & FRAMEOPTION_END_OFFSET_PRECEDING != 0;
            let mut less = true;
            if !self.w.asc {
                sub = !sub;
                less = false;
            }
            let col = self.w.order[0].0.col;
            let offv = self.end.clone().expect("frame offset");
            while self.exists(self.tail as i64)? {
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
            let g = (self.group_of(cur) as i64).saturating_add(o);
            self.tail = if g < 0 {
                0
            } else {
                self.gstart(g as usize + 1)?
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
        let excl = self.w.opts & EXCLUSION;
        if excl == 0 {
            return Ok(1);
        }
        let (gh, gt) = self.peers(cur)?;
        let in_group = gh <= pos && pos < gt;
        let excluded = match excl {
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
    /// It moves its `mark` as stock's does (`WinSetMarkPosition`).
    fn func(
        &mut self,
        i: usize,
        cur: usize,
        nt: &mut Ntile,
        mark: &mut usize,
    ) -> Result<Option<Datum>> {
        let f = &self.w.funcs[i];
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
        if matches!(
            f.kind,
            Kind::RowNumber | Kind::Rank | Kind::DenseRank | Kind::PercentRank | Kind::CumeDist
        ) {
            // (rank_up)
            *mark = cur;
        }
        let gh = || self.gstart(self.group_of(cur));
        Ok(match f.kind {
            Kind::RowNumber => Some(Datum::from_i64(cur as i64 + 1)),
            Kind::Rank => Some(Datum::from_i64(gh()? as i64 + 1)),
            Kind::DenseRank => Some(Datum::from_i64(self.group_of(cur) as i64 + 1)),
            Kind::PercentRank => {
                let n = self.n()?;
                Some(Datum::from_f64(if n > 1 {
                    gh()? as f64 / (n - 1) as f64
                } else {
                    0.0
                }))
            }
            Kind::CumeDist => {
                let gt = self.peers(cur)?.1;
                Some(Datum::from_f64(gt as f64 / self.n()? as f64))
            }
            Kind::Ntile => {
                if nt.ntile == 0 {
                    let n = self.n()?;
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
                        if !self.exists(pos)? {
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
                    if self.exists(pos)? {
                        if f.const_arg {
                            *mark = (*mark).max(pos as usize);
                        }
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
            Kind::FirstValue => self.in_frame_value(i, cur, 0, true, ignore, Some(mark))?,
            Kind::LastValue => self.in_frame_value(i, cur, 0, false, ignore, Some(mark))?,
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
                let mark = f.const_arg.then_some(mark);
                self.in_frame_value(i, cur, nth as i64 - 1, true, ignore, mark)?
            }
            Kind::Agg(_) => unreachable!(),
        })
    }

    /// `WinGetFuncArgInFrame` (argument 0) at `relpos` from the frame's
    /// head (`from_head`) or tail; NULL if there's no such row. A row
    /// found moves `mark` (`set_mark`).
    fn in_frame_value(
        &mut self,
        i: usize,
        cur: usize,
        relpos: i64,
        from_head: bool,
        ignore: bool,
        mark: Option<&mut usize>,
    ) -> Result<Option<Datum>> {
        let (head, tail) = self.frame(cur)?;
        let excl = self.w.opts & EXCLUSION;
        let (gh, gt) = if excl != 0 && !ignore {
            self.peers(cur)?
        } else {
            (0, 0)
        };
        let (head, tail, cur_i, gh, gt) =
            (head as i64, tail as i64, cur as i64, gh as i64, gt as i64);
        if ignore {
            // ignorenulls_getfuncarginframe
            let (mut pos, dir) = if from_head { (head, 1) } else { (tail - 1, -1) };
            let mut seen = 0;
            loop {
                if !self.exists(pos)? {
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
        let mut pos;
        let mark_pos;
        if from_head {
            pos = head + relpos;
            mark_pos = pos;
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
            mark_pos = if excl == 0 { pos } else { head };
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
        if !self.exists(pos)? || self.in_frame(pos as usize, cur)? != 1 {
            return Ok(None);
        }
        if let Some(m) = mark {
            *m = (*m).max(mark_pos.max(0) as usize);
        }
        self.eval(i, 0, pos as usize)
    }
}
