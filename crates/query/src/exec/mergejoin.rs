//! Merge join (src/backend/executor/nodeMergejoin.c): both inputs come
//! sorted on the merge keys; the join walks them in step, ExecMergeJoin's
//! state machine state for state, so it reads its inputs as far as stock
//! does (EXPLAIN ANALYZE's row counts) and returns stock's row order.
//!
//! Mark/restore of the inner side (ExecMarkPos/ExecRestrPos) is done
//! here for any inner node: the rows read since the mark are kept in a
//! tuplestore, trimmed at each mark, and read again after a restore
//! (counted as rows of the inner node, as stock's re-fetches are). So a
//! Material above the inner side is this store (its EXPLAIN storage line).

use super::expr::{ExprState, Row, compile, layout_of, qual_n};
use super::tuplestore::Tuplestore;
use super::{ExecCx, Node, init, instr};
use crate::nodes::Plan;
use errors::{Result, error, sqlstate};
use parser::ast::JoinType;
use std::cmp::Ordering;
use types::Datum;

const BTREE_AM_OID: storage::Oid = 403;
/// `BTORDER_PROC`.
const BTORDER_PROC: i16 = 1;

/// `MergeJoinClauseData`: the outer and inner key, the btree comparison
/// of their types, the sort order.
struct Clause {
    outer: ExprState,
    inner: ExprState,
    cmp: types::Support,
    reverse: bool,
    nulls_first: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    InitializeOuter,
    InitializeInner,
    JoinTuples,
    NextInner,
    NextOuter,
    TestOuter,
    SkipTest,
    SkipOuterAdvance,
    SkipInnerAdvance,
    EndOuter,
    EndInner,
}

/// `MJEvalResult`.
#[derive(PartialEq)]
enum Eval {
    Matchable,
    NonMatchable,
    EndOfJoin,
}

pub struct MergeJoin {
    outer: Node,
    inner: Node,
    /// Where the inner node's statistics go (re-fetched rows count).
    inner_key: usize,
    clauses: Vec<Clause>,
    joinqual: Vec<ExprState>,
    qual: Vec<ExprState>,
    jointype: JoinType,
    fill_outer: bool,
    fill_inner: bool,
    outer_width: usize,
    inner_width: usize,
    state: State,
    outer_row: Option<Row>,
    inner_row: Option<Row>,
    /// The key values last evaluated (`ldatum`/`rdatum`).
    okeys: Vec<Option<Datum>>,
    ikeys: Vec<Option<Datum>>,
    matched_outer: bool,
    matched_inner: bool,
    /// A constant FALSE join qual of a RIGHT or FULL join
    /// (`mj_ConstFalseJoin`): no pair compares equal.
    const_false: bool,
    /// The inner rows from the marked one (`mark`) on, and the next one
    /// to read again; rows are kept once something is marked.
    buf: Tuplestore,
    mark: usize,
    pos: usize,
    /// The inner side is a Material: `buf` stands for its tuplestore.
    material: bool,
    /// The inner node returned its last row (`eof_underlying`): after a
    /// restore runs off the kept rows, don't read it again (a node read
    /// past its end may start over or return garbage).
    inner_eof: bool,
}

impl<'a> MergeJoin {
    pub fn new(cx: &ExecCx<'a>, plan: &Plan) -> Result<MergeJoin> {
        let Plan::MergeJoin {
            jointype,
            outer,
            inner,
            mergeclauses,
            strategies,
            joinqual,
            qual,
            inner_unique,
            ..
        } = plan
        else {
            unreachable!()
        };
        let cat = cx.io.cat;
        let (ol, il) = (layout_of(&outer.layout()), layout_of(&inner.layout()));
        let jl = layout_of(&plan.layout());
        let mut clauses = Vec::new();
        // MJExamineQuals
        for (c, &(family, reverse, nulls_first)) in mergeclauses.iter().zip(strategies) {
            let crate::nodes::Expr::Op(op) = c else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "mergejoin clause is not an OpExpr"
                ));
            };
            let (lt, rt) = (op.args[0].typ(), op.args[1].typ());
            let operator = cat.oper(op.opno);
            let (oprleft, oprright) = operator.map_or((lt, rt), |o| (o.oprleft, o.oprright));
            if !cat.amops_of(op.opno).any(|a| {
                a.amopmethod == BTREE_AM_OID && a.amopfamily == family && a.amopstrategy == 3
            }) {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "cannot merge using non-equality operator %u", op.opno
                ));
            }
            let proc = cat
                .amproc(family, oprleft, oprright, BTORDER_PROC)
                .map(|p| p.amproc)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "missing support function %d(%u,%u) in opfamily %u",
                        BTORDER_PROC,
                        oprleft,
                        oprright,
                        family
                    )
                })?;
            clauses.push(Clause {
                outer: compile(cat, &op.args[0], &ol)?,
                inner: compile(cat, &op.args[1], &il)?,
                cmp: super::expr::sort_function(cat, proc, op.inputcollid)?,
                reverse,
                nulls_first,
            });
        }
        let quals = |q: &[crate::nodes::Expr]| {
            q.iter()
                .map(|e| compile(cat, e, &jl))
                .collect::<Result<Vec<_>>>()
        };
        let n = clauses.len();
        let outer_node = init(cx, outer)?;
        let mut inner_node = init(cx, inner)?;
        // the inner side gets EXEC_FLAG_MARK unless skip_mark_restore
        // (final_cost_mergejoin); a Material takes it for what is below
        let skip_mark_restore = (matches!(jointype, JoinType::Semi | JoinType::Anti)
            || inner_unique.is_some())
            && joinqual.is_empty();
        if !skip_mark_restore && !matches!(&**inner, Plan::Material { .. }) {
            inner_node.set_random_access();
        }
        Ok(MergeJoin {
            outer: outer_node,
            inner: inner_node,
            inner_key: cx.instr.as_ref().map_or(0, |i| i.resolve(inner)),
            clauses,
            joinqual: quals(joinqual)?,
            qual: quals(qual)?,
            jointype: *jointype,
            fill_outer: matches!(jointype, JoinType::Left | JoinType::Full | JoinType::Anti),
            fill_inner: matches!(
                jointype,
                JoinType::Right | JoinType::Full | JoinType::RightAnti
            ),
            outer_width: outer.layout().len(),
            inner_width: inner.layout().len(),
            state: State::InitializeOuter,
            outer_row: None,
            inner_row: None,
            okeys: vec![None; n],
            ikeys: vec![None; n],
            matched_outer: false,
            matched_inner: false,
            // check_constant_qual
            const_false: matches!(jointype, JoinType::Right | JoinType::Full)
                && joinqual.iter().any(|e| {
                    matches!(e, crate::nodes::Expr::Const(k)
                        if !k.value.as_ref().is_some_and(|d| d.as_bool()))
                }),
            buf: Tuplestore::new(cx)?,
            mark: 0,
            pos: 0,
            material: matches!(&**inner, Plan::Material { .. }),
            inner_eof: false,
        })
    }

    /// The next inner row (`ExecProcNode`), again from the kept rows
    /// after a restore.
    fn fetch_inner(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        if self.pos < self.buf.len() {
            let r = self.buf.get(self.pos)?.unwrap();
            self.pos += 1;
            if let Some(i) = &cx.instr {
                i.with(self.inner_key, |i| i.ntuples += 1.0);
            }
            return Ok(Some(r));
        }
        // matches src/backend/executor/nodeMaterial.c ExecMaterial eof_underlying
        if self.inner_eof {
            return Ok(None);
        }
        let r = self.inner.next(cx)?;
        self.inner_eof = r.is_none();
        if self.buf.len() > 0
            && let Some(r) = &r
        {
            self.keep(r.clone(), cx)?;
            self.pos += 1;
        } else {
            self.note_storage(cx);
        }
        Ok(r)
    }

    fn keep(&mut self, r: Row, cx: &ExecCx<'a>) -> Result<()> {
        self.buf.put(r)?;
        self.note_storage(cx);
        Ok(())
    }

    /// A Material inner's Storage line: its tuplestore exists from its
    /// first execution on, rows or not (`show_material_info`).
    fn note_storage(&mut self, cx: &ExecCx<'a>) {
        if self.material
            && let Some(i) = &cx.instr
        {
            let (disk, bytes) = self.buf.stats();
            i.with(self.inner_key, |i| {
                i.extra = instr::Extra::Storage { disk, bytes }
            });
        }
    }

    /// `ExecMarkPos` on the current inner row (+ `MarkInnerTuple`); the
    /// rows before it go (ExecMaterialMarkPos's `tuplestore_trim`).
    fn mark(&mut self, cx: &ExecCx<'a>) -> Result<()> {
        if self.buf.len() == 0 {
            self.keep(self.inner_row.clone().unwrap_or_default(), cx)?;
            self.mark = 0;
        } else {
            self.mark = self.pos - 1;
            self.buf.trim(self.mark);
        }
        self.pos = self.mark + 1;
        Ok(())
    }

    /// `MJEvalOuterValues` / `MJEvalInnerValues`.
    fn eval(&mut self, outer: bool, cx: &ExecCx<'a>) -> Result<Eval> {
        let (row, fill) = if outer {
            (&self.outer_row, self.fill_outer)
        } else {
            (&self.inner_row, self.fill_inner)
        };
        let Some(row) = row else {
            return Ok(Eval::EndOfJoin);
        };
        let mut result = Eval::Matchable;
        for (i, c) in self.clauses.iter().enumerate() {
            let v = if outer { &c.outer } else { &c.inner }.eval(row, cx, None)?;
            if v.is_none() {
                if i == 0 && !c.nulls_first && !fill {
                    result = Eval::EndOfJoin;
                } else if result == Eval::Matchable {
                    result = Eval::NonMatchable;
                }
            }
            if outer {
                self.okeys[i] = v;
            } else {
                self.ikeys[i] = v;
            }
        }
        Ok(result)
    }

    /// `MJEvalInnerValues` of the marked row.
    fn eval_marked(&mut self, cx: &ExecCx<'a>) -> Result<()> {
        let row = self.buf.get(self.mark)?;
        let saved = std::mem::replace(&mut self.inner_row, row);
        self.eval(false, cx)?;
        self.inner_row = saved;
        Ok(())
    }

    /// `MJCompare`.
    fn compare(&self, cx: &ExecCx<'a>) -> Result<Ordering> {
        let mut result = Ordering::Equal;
        let mut nulleqnull = false;
        for (c, (l, r)) in self.clauses.iter().zip(self.okeys.iter().zip(&self.ikeys)) {
            result = match (l, r) {
                (None, None) => {
                    nulleqnull = true;
                    continue;
                }
                (None, _) if c.nulls_first => Ordering::Less,
                (None, _) => Ordering::Greater,
                (_, None) if c.nulls_first => Ordering::Greater,
                (_, None) => Ordering::Less,
                (Some(x), Some(y)) => {
                    let o = c
                        .cmp
                        .call_cx(Some(cx), &[x.clone(), y.clone()])?
                        .as_i32()
                        .cmp(&0);
                    if c.reverse { o.reverse() } else { o }
                }
            };
            if result != Ordering::Equal {
                break;
            }
        }
        if result == Ordering::Equal && (nulleqnull || self.const_false) {
            result = Ordering::Greater;
        }
        Ok(result)
    }

    fn joined(&self) -> Row {
        let mut row = self.outer_row.clone().unwrap_or_default();
        row.extend(self.inner_row.iter().flatten().cloned());
        row
    }

    /// `MJFillOuter`.
    fn fill_outer_row(&self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        let mut row = self.outer_row.clone().unwrap_or_default();
        row.extend(std::iter::repeat_n(None, self.inner_width));
        Ok(qual_n(&self.qual, &row, cx, 2)?.then_some(row))
    }

    /// `MJFillInner`.
    fn fill_inner_row(&self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        let mut row = vec![None; self.outer_width];
        row.extend(self.inner_row.iter().flatten().cloned());
        Ok(qual_n(&self.qual, &row, cx, 2)?.then_some(row))
    }

    fn out_of_order() -> errors::PgError {
        error!(
            sqlstate::INTERNAL_ERROR,
            "mergejoin input data is out of order"
        )
    }

    /// `ExecMergeJoin`.
    pub fn next(&mut self, cx: &ExecCx<'a>) -> Result<Option<Row>> {
        loop {
            cx.check_cancel()?;
            match self.state {
                State::InitializeOuter => {
                    self.outer_row = self.outer.next(cx)?;
                    match self.eval(true, cx)? {
                        Eval::Matchable => self.state = State::InitializeInner,
                        Eval::NonMatchable => {
                            if self.fill_outer
                                && let Some(r) = self.fill_outer_row(cx)?
                            {
                                return Ok(Some(r));
                            }
                        }
                        Eval::EndOfJoin => {
                            if self.fill_inner {
                                self.state = State::EndOuter;
                                self.matched_inner = true;
                            } else {
                                return Ok(None);
                            }
                        }
                    }
                }
                State::InitializeInner => {
                    self.inner_row = self.fetch_inner(cx)?;
                    match self.eval(false, cx)? {
                        Eval::Matchable => self.state = State::SkipTest,
                        Eval::NonMatchable => {
                            if self.fill_inner
                                && let Some(r) = self.fill_inner_row(cx)?
                            {
                                return Ok(Some(r));
                            }
                        }
                        Eval::EndOfJoin => {
                            if self.fill_outer {
                                self.state = State::EndInner;
                                self.matched_outer = false;
                            } else {
                                return Ok(None);
                            }
                        }
                    }
                }
                State::JoinTuples => {
                    self.state = State::NextInner;
                    let row = self.joined();
                    if qual_n(&self.joinqual, &row, cx, 1)? {
                        self.matched_outer = true;
                        self.matched_inner = true;
                        // matches nodeMergejoin.c ExecMergeJoin EXEC_MJ_JOINTUPLES
                        match self.jointype {
                            JoinType::Anti => {
                                self.state = State::NextOuter;
                                continue;
                            }
                            JoinType::Semi => self.state = State::NextOuter,
                            JoinType::RightAnti => continue,
                            _ => {}
                        }
                        if qual_n(&self.qual, &row, cx, 2)? {
                            return Ok(Some(row));
                        }
                    }
                }
                State::NextInner => {
                    if self.fill_inner && !self.matched_inner {
                        self.matched_inner = true;
                        if let Some(r) = self.fill_inner_row(cx)? {
                            return Ok(Some(r));
                        }
                    }
                    self.inner_row = self.fetch_inner(cx)?;
                    self.matched_inner = false;
                    match self.eval(false, cx)? {
                        Eval::Matchable => {
                            self.state = match self.compare(cx)? {
                                Ordering::Equal => State::JoinTuples,
                                Ordering::Less => State::NextOuter,
                                Ordering::Greater => return Err(Self::out_of_order()),
                            }
                        }
                        Eval::NonMatchable => self.state = State::NextOuter,
                        Eval::EndOfJoin => {
                            self.inner_row = None;
                            self.state = State::NextOuter;
                        }
                    }
                }
                State::NextOuter => {
                    if self.fill_outer && !self.matched_outer {
                        self.matched_outer = true;
                        if let Some(r) = self.fill_outer_row(cx)? {
                            return Ok(Some(r));
                        }
                    }
                    self.outer_row = self.outer.next(cx)?;
                    self.matched_outer = false;
                    match self.eval(true, cx)? {
                        Eval::Matchable => self.state = State::TestOuter,
                        Eval::NonMatchable => self.state = State::NextOuter,
                        Eval::EndOfJoin => {
                            if self.fill_inner && self.inner_row.is_some() {
                                self.state = State::EndOuter;
                            } else {
                                return Ok(None);
                            }
                        }
                    }
                }
                State::TestOuter => {
                    self.eval_marked(cx)?;
                    match self.compare(cx)? {
                        Ordering::Equal => {
                            // ExecRestrPos
                            self.pos = self.mark + 1;
                            self.inner_row = self.buf.get(self.mark)?;
                            self.state = State::JoinTuples;
                        }
                        Ordering::Greater => {
                            self.state = match self.eval(false, cx)? {
                                Eval::Matchable => State::SkipTest,
                                Eval::NonMatchable => State::SkipInnerAdvance,
                                Eval::EndOfJoin if self.fill_outer => State::EndInner,
                                Eval::EndOfJoin => return Ok(None),
                            }
                        }
                        Ordering::Less => return Err(Self::out_of_order()),
                    }
                }
                State::SkipTest => match self.compare(cx)? {
                    Ordering::Equal => {
                        self.mark(cx)?;
                        self.state = State::JoinTuples;
                    }
                    Ordering::Less => self.state = State::SkipOuterAdvance,
                    Ordering::Greater => self.state = State::SkipInnerAdvance,
                },
                State::SkipOuterAdvance => {
                    if self.fill_outer && !self.matched_outer {
                        self.matched_outer = true;
                        if let Some(r) = self.fill_outer_row(cx)? {
                            return Ok(Some(r));
                        }
                    }
                    self.outer_row = self.outer.next(cx)?;
                    self.matched_outer = false;
                    match self.eval(true, cx)? {
                        Eval::Matchable => self.state = State::SkipTest,
                        Eval::NonMatchable => self.state = State::SkipOuterAdvance,
                        Eval::EndOfJoin => {
                            if self.fill_inner && self.inner_row.is_some() {
                                self.state = State::EndOuter;
                            } else {
                                return Ok(None);
                            }
                        }
                    }
                }
                State::SkipInnerAdvance => {
                    if self.fill_inner && !self.matched_inner {
                        self.matched_inner = true;
                        if let Some(r) = self.fill_inner_row(cx)? {
                            return Ok(Some(r));
                        }
                    }
                    self.inner_row = self.fetch_inner(cx)?;
                    self.matched_inner = false;
                    match self.eval(false, cx)? {
                        Eval::Matchable => self.state = State::SkipTest,
                        Eval::NonMatchable => self.state = State::SkipInnerAdvance,
                        Eval::EndOfJoin => {
                            if self.fill_outer && self.outer_row.is_some() {
                                self.state = State::EndInner;
                            } else {
                                return Ok(None);
                            }
                        }
                    }
                }
                State::EndOuter => {
                    if !self.matched_inner {
                        self.matched_inner = true;
                        if let Some(r) = self.fill_inner_row(cx)? {
                            return Ok(Some(r));
                        }
                    }
                    self.inner_row = self.fetch_inner(cx)?;
                    self.matched_inner = false;
                    if self.inner_row.is_none() {
                        return Ok(None);
                    }
                }
                State::EndInner => {
                    if !self.matched_outer {
                        self.matched_outer = true;
                        if let Some(r) = self.fill_outer_row(cx)? {
                            return Ok(Some(r));
                        }
                    }
                    self.outer_row = self.outer.next(cx)?;
                    self.matched_outer = false;
                    if self.outer_row.is_none() {
                        return Ok(None);
                    }
                }
            }
        }
    }
}
