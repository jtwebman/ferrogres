//! Constant folding (optimizer/util/clauses.c `eval_const_expressions`,
//! prep/prepqual.c `negate_clause`), run on the analyzed and rewritten
//! query before planning (`preprocess_expression`): immutable calls of
//! constants are evaluated, strict calls with a NULL constant become NULL,
//! AND/OR/NOT/CASE/COALESCE/NULLIF lose their constant arms, relabels and
//! domain coercions without constraints collapse. Evaluation errors
//! propagate, so `select 1/0` fails while planning, before the row
//! description, as in stock.
//!
//! NOT NULL columns of tables no outer join nulls where the expression
//! is make their NullTests and BooleanTests constant
//! (`expr_is_nonnullable`, `NOTNULL_SOURCE_HASHTABLE`).
//!
//! ponytail: that only in SELECTs, and only for Vars of tables (not of
//! subqueries pulled up later); prosupport simplification only for range element operators, no simplify_aggref; SQL functions are inlined before
//! this by the `inline` module, so their bodies fold here too.

use super::HashSet;
use crate::exec::ExecCx;
use crate::exec::expr::{Layout, compile, expand_function_arguments};
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::Result;
use parser::ast::{BoolExprType, BoolTestType, CoercionForm, NullTestType};
use std::collections::BTreeSet;
use storage::Oid;
use types::{Datum, typoid};

const BOOLEAN_EQUAL_OPERATOR: Oid = 91;
const BOOLEAN_NOT_EQUAL_OPERATOR: Oid = 85;
const RECORDOID: Oid = 2249;
const CSTRINGOID: Oid = crate::exec::typeio::oid::CSTRING;

/// Fold every expression of `q` and of the queries nested in it; with
/// `bound`, the external Params are replaced by those constants (a custom
/// plan of a prepared statement: `PARAM_FLAG_CONST`).
pub(crate) fn fold_query(
    cx: &ExecCx,
    q: &mut Query,
    bound: Option<&[Option<Datum>]>,
) -> Result<()> {
    Ece {
        cx,
        case_val: None,
        bound,
        notnull: HashSet::default(),
        split: false,
    }
    .query(q)
}

/// [`fold_query`] again after the planner pulled
/// up subqueries into `q` (subquery_planner's `preprocess_expression`
/// follows `pull_up_subqueries`). Each WHERE / ON conjunct folds on its
/// own: in stock a pulled-up subquery's WHERE is still its own FromExpr
/// then, so a constant FALSE there doesn't swallow the other quals.
pub(crate) fn refold_query(
    cx: &ExecCx,
    q: &mut Query,
    bound: Option<&[Option<Datum>]>,
) -> Result<()> {
    Ece {
        cx,
        case_val: None,
        bound,
        notnull: HashSet::default(),
        split: true,
    }
    .query(q)
}

/// `eval_const_expressions` of one expression.
pub(crate) fn fold_expr(cx: &ExecCx, e: Expr) -> Result<Expr> {
    Ece {
        cx,
        case_val: None,
        bound: None,
        notnull: HashSet::default(),
        split: false,
    }
    .fold(e)
}

struct Ece<'a, 'b> {
    cx: &'a ExecCx<'b>,
    /// The constant test value of the CASE being simplified.
    case_val: Option<Expr>,
    /// Values of the external Params, for a custom plan.
    bound: Option<&'a [Option<Datum>]>,
    /// The NOT NULL columns (range table index, attnum) of this query
    /// level no outer join nulls where the expression being folded is.
    notnull: HashSet<(usize, i16)>,
    /// Fold WHERE / ON quals conjunct by conjunct ([`refold_query`]).
    split: bool,
}

fn is_const(e: &Expr) -> bool {
    matches!(e, Expr::Const(_))
}

fn is_null_const(e: &Expr) -> bool {
    matches!(e, Expr::Const(c) if c.value.is_none())
}

pub(crate) fn bool_const(v: Option<bool>) -> Expr {
    Expr::Const(Const {
        consttype: typoid::BOOL,
        consttypmod: -1,
        constcollid: 0,
        constlen: 1,
        value: v.map(Datum::from_bool),
        location: Loc(-1),
    })
}

/// `ROW(...) IS [NOT] NULL` as scalar tests of the row's fields
/// (clauses.c eval_const_expressions T_NullTest).
fn row_null_test(r: &RowExpr, n: &NullTest, nonnullable: impl Fn(&Expr) -> bool) -> Expr {
    let is_null = n.nulltesttype == NullTestType::IsNull;
    let mut tests = Vec::new();
    for a in &r.args {
        if let Expr::Const(k) = a {
            if k.value.is_none() != is_null {
                return bool_const(Some(false));
            }
            continue;
        }
        if nonnullable(a) {
            if is_null {
                return bool_const(Some(false));
            }
            continue;
        }
        tests.push(Expr::NullTest(NullTest {
            arg: Box::new(a.clone()),
            nulltesttype: n.nulltesttype,
            argisrow: false,
            location: n.location,
        }));
    }
    match tests.len() {
        0 => bool_const(Some(true)),
        1 => tests.pop().unwrap(),
        _ => bool_expr(BoolExprType::And, tests),
    }
}

/// The NullTests of the whole-row references to relation `rti` (at query
/// depth `depth`) that pull-up replaced with ROWs of the relation's
/// outputs, as fields tests (stock's eval_const_expressions runs after
/// pull_up_subqueries; ours before, which leaves those whole rows alone).
pub(crate) fn expand_whole_row_null_tests(q: &mut Query, depth: u32, rti: usize) {
    fn expr(e: &mut Expr, depth: u32, rti: usize) {
        for c in e.children_mut() {
            expr(c, depth, rti);
        }
        match e {
            Expr::NullTest(n)
                if n.argisrow
                    && matches!(&*n.arg, Expr::Row(r) if r.wholerow.0 == rti && r.wholerow.2 == depth) =>
            {
                let Expr::Row(r) = &*n.arg else {
                    unreachable!()
                };
                *e = row_null_test(r, n, |_| false);
            }
            Expr::SubLink(s) => expand_whole_row_null_tests(&mut s.subselect, depth + 1, rti),
            _ => {}
        }
    }
    q.for_each_expr_mut(|e| {
        expr(e, depth, rti);
    });
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            expand_whole_row_null_tests(sq, depth + 1, rti);
        }
    }
    for c in &mut q.cte_list {
        expand_whole_row_null_tests(&mut c.query, depth + 1, rti);
    }
}

/// The WHERE and every ON clause of `q`.
fn qual_slots(q: &mut Query) -> Vec<&mut Option<Expr>> {
    fn join<'a>(n: &'a mut JoinNode, out: &mut Vec<&'a mut Option<Expr>>) {
        if let JoinNode::Join(j) = n {
            let j = &mut **j;
            join(&mut j.larg, out);
            join(&mut j.rarg, out);
            out.push(&mut j.quals);
        }
    }
    let mut out = vec![&mut q.jointree.quals];
    for n in &mut q.jointree.fromlist {
        join(n, &mut out);
    }
    out
}

/// A `make_andclause` / `make_orclause`.
fn bool_expr(boolop: BoolExprType, args: Vec<Expr>) -> Expr {
    Expr::Bool(BoolExpr {
        boolop,
        args,
        location: Loc(-1),
    })
}

fn make_const(cat: &CatalogSnapshot, typ: Oid, typmod: i32, coll: Oid, v: Option<Datum>) -> Expr {
    Expr::Const(Const {
        consttype: typ,
        consttypmod: typmod,
        constcollid: coll,
        constlen: cat.typ(typ).map_or(-1, |t| t.typlen),
        value: v,
        location: Loc(-1),
    })
}

/// A WHERE / JOIN ON / HAVING qual after folding: `canonicalize_qual`,
/// and a constant TRUE qual is no qual (`make_ands_implicit`).
fn qual(q: &mut Option<Expr>) {
    *q = q.take().map(canonicalize);
    if let Some(Expr::Const(c)) = q
        && c.value.as_ref().is_some_and(|d| d.as_bool())
    {
        *q = None;
    }
}

fn and_args(e: &Expr) -> Option<&[Expr]> {
    match e {
        Expr::Bool(b) if b.boolop == BoolExprType::And => Some(&b.args),
        _ => None,
    }
}

/// `pull_ands` / `pull_ors`: flatten nested `op`s.
fn pull(op: BoolExprType, list: Vec<Expr>) -> Vec<Expr> {
    let mut out = Vec::new();
    for e in list {
        match e {
            Expr::Bool(b) if b.boolop == op => out.extend(pull(op, b.args)),
            e => out.push(e),
        }
    }
    out
}

/// `canonicalize_qual` (`find_duplicate_ors`, prepqual.c) of a WHERE-like
/// qual: constants in its top AND/OR structure go (NULL counts as FALSE
/// there), and ORs lose the terms common to all their arms.
pub(crate) fn canonicalize(e: Expr) -> Expr {
    let Expr::Bool(b) = e else { return e };
    let or = match b.boolop {
        BoolExprType::Or => true,
        BoolExprType::And => false,
        BoolExprType::Not => return Expr::Bool(b),
    };
    let mut list = Vec::new();
    for a in b.args {
        let a = canonicalize(a);
        if let Expr::Const(c) = &a {
            match (or, c.value.as_ref().is_some_and(|d| d.as_bool())) {
                (true, true) => return a,
                (false, false) => return bool_const(Some(false)),
                _ => continue,
            }
        }
        list.push(a);
    }
    if or {
        return process_duplicate_ors(pull(BoolExprType::Or, list));
    }
    let mut list = pull(BoolExprType::And, list);
    match list.len() {
        0 => bool_const(Some(true)),
        1 => list.pop().expect("one clause"),
        _ => bool_expr(BoolExprType::And, list),
    }
}

/// `process_duplicate_ors`: `(A AND B) OR (A AND C)` is `A AND (B OR C)`.
fn process_duplicate_ors(mut orlist: Vec<Expr>) -> Expr {
    match orlist.len() {
        0 => return bool_const(Some(false)),
        1 => return orlist.pop().expect("one clause"),
        _ => {}
    }
    let mut reference: Option<&[Expr]> = None;
    for c in &orlist {
        match and_args(c) {
            Some(a) if reference.is_none_or(|r| a.len() < r.len()) => reference = Some(a),
            Some(_) => {}
            None => {
                reference = Some(std::slice::from_ref(c));
                break;
            }
        }
    }
    let mut winners: Vec<Expr> = Vec::new();
    for r in reference.unwrap_or_default() {
        let win = orlist.iter().all(|c| match and_args(c) {
            Some(a) => a.contains(r),
            None => c == r,
        });
        if win && !winners.contains(r) {
            winners.push(r.clone());
        }
    }
    if winners.is_empty() {
        return bool_expr(BoolExprType::Or, orlist);
    }
    let mut neworlist = Vec::new();
    for c in orlist {
        let rest: Vec<Expr> = match and_args(&c) {
            Some(a) => a.iter().filter(|x| !winners.contains(x)).cloned().collect(),
            None if winners.contains(&c) => Vec::new(),
            None => vec![c],
        };
        match rest.len() {
            // (A AND B) OR A is just A
            0 => {
                neworlist.clear();
                break;
            }
            1 => neworlist.extend(rest),
            _ => neworlist.push(bool_expr(BoolExprType::And, rest)),
        }
    }
    match neworlist.len() {
        0 => {}
        1 => winners.extend(neworlist),
        _ => winners.push(bool_expr(
            BoolExprType::Or,
            pull(BoolExprType::Or, neworlist),
        )),
    }
    if winners.len() == 1 {
        return winners.pop().expect("one clause");
    }
    bool_expr(BoolExprType::And, pull(BoolExprType::And, winners))
}

/// `applyRelabelType` (nodeFuncs.c).
pub(super) fn relabel(
    arg: Expr,
    typ: Oid,
    typmod: i32,
    coll: Oid,
    form: CoercionForm,
    loc: Loc,
) -> Expr {
    let mut arg = arg;
    while let Expr::Relabel(r) = arg {
        arg = *r.arg;
    }
    match arg {
        Expr::Const(mut c) => {
            c.consttype = typ;
            c.consttypmod = typmod;
            c.constcollid = coll;
            Expr::Const(c)
        }
        a if a.typ() == typ && a.typmod() == typmod && a.collation() == coll => a,
        a => Expr::Relabel(RelabelType {
            arg: Box::new(a),
            resulttype: typ,
            resulttypmod: typmod,
            resultcollid: coll,
            relabelformat: form,
            location: loc,
        }),
    }
}

/// `negate_clause` (prepqual.c): `NOT e`, simplified.
pub(crate) fn negate(cat: &CatalogSnapshot, e: Expr) -> Expr {
    let negator = |opno: Oid| {
        cat.oper(opno)
            .map(|o| o.oprnegate)
            .filter(|&n| n != 0)
            .and_then(|n| cat.oper(n).map(|o| (n, o.oprcode)))
    };
    match e {
        Expr::Const(c) => bool_const(c.value.map(|d| !d.as_bool())),
        Expr::Op(mut o) if o.kind == OpKind::Op => match negator(o.opno) {
            Some((n, f)) => {
                o.opno = n;
                o.opfuncid = f;
                Expr::Op(o)
            }
            None => bool_expr(BoolExprType::Not, vec![Expr::Op(o)]),
        },
        Expr::ScalarArrayOp(mut s) => match negator(s.opno) {
            Some((n, f)) => {
                s.opno = n;
                s.opfuncid = f;
                s.use_or = !s.use_or;
                Expr::ScalarArrayOp(s)
            }
            None => bool_expr(BoolExprType::Not, vec![Expr::ScalarArrayOp(s)]),
        },
        Expr::Bool(b) => match b.boolop {
            BoolExprType::And | BoolExprType::Or => {
                let op = if b.boolop == BoolExprType::And {
                    BoolExprType::Or
                } else {
                    BoolExprType::And
                };
                bool_expr(op, b.args.into_iter().map(|a| negate(cat, a)).collect())
            }
            BoolExprType::Not => b.args.into_iter().next().expect("NOT has one argument"),
        },
        Expr::NullTest(mut n) if !n.argisrow => {
            n.nulltesttype = match n.nulltesttype {
                NullTestType::IsNull => NullTestType::IsNotNull,
                NullTestType::IsNotNull => NullTestType::IsNull,
            };
            Expr::NullTest(n)
        }
        Expr::BooleanTest(mut b) => {
            use BoolTestType::*;
            b.booltesttype = match b.booltesttype {
                IsTrue => IsNotTrue,
                IsNotTrue => IsTrue,
                IsFalse => IsNotFalse,
                IsNotFalse => IsFalse,
                IsUnknown => IsNotUnknown,
                IsNotUnknown => IsUnknown,
            };
            Expr::BooleanTest(b)
        }
        e => bool_expr(BoolExprType::Not, vec![e]),
    }
}

impl Ece<'_, '_> {
    fn cat(&self) -> &CatalogSnapshot {
        self.cx.io.cat
    }

    fn query(&mut self, q: &mut Query) -> Result<()> {
        let saved = self.case_val.take();
        // root->hasHavingQual: HAVING makes the query aggregated even if the
        // clause folds away (grouping_planner)
        if q.having_qual.is_some() && q.group_clause.is_empty() && q.grouping_sets.is_empty() {
            q.has_aggs = true;
        }
        for c in &mut q.cte_list {
            self.query(&mut c.query)?;
        }
        let saved_nn = std::mem::take(&mut self.notnull);
        if q.command_type == CmdType::Select {
            let cat = self.cx.io.cat;
            // preprocess_relation_rtes: the NOT NULL columns of tables
            // without inheritance children
            let mut base = HashSet::default();
            // (only the nodes below consult them: skip the catalog
            // lookups for a query without any)
            let consulted = {
                let mut found = false;
                walk_query(q, 0, &mut |e, _| {
                    found |= matches!(
                        e,
                        Expr::NullTest(_) | Expr::BooleanTest(_) | Expr::Coalesce(_)
                    ) || matches!(e, Expr::Op(o) if o.kind == OpKind::Distinct);
                    !found
                });
                found
            };
            for (i, rte) in q.rtable.iter().enumerate().filter(|_| consulted) {
                if let RteKind::Relation {
                    relid,
                    relkind,
                    inh,
                    ..
                } = rte.kind
                    && (!inh
                        || relkind == b'p'
                        || !cat.rel(relid).is_some_and(|r| r.relhassubclass))
                {
                    for a in cat.columns(relid) {
                        if cat.att_not_null_valid(a) && !a.attisdropped {
                            base.insert((i + 1, a.attnum));
                        }
                    }
                }
            }
            // each ON clause first, with the relations nulled below it
            fn on_quals(
                ece: &mut Ece,
                n: &mut JoinNode,
                base: &HashSet<(usize, i16)>,
            ) -> Result<()> {
                let JoinNode::Join(j) = n else { return Ok(()) };
                on_quals(ece, &mut j.larg, base)?;
                on_quals(ece, &mut j.rarg, base)?;
                let mut nulled = BTreeSet::new();
                super::nullable(&j.larg, &mut nulled);
                super::nullable(&j.rarg, &mut nulled);
                ece.notnull = (base.iter())
                    .filter(|(r, _)| !nulled.contains(r))
                    .copied()
                    .collect();
                ece.fold_qual(&mut j.quals)
            }
            for n in &mut q.jointree.fromlist {
                on_quals(self, n, &base)?;
            }
            let mut nulled = BTreeSet::new();
            (q.jointree.fromlist.iter()).for_each(|n| super::nullable(n, &mut nulled));
            base.retain(|(r, _)| !nulled.contains(r));
            self.notnull = base;
            self.fold_qual(&mut q.jointree.quals)?;
            // grouping sets null the grouped columns above them; else a
            // grouped column is its expression
            if q.grouping_sets.is_empty() {
                for (g, rte) in q.rtable.iter().enumerate() {
                    if let RteKind::Group { exprs } = &rte.kind {
                        for (k, e) in exprs.iter().enumerate() {
                            if self.nonnullable(e) {
                                self.notnull.insert((g + 1, k as i16 + 1));
                            }
                        }
                    }
                }
            } else {
                self.notnull.clear();
            }
        }
        // (split: the quals are folded already, conjunct by conjunct)
        let split = self.split && q.command_type == CmdType::Select;
        let held: Vec<Option<Expr>> = match split {
            true => qual_slots(q).into_iter().map(Option::take).collect(),
            false => Vec::new(),
        };
        let mut res = Ok(());
        q.for_each_expr_mut(|e| {
            if res.is_ok() {
                res = self.fold_mut(e);
            }
        });
        res?;
        if split {
            qual_slots(q)
                .into_iter()
                .zip(held)
                .for_each(|(s, w)| *s = w);
        }
        self.notnull = saved_nn;
        if let Some(oc) = &mut q.on_conflict {
            for (_, e) in &mut oc.set {
                self.fold_mut(e)?;
            }
            if let Some(w) = &mut oc.where_clause {
                self.fold_mut(w)?;
            }
            qual(&mut oc.where_clause);
        }
        fn join_quals(n: &mut JoinNode) {
            if let JoinNode::Join(j) = n {
                join_quals(&mut j.larg);
                join_quals(&mut j.rarg);
                qual(&mut j.quals);
            }
        }
        if !split {
            q.jointree.fromlist.iter_mut().for_each(join_quals);
            qual(&mut q.jointree.quals);
        }
        qual(&mut q.having_qual);
        for rte in &mut q.rtable {
            match &mut rte.kind {
                RteKind::Subquery(sq) => self.query(sq)?,
                // preprocess_function_rtes
                RteKind::Function { functions, .. } => {
                    for f in functions {
                        self.fold_mut(&mut f.funcexpr)?;
                    }
                }
                _ => {}
            }
        }
        self.case_val = saved;
        Ok(())
    }

    /// `expr_is_nonnullable` (`NOTNULL_SOURCE_HASHTABLE`).
    fn nonnullable(&self, e: &Expr) -> bool {
        match e {
            Expr::Var(v) => {
                v.varlevelsup == 0
                    && v.varreturningtype == ReturningType::Default
                    && v.varattno != 0
                    && self.notnull.contains(&(v.varno, v.varattno))
            }
            Expr::Const(k) => k.value.is_some(),
            Expr::Coalesce(c) => c.args.iter().any(|a| self.nonnullable(a)),
            Expr::MinMax(m) => m.args.iter().any(|a| self.nonnullable(a)),
            Expr::Case(c) => {
                self.nonnullable(&c.defresult) && c.args.iter().all(|w| self.nonnullable(&w.result))
            }
            Expr::Array(_) | Expr::NullTest(_) | Expr::BooleanTest(_) => true,
            Expr::Relabel(r) => self.nonnullable(&r.arg),
            _ => false,
        }
    }

    /// A WHERE / ON qual; split: each conjunct folded and canonicalized
    /// on its own, TRUE ones dropped ([`refold_query`]).
    fn fold_qual(&mut self, w: &mut Option<Expr>) -> Result<()> {
        if !self.split {
            return w.as_mut().map_or(Ok(()), |e| self.fold_mut(e));
        }
        let Some(e) = w.take() else { return Ok(()) };
        let mut cs = Vec::new();
        super::conjuncts(e, &mut cs);
        let mut out = Vec::new();
        for c in cs {
            let mut c = Some(self.fold(c)?);
            qual(&mut c);
            if let Some(c) = c {
                super::conjuncts(c, &mut out);
            }
        }
        *w = (!out.is_empty()).then(|| super::sublinks::and_of(out));
        Ok(())
    }

    fn fold_mut(&mut self, e: &mut Expr) -> Result<()> {
        let x = std::mem::replace(e, bool_const(None));
        *e = self.fold(x)?;
        Ok(())
    }

    fn fold_all(&mut self, mut args: Vec<Expr>) -> Result<Vec<Expr>> {
        // (in place: no collect through a fallible iterator per call)
        for a in &mut args {
            self.fold_mut(a)?;
        }
        Ok(args)
    }

    /// `evaluate_expr`: run `e` (all constant inputs) now. An expression
    /// the executor can't compile is left for execution to report.
    fn evaluate(&self, e: Expr) -> Result<Expr> {
        let cat = self.cat();
        let Ok(st) = compile(cat, &e, &Layout::new()) else {
            return Ok(e);
        };
        let v = st.eval(&[], self.cx, None)?;
        Ok(make_const(cat, e.typ(), e.typmod(), e.collation(), v))
    }

    fn immutable(&self, f: Oid) -> bool {
        self.cat().proc(f).is_some_and(|p| p.provolatile == b'i')
    }

    /// `evaluate_function`: `node` is a call of `funcid` with (simplified)
    /// `args`; a constant if it can be computed now.
    fn eval_function(&self, funcid: Oid, node: Expr) -> Result<Expr> {
        let args: &[Expr] = match &node {
            Expr::Func(f) => &f.args,
            Expr::Op(o) => &o.args,
            _ => &[],
        };
        let Some(p) = self.cat().proc(funcid) else {
            return Ok(node);
        };
        if p.proretset || p.prorettype == RECORDOID {
            return Ok(node);
        }
        if p.proisstrict && args.iter().any(is_null_const) {
            let (t, m, c) = (node.typ(), node.typmod(), node.collation());
            return Ok(make_const(self.cat(), t, m, c, None));
        }
        if !args.iter().all(is_const) || p.provolatile != b'i' {
            return Ok(node);
        }
        self.evaluate(node)
    }

    /// `eval_const_expressions_mutator`.
    fn fold(&mut self, e: Expr) -> Result<Expr> {
        errors::check_stack_depth()?;
        Ok(match e {
            Expr::Var(_)
            | Expr::Const(_)
            | Expr::CoerceToDomainValue(_)
            | Expr::SqlValueFunction(_)
            | Expr::NextValue(_)
            | Expr::MergeSupportFunc(_)
            | Expr::CurrentOf(_)
            | Expr::SubPlan(_) => e,
            // eval_const_expressions_mutator T_Param with PARAM_FLAG_CONST
            Expr::Param(p) => match self.bound.and_then(|b| b.get(p.paramid.wrapping_sub(1))) {
                Some(v) if p.paramkind == ParamKind::Extern => make_const(
                    self.cat(),
                    p.paramtype,
                    p.paramtypmod,
                    p.paramcollid,
                    v.clone(),
                ),
                _ => Expr::Param(p),
            },
            Expr::CaseTest(_) => self.case_val.clone().unwrap_or(e),
            // JSON_ARRAY(query) is its executable form (the COALESCE).
            Expr::JsonConstructor(c) if c.ctype == JsonCtorType::ArrayQuery => {
                self.fold(c.func.expect("JSON_ARRAY(query) has func"))?
            }
            // The coercion is left alone: its CaseTest is the node's own.
            Expr::JsonConstructor(mut c) => {
                c.args = std::mem::take(&mut c.args)
                    .into_iter()
                    .map(|a| self.fold(a))
                    .collect::<Result<_>>()?;
                if let Some(f) = c.func.take() {
                    c.func = Some(self.fold(f)?);
                }
                Expr::JsonConstructor(c)
            }
            Expr::JsonValueExpr(mut j) => {
                // A constant formatted_expr stands for the whole node.
                if let Some(f) = j.formatted_expr.take() {
                    let f = self.fold(f)?;
                    if matches!(f, Expr::Const(_)) {
                        return Ok(f);
                    }
                    j.formatted_expr = Some(f);
                }
                j.raw_expr = self.fold(j.raw_expr)?;
                Expr::JsonValueExpr(j)
            }
            Expr::JsonExpr(mut j) => {
                j.formatted_expr = self.fold(j.formatted_expr)?;
                j.path_spec = self.fold(j.path_spec)?;
                j.passing_values = std::mem::take(&mut j.passing_values)
                    .into_iter()
                    .map(|a| self.fold(a))
                    .collect::<Result<_>>()?;
                for b in [&mut j.on_empty, &mut j.on_error].into_iter().flatten() {
                    if let Some(e) = b.expr.take() {
                        b.expr = Some(self.fold(e)?);
                    }
                }
                Expr::JsonExpr(j)
            }
            Expr::JsonIsPredicate(mut p) => {
                p.expr = self.fold(p.expr)?;
                Expr::JsonIsPredicate(p)
            }
            Expr::XmlExpr(mut x) => {
                x.args = std::mem::take(&mut x.args)
                    .into_iter()
                    .map(|a| self.fold(a))
                    .collect::<Result<_>>()?;
                // xmlexpr_is_immutable: all but XMLELEMENT and XMLFOREST,
                // which call other types' output functions
                use parser::ast::XmlExprOp as O;
                if !matches!(x.op, O::Element | O::Forest) && x.args.iter().all(is_const) {
                    self.evaluate(Expr::XmlExpr(x))?
                } else {
                    Expr::XmlExpr(x)
                }
            }
            Expr::NamedArg(mut n) => {
                n.arg = self.fold(n.arg)?;
                Expr::NamedArg(n)
            }
            Expr::SubLink(mut s) => {
                if let Some(t) = s.testexpr.take() {
                    s.testexpr = Some(self.fold(t)?);
                }
                self.query(&mut s.subselect)?;
                Expr::SubLink(s)
            }
            Expr::Func(mut f) => {
                let nargs = self.cat().proc(f.funcid).map_or(0, |p| p.pronargs as usize);
                if f.args.len() < nargs || f.args.iter().any(|a| matches!(a, Expr::NamedArg(_))) {
                    f.args = expand_function_arguments(self.cat(), &f)?;
                }
                f.args = self.fold_all(std::mem::take(&mut f.args))?;
                let id = f.funcid;
                let e = self.eval_function(id, Expr::Func(f))?;
                match &e {
                    Expr::Func(f) => self.simplify_support(id, &f.args).unwrap_or(e),
                    _ => e,
                }
            }
            Expr::Op(mut o) => {
                o.args = self.fold_all(std::mem::take(&mut o.args))?;
                match o.kind {
                    OpKind::Op => self.fold_op(o)?,
                    OpKind::Distinct => self.fold_distinct(o)?,
                    OpKind::NullIf => {
                        if o.args.iter().any(is_null_const) {
                            let tm = o.args[0].typmod();
                            let a = o.args.swap_remove(0);
                            relabel(
                                a,
                                o.opresulttype,
                                tm,
                                o.opcollid,
                                CoercionForm::ImplicitCast,
                                Loc(-1),
                            )
                        } else if o.args.iter().all(is_const) && self.immutable(o.opfuncid) {
                            self.evaluate(Expr::Op(o))?
                        } else {
                            Expr::Op(o)
                        }
                    }
                }
            }
            Expr::ScalarArrayOp(mut s) => {
                s.args = self.fold_all(std::mem::take(&mut s.args))?;
                if s.args.iter().all(is_const) && self.immutable(s.opfuncid) {
                    self.evaluate(Expr::ScalarArrayOp(s))?
                } else {
                    Expr::ScalarArrayOp(s)
                }
            }
            Expr::Bool(b) => match b.boolop {
                BoolExprType::Not => {
                    let a = b.args.into_iter().next().expect("NOT has one argument");
                    let a = self.fold(a)?;
                    negate(self.cat(), a)
                }
                op => self.fold_and_or(op, b.args)?,
            },
            Expr::Relabel(r) => {
                let a = self.fold(*r.arg)?;
                relabel(
                    a,
                    r.resulttype,
                    r.resulttypmod,
                    r.resultcollid,
                    r.relabelformat,
                    r.location,
                )
            }
            Expr::Returning(mut r) => {
                r.retexpr = self.fold(r.retexpr)?;
                Expr::Returning(r)
            }
            Expr::Collate(c) => {
                let a = self.fold(*c.arg)?;
                let (t, m) = (a.typ(), a.typmod());
                relabel(a, t, m, c.coll_oid, CoercionForm::ImplicitCast, c.location)
            }
            Expr::CoerceViaIO(mut c) => {
                *c.arg = self.fold(*c.arg)?;
                let cat = self.cat();
                let out = cat.typ(c.arg.typ()).map_or(0, |t| t.typoutput);
                let inp = cat.typ(c.resulttype).map_or(0, |t| t.typinput);
                let strict = |f| cat.proc(f).is_some_and(|p| p.proisstrict);
                match &*c.arg {
                    Expr::Const(k) if k.value.is_none() && strict(out) && strict(inp) => {
                        make_const(cat, c.resulttype, -1, c.resultcollid, None)
                    }
                    Expr::Const(_) if self.immutable(out) && self.immutable(inp) => {
                        self.evaluate(Expr::CoerceViaIO(c))?
                    }
                    // clauses.c T_CoerceViaIO: the output function folds, the
                    // input function runs at execution on the cstring constant
                    Expr::Const(k) if self.immutable(out) && k.consttype != CSTRINGOID => {
                        let to_cstring = Expr::CoerceViaIO(CoerceViaIO {
                            arg: c.arg.clone(),
                            resulttype: CSTRINGOID,
                            resultcollid: 0,
                            coerceformat: c.coerceformat,
                            location: c.location,
                        });
                        *c.arg = self.evaluate(to_cstring)?;
                        Expr::CoerceViaIO(c)
                    }
                    _ => Expr::CoerceViaIO(c),
                }
            }
            // clauses.c T_ConvertRowtypeExpr: nested conversions go straight
            // from the leaf row to the topmost type
            Expr::ConvertRowtype(mut c) => {
                c.arg = self.fold(c.arg)?;
                if let Expr::ConvertRowtype(inner) = c.arg {
                    if c.convertformat == CoercionForm::ImplicitCast {
                        c.convertformat = inner.convertformat;
                    }
                    c.arg = inner.arg;
                }
                if is_const(&c.arg) {
                    self.evaluate(Expr::ConvertRowtype(c))?
                } else {
                    Expr::ConvertRowtype(c)
                }
            }
            Expr::ArrayCoerce(mut a) => {
                *a.arg = self.fold(*a.arg)?;
                let saved = self.case_val.take();
                *a.elemexpr = self.fold(*a.elemexpr)?;
                self.case_val = saved;
                if is_const(&a.arg)
                    && !matches!(*a.elemexpr, Expr::CoerceToDomain(_))
                    && crate::inline::volatility(self.cat(), &a.elemexpr) == b'i'
                {
                    self.evaluate(Expr::ArrayCoerce(a))?
                } else {
                    Expr::ArrayCoerce(a)
                }
            }
            Expr::Case(c) => self.fold_case(c)?,
            Expr::Coalesce(c) => {
                // exprTypmod of the unsimplified node
                let orig_tm = Expr::Coalesce(c.clone()).typmod();
                let mut args = Vec::new();
                for a in c.args {
                    let a = self.fold(a)?;
                    match &a {
                        Expr::Const(k) if k.value.is_none() => continue,
                        Expr::Const(_) => {
                            args.push(a);
                            break;
                        }
                        // later arguments are never reached
                        _ if self.nonnullable(&a) => {
                            args.push(a);
                            break;
                        }
                        _ => args.push(a),
                    }
                }
                match args.len() {
                    0 => make_const(self.cat(), c.coalescetype, -1, c.coalescecollid, None),
                    1 => {
                        let a = args.pop().expect("one argument");
                        relabel(
                            a,
                            c.coalescetype,
                            orig_tm,
                            c.coalescecollid,
                            CoercionForm::ImplicitCast,
                            Loc(-1),
                        )
                    }
                    _ => Expr::Coalesce(CoalesceExpr { args, ..c }),
                }
            }
            e @ (Expr::Array(_) | Expr::Row(_) | Expr::MinMax(_) | Expr::SubscriptingRef(_)) => {
                let mut e = e;
                for c in e.children_mut() {
                    self.fold_mut(c)?;
                }
                if e.children().into_iter().all(is_const) {
                    self.evaluate(e)?
                } else {
                    e
                }
            }
            Expr::NullTest(mut n) => {
                *n.arg = self.fold(*n.arg)?;
                // clauses.c: ROW(...) IS [NOT] NULL as scalar tests of its
                // fields (not a whole-row reference, a Var upstream: a
                // subquery's is expanded when pull-up replaces it)
                if n.argisrow
                    && let Expr::Row(r) = &*n.arg
                    && !(r.row_format == CoercionForm::ImplicitCast
                        && r.row_typeid != RECORDOID
                        && r.colnames.is_empty())
                    && r.table_whole_row().is_none()
                {
                    return Ok(row_null_test(r, &n, |a| self.nonnullable(a)));
                }
                match &*n.arg {
                    Expr::Const(k) if !n.argisrow => bool_const(Some(match n.nulltesttype {
                        NullTestType::IsNull => k.value.is_none(),
                        NullTestType::IsNotNull => k.value.is_some(),
                    })),
                    a if !n.argisrow && self.nonnullable(a) => {
                        bool_const(Some(n.nulltesttype == NullTestType::IsNotNull))
                    }
                    _ => Expr::NullTest(n),
                }
            }
            Expr::BooleanTest(mut b) => {
                *b.arg = self.fold(*b.arg)?;
                if self.nonnullable(&b.arg) {
                    use BoolTestType::*;
                    return Ok(match b.booltesttype {
                        IsTrue | IsNotFalse => *b.arg,
                        IsFalse | IsNotTrue => negate(self.cat(), *b.arg),
                        IsUnknown => bool_const(Some(false)),
                        IsNotUnknown => bool_const(Some(true)),
                    });
                }
                match &*b.arg {
                    Expr::Const(k) => {
                        let v = k.value.as_ref().map(|d| d.as_bool());
                        use BoolTestType::*;
                        bool_const(Some(match b.booltesttype {
                            IsTrue => v == Some(true),
                            IsNotTrue => v != Some(true),
                            IsFalse => v == Some(false),
                            IsNotFalse => v != Some(false),
                            IsUnknown => v.is_none(),
                            IsNotUnknown => v.is_some(),
                        }))
                    }
                    _ => Expr::BooleanTest(b),
                }
            }
            Expr::CoerceToDomain(mut d) => {
                *d.arg = self.fold(*d.arg)?;
                let (notnull, checks) =
                    crate::exec::expr::domain_constraints(self.cat(), d.resulttype)?;
                if !notnull && checks.is_empty() {
                    relabel(
                        *d.arg,
                        d.resulttype,
                        d.resulttypmod,
                        d.resultcollid,
                        d.coercionformat,
                        d.location,
                    )
                } else {
                    Expr::CoerceToDomain(d)
                }
            }
            // GROUPING()'s arguments are never evaluated.
            Expr::GroupingFunc(_) => e,
            Expr::Aggref(mut a) => {
                a.aggdirectargs = self.fold_all(std::mem::take(&mut a.aggdirectargs))?;
                for t in &mut a.args {
                    self.fold_mut(&mut t.expr)?;
                }
                if let Some(f) = &mut a.aggfilter {
                    self.fold_mut(f)?;
                }
                Expr::Aggref(a)
            }
            Expr::RowCompare(mut r) => {
                r.largs = self.fold_all(std::mem::take(&mut r.largs))?;
                r.rargs = self.fold_all(std::mem::take(&mut r.rargs))?;
                Expr::RowCompare(r)
            }
            Expr::FieldSelect(mut f) => {
                self.fold_mut(&mut f.arg)?;
                // a field of a ROW (a whole-row reference here) is that
                // argument (rowtype_field_matches: of the same type)
                // (not of an uplevel whole-row Var: it may be scheduled at
                // the outer scan already)
                if let Expr::Row(r) = &f.arg
                    && !(r.wholerow.0 != 0 && r.wholerow.2 > 0)
                    && let Some(fld) = (f.fieldnum > 0)
                        .then(|| r.args.get(f.fieldnum as usize - 1))
                        .flatten()
                    && fld.typ() == f.resulttype
                    && fld.typmod() == f.resulttypmod
                    && fld.collation() == f.resultcollid
                {
                    return Ok(fld.clone());
                }
                Expr::FieldSelect(f)
            }
            Expr::FieldStore(mut f) => {
                self.fold_mut(&mut f.arg)?;
                f.newvals = self.fold_all(std::mem::take(&mut f.newvals))?;
                Expr::FieldStore(f)
            }
            Expr::WindowFunc(mut w) => {
                // clauses.c: defaults and named arguments, like a FuncExpr's
                let nargs = self
                    .cat()
                    .proc(w.winfnoid)
                    .map_or(0, |p| p.pronargs as usize);
                if w.args.len() < nargs || w.args.iter().any(|a| matches!(a, Expr::NamedArg(_))) {
                    w.args = crate::exec::expr::expand_args(self.cat(), w.winfnoid, &w.args)?;
                }
                w.args = self.fold_all(std::mem::take(&mut w.args))?;
                if let Some(f) = &mut w.aggfilter {
                    self.fold_mut(f)?;
                }
                Expr::WindowFunc(w)
            }
        })
    }

    /// `SupportRequestSimplify` (rangetypes.c `elem_contained_by_range_support`,
    /// `range_contains_elem_support`, `find_simplified_clause`): `elem <@ range`
    /// of a constant range as comparisons with its bounds.
    /// ponytail: of the built-in ones only the range element support
    /// functions; an extension's support function as it says.
    fn simplify_support(&self, funcid: Oid, args: &[Expr]) -> Option<Expr> {
        let cat = self.cat();
        if let Some(s) = super::support::ext_support(cat, funcid) {
            let col = &super::support::no_col;
            let cpu = super::support::CPU_OPERATOR_COST;
            let coll = args.iter().map(|e| e.collation()).find(|c| *c != 0);
            let x = super::support::with_call(
                cat,
                funcid,
                args,
                coll.unwrap_or(0),
                col,
                cpu,
                |cx, c| s.simplify(cx, c),
            )?;
            return super::support::host_expr(cat, &x, args);
        }
        let (range, elem) = match super::support::internal_support(cat, funcid) {
            "elem_contained_by_range_support" => (args.get(1)?, args.first()?),
            "range_contains_elem_support" => (args.first()?, args.get(1)?),
            _ => return None,
        };
        let Expr::Const(rc) = range else { return None };
        let rngtypid = range.typ();
        let r = cat.range(rngtypid)?;
        let rcx = crate::exec::rangefuncs::range_cx(cat, rngtypid).ok()?;
        let rng = types::range::Range::decode(rc.value.as_ref()?.as_bytes(), &rcx.info()).ok()?;
        if rng.empty {
            return Some(bool_const(Some(false)));
        }
        if rng.lower.infinite && rng.upper.infinite {
            return Some(bool_const(Some(true)));
        }
        if !rng.lower.infinite && !rng.upper.infinite {
            // the element expression is evaluated twice
            if crate::inline::volatility(cat, elem) == b'v' {
                return None;
            }
            fn subq(e: &Expr) -> bool {
                matches!(e, Expr::SubLink(_) | Expr::SubPlan(_))
                    || e.children().into_iter().any(subq)
            }
            if subq(elem) {
                return None;
            }
            let params = super::cost::Params::default();
            let mut c = super::cost::QualCost::default();
            params.expr_cost(cat, elem, &mut c, &|_| super::cost::QualCost::default());
            if c.startup + c.per_tuple > 10.0 * params.cpu_operator_cost {
                return None;
            }
        }
        let fam = cat.opclass(r.rngsubopc)?.opcfamily;
        let et = cat.typ(r.rngsubtype)?;
        let build = |b: &types::range::Bound, lower: bool| -> Option<Expr> {
            let strat = match (lower, b.inclusive) {
                (true, true) => 4,
                (true, false) => 5,
                (false, true) => 2,
                (false, false) => 1,
            };
            let opno = cat.amop(fam, r.rngsubtype, r.rngsubtype, strat)?.amopopr;
            Some(Expr::Op(OpExpr {
                kind: OpKind::Op,
                opno,
                opfuncid: cat.oper(opno)?.oprcode,
                opresulttype: typoid::BOOL,
                opretset: false,
                opcollid: 0,
                inputcollid: r.rngcollation,
                args: vec![
                    elem.clone(),
                    Expr::Const(Const {
                        consttype: r.rngsubtype,
                        consttypmod: -1,
                        constcollid: et.typcollation,
                        constlen: et.typlen,
                        value: Some(b.val.clone()),
                        location: Loc(-1),
                    }),
                ],
                location: Loc(-1),
            }))
        };
        let lo = if rng.lower.infinite {
            None
        } else {
            Some(build(&rng.lower, true)?)
        };
        let hi = if rng.upper.infinite {
            None
        } else {
            Some(build(&rng.upper, false)?)
        };
        Some(match (lo, hi) {
            (Some(a), Some(b)) => bool_expr(BoolExprType::And, vec![a, b]),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => return None,
        })
    }

    fn fold_op(&mut self, o: OpExpr) -> Result<Expr> {
        if o.opretset {
            return Ok(Expr::Op(o));
        }
        let f = o.opfuncid;
        let e = self.eval_function(f, Expr::Op(o))?;
        let Expr::Op(o) = e else { return Ok(e) };
        if let Some(s) = self.simplify_support(f, &o.args) {
            return Ok(s);
        }
        // simplify_boolean_equality: `x = true` is `x`, `x = false` is `NOT x`
        if (o.opno == BOOLEAN_EQUAL_OPERATOR || o.opno == BOOLEAN_NOT_EQUAL_OPERATOR)
            && o.args.len() == 2
        {
            let mut args = o.args.clone();
            let k = if is_const(&args[0]) {
                Some(args.remove(0))
            } else if is_const(&args[1]) {
                args.pop()
            } else {
                None
            };
            if let Some(Expr::Const(k)) = k {
                let other = args.pop().expect("two arguments");
                let v = k.value.is_some_and(|d| d.as_bool());
                return Ok(if v == (o.opno == BOOLEAN_EQUAL_OPERATOR) {
                    other
                } else {
                    negate(self.cat(), other)
                });
            }
        }
        Ok(Expr::Op(o))
    }

    /// `IS DISTINCT FROM`: constant inputs fold; a NULL constant against a
    /// (maybe nullable) expression becomes `IS NOT NULL`.
    fn fold_distinct(&mut self, o: OpExpr) -> Result<Expr> {
        let nulls = o.args.iter().filter(|a| is_null_const(a)).count();
        if o.args.iter().all(is_const) {
            if nulls == o.args.len() {
                return Ok(bool_const(Some(false)));
            }
            if nulls > 0 {
                return Ok(bool_const(Some(true)));
            }
            if !self.immutable(o.opfuncid) {
                return Ok(Expr::Op(o));
            }
            let eq = Expr::Op(OpExpr {
                kind: OpKind::Op,
                ..o.clone()
            });
            return Ok(match self.evaluate(eq)? {
                Expr::Const(c) => bool_const(c.value.map(|d| !d.as_bool())),
                _ => Expr::Op(o),
            });
        }
        // all non-constant inputs non-nullable: TRUE against a NULL, else
        // the inequality
        if (o.args.iter()).all(|a| is_const(a) || self.nonnullable(a)) {
            if nulls > 0 {
                return Ok(bool_const(Some(true)));
            }
            let eq = Expr::Op(OpExpr {
                kind: OpKind::Op,
                ..o
            });
            return self.fold(negate(self.cat(), eq));
        }
        if nulls > 0 {
            let loc = o.location;
            let arg = o
                .args
                .into_iter()
                .find(|a| !is_const(a))
                .expect("a non-constant argument");
            return self.fold(Expr::NullTest(NullTest {
                arg: Box::new(arg),
                nulltesttype: NullTestType::IsNotNull,
                argisrow: false,
                location: loc,
            }));
        }
        Ok(Expr::Op(o))
    }

    /// `simplify_and_arguments` / `simplify_or_arguments` and the AND/OR
    /// cases: nested ANDs (ORs) are flattened; for AND a TRUE input is
    /// dropped and FALSE decides the result (OR: the other way round); one
    /// NULL input is kept.
    fn fold_and_or(&mut self, op: BoolExprType, args: Vec<Expr>) -> Result<Expr> {
        let and = op == BoolExprType::And;
        let mut todo: std::collections::VecDeque<Expr> = args.into();
        let (mut out, mut have_null) = (Vec::new(), false);
        while let Some(a) = todo.pop_front() {
            let a = match a {
                Expr::Bool(b) if b.boolop == op => {
                    b.args.into_iter().rev().for_each(|x| todo.push_front(x));
                    continue;
                }
                a => self.fold(a)?,
            };
            match a {
                Expr::Bool(b) if b.boolop == op => {
                    b.args.into_iter().rev().for_each(|x| todo.push_front(x));
                }
                Expr::Const(c) => match c.value {
                    None => have_null = true,
                    Some(d) if d.as_bool() != and => return Ok(bool_const(Some(!and))),
                    Some(_) => {}
                },
                a => out.push(a),
            }
        }
        if have_null {
            out.push(bool_const(None));
        }
        Ok(match out.len() {
            0 => bool_const(Some(and)),
            1 => out.pop().expect("one argument"),
            _ => bool_expr(op, out),
        })
    }

    fn fold_case(&mut self, c: CaseExpr) -> Result<Expr> {
        let typmod = Expr::Case(c.clone()).typmod();
        let mut arg = match c.arg {
            Some(a) => Some(Box::new(self.fold(*a)?)),
            None => None,
        };
        let saved = self.case_val.take();
        if arg.as_deref().is_some_and(is_const) {
            self.case_val = arg.take().map(|a| *a);
        }
        let mut whens = Vec::new();
        let mut defresult = None;
        for w in c.args {
            let cond = self.fold(w.expr)?;
            let always = match &cond {
                Expr::Const(k) if !k.value.as_ref().is_some_and(|d| d.as_bool()) => continue,
                Expr::Const(_) => true,
                _ => false,
            };
            let result = self.fold(w.result)?;
            if always {
                defresult = Some(result);
                break;
            }
            whens.push(CaseWhen {
                expr: cond,
                result,
                location: w.location,
            });
        }
        let defresult = match defresult {
            Some(d) => d,
            None => self.fold(*c.defresult)?,
        };
        self.case_val = saved;
        Ok(if whens.is_empty() {
            relabel(
                defresult,
                c.casetype,
                typmod,
                c.casecollid,
                CoercionForm::ImplicitCast,
                Loc(-1),
            )
        } else {
            Expr::Case(CaseExpr {
                arg,
                args: whens,
                defresult: Box::new(defresult),
                ..c
            })
        })
    }
}

/// `contain_leaked_vars` (clauses.c): whether `e` passes a Var to a
/// function that isn't leakproof (one that could reveal its argument,
/// e.g. in an error message), or contains a node that might.
pub(crate) fn contain_leaked_vars(cat: &CatalogSnapshot, e: &Expr) -> bool {
    let leaky = |f: Oid| !cat.proc(f).is_some_and(|p| p.proleakproof);
    let has_var = |e: &Expr| e.has_vars();
    let here = match e {
        Expr::Var(_)
        | Expr::Const(_)
        | Expr::Param(_)
        | Expr::Array(_)
        | Expr::FieldSelect(_)
        | Expr::FieldStore(_)
        | Expr::NamedArg(_)
        | Expr::Bool(_)
        | Expr::Relabel(_)
        | Expr::ConvertRowtype(_)
        | Expr::Collate(_)
        | Expr::Returning(_)
        | Expr::Case(_)
        | Expr::CaseTest(_)
        | Expr::Row(_)
        | Expr::SqlValueFunction(_)
        | Expr::NullTest(_)
        | Expr::BooleanTest(_)
        | Expr::NextValue(_) => false,
        Expr::Func(f) => leaky(f.funcid) && has_var(e),
        Expr::Op(o) => leaky(o.opfuncid) && has_var(e),
        Expr::ScalarArrayOp(o) => leaky(o.opfuncid) && has_var(e),
        Expr::CoerceViaIO(c) => {
            let input = cat.typ(c.resulttype).map_or(0, |t| t.typinput);
            let output = cat.typ(c.arg.typ()).map_or(0, |t| t.typoutput);
            (leaky(input) || leaky(output)) && has_var(e)
        }
        // check_functions_in_node has nothing for it; the element
        // expression below is checked on its own.
        Expr::ArrayCoerce(_) => false,
        // Array and jsonb subscripting: fetching is leakproof (a bad
        // subscript gives NULL), assigning isn't.
        Expr::SubscriptingRef(s) => s.refassgnexpr.is_some() && has_var(e),
        Expr::RowCompare(r) => {
            r.opnos
                .iter()
                .zip(r.largs.iter().zip(&r.rargs))
                .any(|(&op, (l, r))| {
                    leaky(cat.oper(op).map_or(0, |o| o.oprcode)) && (has_var(l) || has_var(r))
                })
        }
        Expr::MinMax(m) => {
            let cmp = cat
                .default_opclass(m.minmaxtype, crate::analyze::BTREE_AM_OID)
                .ok()
                .flatten()
                .and_then(|o| cat.opclass(o))
                .and_then(|o| cat.amproc(o.opcfamily, o.opcintype, o.opcintype, 1))
                .map_or(0, |p| p.amproc);
            leaky(cmp) && has_var(e)
        }
        Expr::CurrentOf(_) => return false,
        // an initplan: stock's is a Param (its test expression stays)
        Expr::SubPlan(sp) if crate::explain::is_init_plan(sp) => {
            return sp
                .testexpr
                .as_ref()
                .is_some_and(|t| contain_leaked_vars(cat, t));
        }
        // Anything else might call a function on its input.
        _ => return true,
    };
    here || e
        .children()
        .into_iter()
        .any(|c| contain_leaked_vars(cat, c))
}
