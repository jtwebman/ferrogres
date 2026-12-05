//! Collation assignment: src/backend/parser/parse_collate.c. Leaves (Var,
//! Const, CaseTestExpr) get their collation when they are made; this pass
//! derives everything above them, bottom up. Only implicit collations
//! exist (COLLATE gives Explicit).
//!
//! Not here: the "collation mismatch between implicit collations" error
//! for ORDER BY of a conflicting expression (we leave the collation 0).

use crate::nodes::*;
use catalog::CatalogSnapshot;
use storage::Oid;

const DEFAULT_COLLATION_OID: Oid = 100;

#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Strength {
    None,
    Implicit,
    Conflict,
    /// COLLATE; two different ones are an error (`CollErr`).
    Explicit,
}

/// A collation mismatch error: explicit (thrown at once) or implicit
/// (thrown where a collation is needed); the two collations and the position.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CollErr(Oid, Oid, i32, bool);

impl CollErr {
    pub(crate) fn into_error(self, cx: &crate::analyze::Cx) -> errors::PgError {
        let name = |o: Oid| {
            cx.cat
                .collation(o)
                .map_or(String::new(), |c| c.collname.clone())
        };
        let e = if self.3 {
            errors::error!(
                errors::sqlstate::COLLATION_MISMATCH,
                "collation mismatch between implicit collations \"%s\" and \"%s\"",
                name(self.0),
                name(self.1)
            )
            .hint(
                "You can choose the collation by applying the COLLATE clause to one or both expressions.",
                vec![],
            )
        } else {
            errors::error!(
                errors::sqlstate::COLLATION_MISMATCH,
                "collation mismatch between explicit collations \"%s\" and \"%s\"",
                name(self.0),
                name(self.1)
            )
        };
        cx.pos(e, self.2)
    }
}

/// `assign_collations_context`; `err` is the first explicit mismatch found.
#[derive(Clone, Copy)]
struct State {
    collation: Oid,
    strength: Strength,
    loc: i32,
    /// Valid when `strength == Conflict`: the second collation and where it came from.
    coll2: Oid,
    loc2: i32,
    err: Option<CollErr>,
}

const NONE: State = State {
    collation: 0,
    strength: Strength::None,
    loc: -1,
    coll2: 0,
    loc2: -1,
    err: None,
};

impl State {
    fn leaf(collation: Oid, loc: i32) -> State {
        State {
            collation,
            strength: if collation != 0 {
                Strength::Implicit
            } else {
                Strength::None
            },
            loc,
            ..NONE
        }
    }

    /// The implicit-collation mismatch of a conflicted state.
    fn conflict_err(&self) -> CollErr {
        CollErr(self.collation, self.coll2, self.loc2, true)
    }

    /// `merge_collation_state`.
    fn merge(&mut self, o: State) {
        let err = self.err.or(o.err);
        if o.strength > self.strength {
            *self = o;
        } else if o.strength == self.strength
            && o.strength == Strength::Implicit
            && o.collation != self.collation
        {
            if self.collation == DEFAULT_COLLATION_OID {
                self.collation = o.collation;
                self.loc = o.loc;
            } else if o.collation != DEFAULT_COLLATION_OID {
                self.strength = Strength::Conflict;
                self.coll2 = o.collation;
                self.loc2 = o.loc;
            }
        } else if o.strength == Strength::Explicit
            && o.strength == self.strength
            && o.collation != self.collation
            && err.is_none()
        {
            self.err = Some(CollErr(self.collation, o.collation, o.loc, false));
            return;
        }
        self.err = err;
    }
}

fn typcollation(cat: &CatalogSnapshot, t: Oid) -> Oid {
    cat.typ(t).map_or(0, |t| t.typcollation)
}

/// `exprSetCollation`.
fn set_collation(e: &mut Expr, c: Oid) {
    match e {
        Expr::Var(v) => v.varcollid = c,
        Expr::Const(k) => k.constcollid = c,
        Expr::Func(f) => f.funccollid = c,
        Expr::Op(o) => o.opcollid = c,
        Expr::Relabel(r) => r.resultcollid = c,
        Expr::Collate(_) | Expr::Returning(_) | Expr::ConvertRowtype(_) => {}
        Expr::CoerceViaIO(r) => r.resultcollid = c,
        Expr::ArrayCoerce(r) => r.resultcollid = c,
        Expr::Case(k) => k.casecollid = c,
        Expr::Coalesce(k) => k.coalescecollid = c,
        Expr::MinMax(m) => m.minmaxcollid = c,
        Expr::Array(a) => a.array_collid = c,
        Expr::SubscriptingRef(r) => r.refcollid = c,
        Expr::FieldSelect(f) => f.resultcollid = c,
        Expr::CoerceToDomain(d) => d.resultcollid = c,
        Expr::Aggref(a) => a.aggcollid = c,
        Expr::WindowFunc(w) => w.wincollid = c,
        // Boolean results, or a collation fixed by the node itself.
        Expr::ScalarArrayOp(_)
        | Expr::Bool(_)
        | Expr::NullTest(_)
        | Expr::BooleanTest(_)
        | Expr::CaseTest(_)
        | Expr::NamedArg(_)
        | Expr::CoerceToDomainValue(_)
        | Expr::SqlValueFunction(_)
        | Expr::NextValue(_)
        | Expr::Row(_)
        | Expr::FieldStore(_)
        | Expr::RowCompare(_)
        | Expr::Param(_)
        | Expr::SubLink(_)
        | Expr::MergeSupportFunc(_)
        | Expr::CurrentOf(_)
        | Expr::GroupingFunc(_)
        | Expr::JsonConstructor(_)
        | Expr::JsonValueExpr(_)
        | Expr::JsonIsPredicate(_)
        | Expr::JsonExpr(_)
        | Expr::XmlExpr(_)
        | Expr::SubPlan(_) => {}
    }
}

/// `exprSetInputCollation`.
fn set_input_collation(e: &mut Expr, c: Oid) {
    match e {
        Expr::Func(f) => f.inputcollid = c,
        Expr::Op(o) => o.inputcollid = c,
        Expr::ScalarArrayOp(o) => o.inputcollid = c,
        Expr::Aggref(a) => a.inputcollid = c,
        Expr::WindowFunc(w) => w.inputcollid = c,
        Expr::MinMax(m) => m.inputcollid = c,
        _ => {}
    }
}

/// The `T_TargetEntry` case: a sort/group target with an indeterminate
/// collation is an error now, where it can point at the expression.
fn walk_tle(cat: &CatalogSnapshot, t: &mut TargetEntry) -> State {
    let mut st = walk(cat, &mut t.expr);
    if st.strength == Strength::Conflict && t.ressortgroupref != 0 {
        st.err = st.err.or(Some(st.conflict_err()));
    }
    st
}

/// `assign_collations_walker`: set `e`'s collations, return its state.
fn walk(cat: &CatalogSnapshot, e: &mut Expr) -> State {
    match e {
        Expr::Var(_)
        | Expr::Const(_)
        | Expr::CaseTest(_)
        | Expr::CoerceToDomainValue(_)
        | Expr::Param(_) => {
            return State::leaf(e.collation(), e.location());
        }
        _ => {}
    }
    // matches parse_collate.c assign_collations_walker T_RowCompareExpr:
    // each column pair's common collation (0 on a conflict);
    // the boolean result has none.
    if let Expr::RowCompare(r) = e {
        let mut err = None;
        for (i, (l, rr)) in r.largs.iter_mut().zip(&mut r.rargs).enumerate() {
            let mut st = walk(cat, l);
            st.merge(walk(cat, rr));
            err = err.or(st.err);
            r.inputcollids[i] = if st.strength == Strength::Conflict {
                0
            } else {
                st.collation
            };
        }
        return State { err, ..NONE };
    }
    let mut loc = NONE;
    if let Expr::Collate(k) = e {
        let a = walk(cat, &mut k.arg);
        return State {
            collation: k.coll_oid,
            strength: Strength::Explicit,
            loc: k.location.0,
            err: a.err,
            ..NONE
        };
    }
    if let Expr::Case(c) = e {
        // The test expression was done on its own (transformCaseExpr).
        if let Some(a) = &mut c.arg {
            loc.err = loc.err.or(walk(cat, a).err);
        }
        for w in &mut c.args {
            loc.merge(walk(cat, &mut w.expr));
            loc.merge(walk(cat, &mut w.result));
        }
        loc.merge(walk(cat, &mut c.defresult));
    } else if let Expr::SubscriptingRef(r) = e {
        // The subscripts don't contribute.
        for i in r
            .refupperindexpr
            .iter_mut()
            .chain(&mut r.reflowerindexpr)
            .flatten()
        {
            loc.err = loc.err.or(walk(cat, i).err);
        }
        loc.merge(walk(cat, &mut r.refexpr));
        if let Some(a) = &mut r.refassgnexpr {
            loc.merge(walk(cat, a));
        }
    } else if let Expr::SubLink(s) = e {
        // The subquery is done; it counts as its first output column.
        if let Some(t) = &mut s.testexpr {
            loc.merge(walk(cat, t));
        }
        if let Some(te) = s.subselect.target_list.first()
            && !te.resjunk
        {
            loc.merge(State {
                strength: Strength::Implicit,
                ..State::leaf(te.expr.collation(), te.expr.location())
            });
        }
    } else if let Expr::Aggref(a) = e
        && a.aggkind != b'n'
    {
        // assign_ordered_set_collations / assign_hypothetical_collations
        let merge = a.args.len() == 1 && cat.proc(a.aggfnoid).is_some_and(|p| p.provariadic == 0);
        let extra = a.aggdirectargs.len().saturating_sub(a.args.len());
        for (i, d) in a.aggdirectargs.iter_mut().enumerate() {
            if a.aggkind == b'o' || i < extra {
                loc.merge(walk(cat, d));
            }
        }
        for (i, t) in a.args.iter_mut().enumerate() {
            let mut st = if a.aggkind == b'h' {
                walk(cat, &mut t.expr)
            } else {
                walk_tle(cat, t)
            };
            if a.aggkind == b'h'
                && let Some(h) = a.aggdirectargs.get_mut(extra + i)
            {
                let mut pair = walk(cat, h);
                pair.merge(st);
                if pair.strength == Strength::Conflict {
                    loc.err = loc.err.or(Some(pair.conflict_err()));
                }
                if pair.collation != 0
                    && pair.strength != Strength::Conflict
                    && pair.collation != t.expr.collation()
                {
                    let arg = t.expr.clone();
                    t.expr = Expr::Relabel(RelabelType {
                        resulttype: arg.typ(),
                        resulttypmod: arg.typmod(),
                        resultcollid: pair.collation,
                        relabelformat: parser::ast::CoercionForm::ImplicitCast,
                        location: Loc(-1),
                        arg: Box::new(arg),
                    });
                }
                st = pair;
            }
            if merge {
                loc.merge(st);
            } else {
                loc.err = loc.err.or(st.err);
            }
        }
        if let Some(f) = &mut a.aggfilter {
            loc.err = loc.err.or(walk(cat, f).err);
        }
    } else if let Expr::Aggref(a) = e {
        // assign_aggregate_collations: junk (ORDER BY) entries on their own.
        for t in &mut a.args {
            let st = walk_tle(cat, t);
            if t.resjunk {
                loc.err = loc.err.or(st.err);
            } else {
                loc.merge(st);
            }
        }
        if let Some(f) = &mut a.aggfilter {
            loc.err = loc.err.or(walk(cat, f).err);
        }
    } else if let Expr::WindowFunc(w) = e {
        // Only the arguments count; the filter is done on its own.
        for a in &mut w.args {
            loc.merge(walk(cat, a));
        }
        if let Some(f) = &mut w.aggfilter {
            loc.err = loc.err.or(walk(cat, f).err);
        }
    } else {
        for c in e.children_mut() {
            loc.merge(walk(cat, c));
        }
    }
    let typcoll = typcollation(cat, e.typ());
    let domain = matches!(e, Expr::CoerceToDomain(_));
    let st = if typcoll == 0 {
        NONE
    } else if domain {
        if typcoll == DEFAULT_COLLATION_OID {
            loc
        } else {
            State::leaf(typcoll, e.location())
        }
    } else if loc.strength > Strength::None {
        loc
    } else {
        State::leaf(typcoll, e.location())
    };
    let coll = |s: State| {
        if s.strength == Strength::Conflict {
            0
        } else {
            s.collation
        }
    };
    set_collation(e, coll(st));
    if !domain {
        set_input_collation(e, coll(loc));
    }
    State { err: loc.err, ..st }
}

/// `assign_expr_collations`; an explicit-collation mismatch is ignored
/// (use [`try_assign_expr_collations`] where the user's query is analyzed).
pub(crate) fn assign_expr_collations(cat: &CatalogSnapshot, e: &mut Expr) {
    walk(cat, e);
}

/// `assign_expr_collations` with the mismatch error.
pub(crate) fn try_assign_expr_collations(
    cx: &crate::analyze::Cx,
    e: &mut Expr,
) -> errors::Result<()> {
    match walk(cx.cat, e).err {
        Some(err) => Err(err.into_error(cx)),
        None => Ok(()),
    }
}

/// The merged state of `exprs` (`select_common_collation`'s walk).
fn common_state(cat: &CatalogSnapshot, exprs: &[&Expr]) -> State {
    let mut st = NONE;
    for e in exprs {
        st.merge(walk(cat, &mut (*e).clone()));
    }
    st
}

/// `select_common_collation` with `none_ok`: 0 on a conflict, or with
/// `!none_ok` the implicit mismatch error.
pub(crate) fn select_common_collation(
    cx: &crate::analyze::Cx,
    exprs: &[&Expr],
    none_ok: bool,
) -> errors::Result<Oid> {
    let st = common_state(cx.cat, exprs);
    if let Some(err) = st.err {
        return Err(err.into_error(cx));
    }
    if st.strength == Strength::Conflict {
        if none_ok {
            return Ok(0);
        }
        return Err(st.conflict_err().into_error(cx));
    }
    Ok(st.collation)
}

/// `select_common_collation` with `none_ok`, ignoring an explicit mismatch.
pub(crate) fn common_collation(cat: &CatalogSnapshot, exprs: &[&Expr]) -> Oid {
    let st = common_state(cat, exprs);
    if st.strength == Strength::Conflict {
        0
    } else {
        st.collation
    }
}

/// `assign_query_collations`: every expression of `q` outside its range
/// table (subqueries and VALUES lists were done when they were made).
pub(crate) fn assign_query_collations(cat: &CatalogSnapshot, q: &mut Query) {
    query_collations(cat, q);
}

/// `assign_query_collations` with the explicit-collation mismatch error.
pub(crate) fn try_assign_query_collations(
    cx: &crate::analyze::Cx,
    q: &mut Query,
) -> errors::Result<()> {
    match query_collations(cx.cat, q) {
        Some(err) => Err(err.into_error(cx)),
        None => Ok(()),
    }
}

fn query_collations(cat: &CatalogSnapshot, q: &mut Query) -> Option<CollErr> {
    let mut first: Option<CollErr> = None;
    for t in q.target_list.iter_mut() {
        first = first.or(walk_tle(cat, t).err);
    }
    let mut walk = |cat: &CatalogSnapshot, e: &mut Expr| {
        first = first.or(walk(cat, e).err);
    };
    fn join(
        cat: &CatalogSnapshot,
        n: &mut JoinNode,
        walk: &mut impl FnMut(&CatalogSnapshot, &mut Expr),
    ) {
        if let JoinNode::Join(j) = n {
            join(cat, &mut j.larg, walk);
            join(cat, &mut j.rarg, walk);
            if let Some(e) = &mut j.quals {
                walk(cat, e);
            }
        }
    }
    for t in &mut q.returning_list {
        walk(cat, &mut t.expr);
    }
    for n in &mut q.jointree.fromlist {
        join(cat, n, &mut walk);
    }
    for e in [
        &mut q.jointree.quals,
        &mut q.having_qual,
        &mut q.limit_offset,
        &mut q.limit_count,
    ]
    .into_iter()
    .flatten()
    {
        walk(cat, e);
    }
    // (nodeFuncs.c query_tree_walker: window frame offsets too)
    for wc in &mut q.window_clause {
        for e in [&mut wc.start_offset, &mut wc.end_offset]
            .into_iter()
            .flatten()
        {
            walk(cat, e);
        }
    }
    first
}
