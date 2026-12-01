//! The executor: volcano-style pull iterators, one per plan node
//! (src/backend/executor/node*.c). Each `next()` returns one row.

pub mod agg;
pub mod arrayfuncs;
pub mod expr;
pub mod funcs;
pub mod modify;
pub mod typeio;

use crate::nodes::{Plan, SortKey};
use errors::{PgError, Result, error, sqlstate};
use expr::{ExprState, Layout, Row, compile, layout_of, qual};
use parser::ast::JoinType;
use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtOrd};
use storage::{Attr, Cluster, HeapScan, Oid, Snapshot, Transaction};
use typeio::IoCx;
use types::{Builtin, Datum};

/// What a running plan reads.
pub struct ExecCx<'a> {
    pub cluster: &'a Cluster,
    pub xact: &'a Transaction,
    /// What scans see (`es_snapshot`).
    pub snapshot: &'a Snapshot,
    /// REPEATABLE READ or SERIALIZABLE (`IsolationUsesXactSnapshot`).
    pub xact_snapshot: bool,
    /// `transaction_read_only`.
    pub read_only: bool,
    pub io: IoCx<'a>,
    pub cancel: &'a AtomicBool,
    /// WARNINGs raised while running (page checksum failures).
    pub notices: std::cell::RefCell<Vec<PgError>>,
}

impl ExecCx<'_> {
    /// `CHECK_FOR_INTERRUPTS` for a query cancel.
    pub fn check_cancel(&self) -> Result<()> {
        if self.cancel.load(AtOrd::Relaxed) {
            return Err(error!(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            ));
        }
        Ok(())
    }
}

/// A plan node's run-time state (`PlanState`).
pub enum Node<'a> {
    Result {
        tlist: Vec<ExprState>,
        qual: Vec<ExprState>,
        child: Option<Box<Node<'a>>>,
        done: bool,
    },
    SeqScan {
        scan: HeapScan<'a>,
        relid: Oid,
        desc: Vec<Attr>,
        cols: Vec<i16>,
        missing: Vec<Option<Datum>>,
        qual: Vec<ExprState>,
    },
    Values {
        rows: Vec<Vec<ExprState>>,
        next: usize,
        qual: Vec<ExprState>,
    },
    Subquery {
        child: Box<Node<'a>>,
        ncols: usize,
        qual: Vec<ExprState>,
    },
    NestLoop(Box<NestLoop<'a>>),
    Sort {
        child: Box<Node<'a>>,
        keys: Vec<(SortKey, Builtin)>,
        rows: Option<std::vec::IntoIter<Row>>,
    },
    Limit {
        child: Box<Node<'a>>,
        offset: Option<ExprState>,
        count: Option<ExprState>,
        /// Rows still to return; `None` = not started.
        left: Option<Option<i64>>,
    },
    Agg(Box<agg::AggNode<'a>>),
    ProjectSet(Box<ProjectSet<'a>>),
    FunctionScan(Box<FunctionScan<'a>>),
}

/// Rows from one input row's calls of set-returning functions, lockstep.
struct SetRun {
    input: Row,
    rows: Vec<std::iter::Fuse<funcs::Rows>>,
    /// Columns per call (for NULL padding).
    widths: Vec<usize>,
}

impl SetRun {
    /// The next step: the input row followed by each call's columns, or
    /// `None` when every call is done.
    fn step(&mut self) -> Result<Option<Row>> {
        let mut row = self.input.clone();
        let mut any = false;
        for (it, &w) in self.rows.iter_mut().zip(&self.widths) {
            match it.next() {
                Some(r) => {
                    any = true;
                    row.extend(r?);
                }
                None => row.extend(std::iter::repeat_n(None, w)),
            }
        }
        Ok(any.then_some(row))
    }
}

/// The input of ProjectSet and FunctionScan: a child, or one empty row.
enum Input<'a> {
    Child(Box<Node<'a>>),
    Once(bool),
}

impl<'a> Input<'a> {
    fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        match self {
            Input::Child(c) => c.next(cx),
            Input::Once(done) if *done => Ok(None),
            Input::Once(done) => {
                *done = true;
                Ok(Some(Vec::new()))
            }
        }
    }
}

/// What a FROM function runs: a set-returning (or record-returning)
/// call, or an expression giving one value.
enum FromCall {
    Set(expr::SetCall),
    Value(ExprState),
}

pub struct ProjectSet<'a> {
    input: Input<'a>,
    srfs: Vec<expr::SetCall>,
    qual: Vec<ExprState>,
    cur: Option<SetRun>,
}

pub struct FunctionScan<'a> {
    input: Input<'a>,
    calls: Vec<(FromCall, usize)>,
    ordinality: Option<i64>,
    qual: Vec<ExprState>,
    cur: Option<SetRun>,
}

pub struct NestLoop<'a> {
    jointype: JoinType,
    outer: Node<'a>,
    /// The inner side, read once.
    inner: Vec<Row>,
    inner_width: usize,
    outer_width: usize,
    inner_matched: Vec<bool>,
    joinqual: Vec<ExprState>,
    qual: Vec<ExprState>,
    cur: Option<Row>,
    cur_matched: bool,
    pos: usize,
    /// Emitting unmatched inner rows (RIGHT/FULL) after the outer side ran out.
    tail: Option<usize>,
}

/// `ExecInitNode`.
pub fn init<'a>(cx: &ExecCx<'a>, plan: &Plan) -> Result<Node<'a>> {
    let cat = cx.io.cat;
    let quals = |q: &[crate::nodes::Expr], l: &Layout| {
        q.iter()
            .map(|e| compile(cat, e, l))
            .collect::<Result<Vec<_>>>()
    };
    Ok(match plan {
        Plan::Result { tlist, qual, child } => {
            let l = child
                .as_ref()
                .map_or(Layout::new(), |c| layout_of(&c.layout()));
            Node::Result {
                tlist: quals(tlist, &l)?,
                qual: quals(qual, &l)?,
                child: child
                    .as_ref()
                    .map(|c| init(cx, c))
                    .transpose()?
                    .map(Box::new),
                done: false,
            }
        }
        Plan::SeqScan {
            relid, cols, qual, ..
        } => {
            let maxatt = cols.iter().copied().max().unwrap_or(0).max(0) as usize;
            let attrs = cat.columns(*relid);
            let desc: Vec<Attr> = attrs[..maxatt].iter().map(|a| a.attr()).collect();
            let missing = attrs[..maxatt].iter().map(|a| a.missing_value()).collect();
            let loc = cat.locator(cx.cluster, *relid)?;
            Node::SeqScan {
                scan: cx.xact.scan(loc, cx.snapshot)?,
                relid: *relid,
                desc,
                cols: cols.clone(),
                missing,
                qual: quals(qual, &layout_of(&plan.layout()))?,
            }
        }
        Plan::ValuesScan { lists, qual, .. } => Node::Values {
            rows: lists
                .iter()
                .map(|l| quals(l, &Layout::new()))
                .collect::<Result<_>>()?,
            next: 0,
            qual: quals(qual, &layout_of(&plan.layout()))?,
        },
        Plan::SubqueryScan {
            ncols, child, qual, ..
        } => Node::Subquery {
            child: Box::new(init(cx, child)?),
            ncols: *ncols,
            qual: quals(qual, &layout_of(&plan.layout()))?,
        },
        Plan::NestLoop {
            jointype,
            outer,
            inner,
            joinqual,
            qual,
        } => {
            let l = layout_of(&plan.layout());
            let mut inner_node = init(cx, inner)?;
            let mut rows = Vec::new();
            while let Some(r) = inner_node.next(cx)? {
                rows.push(r);
            }
            Node::NestLoop(Box::new(NestLoop {
                jointype: *jointype,
                outer: init(cx, outer)?,
                inner_matched: vec![false; rows.len()],
                inner: rows,
                inner_width: inner.layout().len(),
                outer_width: outer.layout().len(),
                joinqual: quals(joinqual, &l)?,
                qual: quals(qual, &l)?,
                cur: None,
                cur_matched: false,
                pos: 0,
                tail: None,
            }))
        }
        Plan::Sort { keys, child } => Node::Sort {
            child: Box::new(init(cx, child)?),
            keys: keys
                .iter()
                .map(|k| Ok((k.clone(), expr::function(cat, k.cmp_proc)?.0)))
                .collect::<Result<_>>()?,
            rows: None,
        },
        Plan::Limit {
            offset,
            count,
            child,
        } => Node::Limit {
            child: Box::new(init(cx, child)?),
            offset: offset
                .as_ref()
                .map(|e| compile(cat, e, &Layout::new()))
                .transpose()?,
            count: count
                .as_ref()
                .map(|e| compile(cat, e, &Layout::new()))
                .transpose()?,
            left: None,
        },
        Plan::Agg {
            group,
            aggs,
            layout,
            child,
        } => {
            let width = layout.len() - aggs.len();
            let input = layout_of(&layout[..width]);
            Node::Agg(Box::new(agg::AggNode {
                child: init(cx, child)?,
                group: group
                    .iter()
                    .map(|k| Ok((k.clone(), expr::function(cat, k.cmp_proc)?.0)))
                    .collect::<Result<_>>()?,
                aggs: aggs
                    .iter()
                    .map(|a| agg::AggRun::new(&cx.io, a, &input))
                    .collect::<Result<_>>()?,
                width,
                pending: None,
                done: false,
            }))
        }
        Plan::ProjectSet {
            srfs, qual, child, ..
        } => {
            let l = child
                .as_ref()
                .map_or(Layout::new(), |c| layout_of(&c.layout()));
            let srfs = srfs
                .iter()
                .map(|e| match e {
                    crate::nodes::Expr::Func(f) => expr::compile_set_call(cat, f, &l),
                    _ => unreachable!("ProjectSet item is not a function call"),
                })
                .collect::<Result<_>>()?;
            Node::ProjectSet(Box::new(ProjectSet {
                input: input(cx, child)?,
                srfs,
                qual: quals(qual, &l)?,
                cur: None,
            }))
        }
        Plan::FunctionScan {
            functions,
            ordinality,
            qual,
            child,
            ..
        } => {
            let l = child
                .as_ref()
                .map_or(Layout::new(), |c| layout_of(&c.layout()));
            let mut calls = Vec::new();
            for f in functions {
                let call = match &f.funcexpr {
                    crate::nodes::Expr::Func(fe)
                        if fe.funcretset
                            || matches!(
                                expr::implementation(cat, fe.funcid)?.0,
                                expr::Impl::Native(funcs::Native::Set(_))
                            ) =>
                    {
                        FromCall::Set(expr::compile_set_call(cat, fe, &l)?)
                    }
                    e => FromCall::Value(compile(cat, e, &l)?),
                };
                calls.push((call, f.colcount));
            }
            Node::FunctionScan(Box::new(FunctionScan {
                input: input(cx, child)?,
                calls,
                ordinality: ordinality.then_some(0),
                qual: quals(qual, &layout_of(&plan.layout()))?,
                cur: None,
            }))
        }
        Plan::ModifyTable { .. } => unreachable!("ModifyTable runs through modify::run"),
    })
}

fn input<'a>(cx: &ExecCx<'a>, child: &Option<Box<Plan>>) -> Result<Input<'a>> {
    Ok(match child {
        Some(c) => Input::Child(Box::new(init(cx, c)?)),
        None => Input::Once(false),
    })
}

/// Compare two rows on sort keys (NULLs as `nulls_first` says; equal to
/// each other).
pub(crate) fn compare(
    keys: &[(SortKey, Builtin)],
    a: &[Option<Datum>],
    b: &[Option<Datum>],
) -> Result<Ordering> {
    for (k, f) in keys {
        let o = match (&a[k.col], &b[k.col]) {
            (None, None) => Ordering::Equal,
            (None, _) if k.nulls_first => Ordering::Less,
            (None, _) => Ordering::Greater,
            (_, None) if k.nulls_first => Ordering::Greater,
            (_, None) => Ordering::Less,
            (Some(x), Some(y)) => {
                let o = f(&[x.clone(), y.clone()])?.as_i32().cmp(&0);
                if k.reverse { o.reverse() } else { o }
            }
        };
        if o != Ordering::Equal {
            return Ok(o);
        }
    }
    Ok(Ordering::Equal)
}

fn project(tlist: &[ExprState], row: &[Option<Datum>], io: &IoCx) -> Result<Row> {
    tlist.iter().map(|e| e.eval(row, io, None)).collect()
}

impl<'a> Node<'a> {
    /// `ExecProcNode`: the next row, or `None` at the end.
    pub fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        let io = &cx.io;
        match self {
            Node::Result {
                tlist,
                qual: q,
                child,
                done,
            } => loop {
                let input = match child {
                    Some(c) => match c.next(cx)? {
                        Some(r) => r,
                        None => return Ok(None),
                    },
                    None if *done => return Ok(None),
                    None => {
                        *done = true;
                        Vec::new()
                    }
                };
                if qual(q, &input, io)? {
                    return project(tlist, &input, io).map(Some);
                }
            },
            Node::SeqScan {
                scan,
                relid,
                desc,
                cols,
                missing,
                qual: q,
            } => loop {
                cx.check_cancel()?;
                let t = scan.next().transpose();
                cx.notices.borrow_mut().append(&mut scan.notices);
                let Some(t) = t? else {
                    return Ok(None);
                };
                let vals = t.deform(desc)?;
                let natts = t.natts();
                let row: Row = cols
                    .iter()
                    .map(|&a| match a {
                        a if a > 0 => {
                            let i = a as usize - 1;
                            if i >= natts {
                                missing[i].clone()
                            } else {
                                vals[i].clone()
                            }
                        }
                        -1 => Some(modify::tid_datum(t.tid)),
                        -2 => Some(Datum::from_oid(t.xmin)),
                        -3 | -5 => Some(Datum::from_oid(t.cid)),
                        -4 => Some(Datum::from_oid(t.xmax)),
                        _ => Some(Datum::from_oid(*relid)),
                    })
                    .collect();
                if qual(q, &row, io)? {
                    return Ok(Some(row));
                }
            },
            Node::Values {
                rows,
                next,
                qual: q,
            } => loop {
                let Some(r) = rows.get(*next) else {
                    return Ok(None);
                };
                *next += 1;
                let row = project(r, &[], io)?;
                if qual(q, &row, io)? {
                    return Ok(Some(row));
                }
            },
            Node::Subquery {
                child,
                ncols,
                qual: q,
            } => loop {
                let Some(mut r) = child.next(cx)? else {
                    return Ok(None);
                };
                r.truncate(*ncols);
                if qual(q, &r, io)? {
                    return Ok(Some(r));
                }
            },
            Node::NestLoop(n) => n.next(cx),
            Node::ProjectSet(p) => loop {
                if p.cur.is_none() {
                    let Some(input) = p.input.next(cx)? else {
                        return Ok(None);
                    };
                    if !qual(&p.qual, &input, io)? {
                        continue;
                    }
                    let rows = p
                        .srfs
                        .iter()
                        .map(|s| Ok(s.start(&input, io)?.fuse()))
                        .collect::<Result<_>>()?;
                    p.cur = Some(SetRun {
                        widths: vec![1; p.srfs.len()],
                        input,
                        rows,
                    });
                }
                cx.check_cancel()?;
                match p.cur.as_mut().unwrap().step()? {
                    Some(r) => return Ok(Some(r)),
                    None => p.cur = None,
                }
            },
            Node::FunctionScan(f) => loop {
                if f.cur.is_none() {
                    let Some(input) = f.input.next(cx)? else {
                        return Ok(None);
                    };
                    let mut rows = Vec::with_capacity(f.calls.len());
                    for (c, _) in &f.calls {
                        let it: funcs::Rows = match c {
                            FromCall::Set(s) => s.start(&input, io)?,
                            FromCall::Value(e) => {
                                Box::new(std::iter::once(Ok(vec![e.eval(&input, io, None)?])))
                            }
                        };
                        rows.push(it.fuse());
                    }
                    f.cur = Some(SetRun {
                        widths: f.calls.iter().map(|c| c.1).collect(),
                        input,
                        rows,
                    });
                    if let Some(o) = &mut f.ordinality {
                        *o = 0;
                    }
                }
                cx.check_cancel()?;
                match f.cur.as_mut().unwrap().step()? {
                    Some(mut r) => {
                        if let Some(o) = &mut f.ordinality {
                            *o += 1;
                            r.push(Some(Datum::from_i64(*o)));
                        }
                        if qual(&f.qual, &r, io)? {
                            return Ok(Some(r));
                        }
                    }
                    None => f.cur = None,
                }
            },
            Node::Agg(a) => a.next(cx),
            Node::Sort { child, keys, rows } => {
                if rows.is_none() {
                    let mut all = Vec::new();
                    while let Some(r) = child.next(cx)? {
                        all.push(r);
                    }
                    *rows = Some(agg::sort_rows(all, keys)?.into_iter());
                }
                Ok(rows.as_mut().unwrap().next())
            }
            Node::Limit {
                child,
                offset,
                count,
                left,
            } => {
                if left.is_none() {
                    let eval = |e: &Option<ExprState>| -> Result<Option<i64>> {
                        Ok(match e {
                            Some(e) => e.eval(&[], io, None)?.map(|d| d.as_i64()),
                            None => None,
                        })
                    };
                    let off = eval(offset)?.unwrap_or(0);
                    if off < 0 {
                        return Err(error!(
                            sqlstate::INVALID_ROW_COUNT_IN_RESULT_OFFSET_CLAUSE,
                            "OFFSET must not be negative"
                        ));
                    }
                    let cnt = eval(count)?;
                    if cnt.is_some_and(|c| c < 0) {
                        return Err(error!(
                            sqlstate::INVALID_ROW_COUNT_IN_LIMIT_CLAUSE,
                            "LIMIT must not be negative"
                        ));
                    }
                    *left = Some(cnt);
                    if cnt != Some(0) {
                        for _ in 0..off {
                            if child.next(cx)?.is_none() {
                                break;
                            }
                        }
                    }
                }
                let l = left.as_mut().unwrap();
                if *l == Some(0) {
                    return Ok(None);
                }
                if let Some(n) = l {
                    *n -= 1;
                }
                child.next(cx)
            }
        }
    }
}

impl<'a> NestLoop<'a> {
    fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        let io = &cx.io;
        let right_side = matches!(self.jointype, JoinType::Right | JoinType::Full);
        let left_side = matches!(self.jointype, JoinType::Left | JoinType::Full);
        loop {
            if let Some(i) = &mut self.tail {
                while *i < self.inner.len() {
                    let j = *i;
                    *i += 1;
                    if !self.inner_matched[j] {
                        let mut row = vec![None; self.outer_width];
                        row.extend(self.inner[j].iter().cloned());
                        if qual(&self.qual, &row, io)? {
                            return Ok(Some(row));
                        }
                    }
                }
                return Ok(None);
            }
            if self.cur.is_none() {
                match self.outer.next(cx)? {
                    Some(r) => {
                        self.cur = Some(r);
                        self.cur_matched = false;
                        self.pos = 0;
                    }
                    None if right_side => {
                        self.tail = Some(0);
                        continue;
                    }
                    None => return Ok(None),
                }
            }
            let outer = self.cur.as_ref().unwrap();
            while self.pos < self.inner.len() {
                cx.check_cancel()?;
                let j = self.pos;
                self.pos += 1;
                let mut row = outer.clone();
                row.extend(self.inner[j].iter().cloned());
                if qual(&self.joinqual, &row, io)? {
                    self.cur_matched = true;
                    self.inner_matched[j] = true;
                    if qual(&self.qual, &row, io)? {
                        return Ok(Some(row));
                    }
                }
            }
            let outer = self.cur.take().unwrap();
            if left_side && !self.cur_matched {
                let mut row = outer;
                row.extend(std::iter::repeat_n(None, self.inner_width));
                if qual(&self.qual, &row, io)? {
                    return Ok(Some(row));
                }
            }
        }
    }
}
