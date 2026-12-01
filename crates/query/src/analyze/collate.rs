//! Collation assignment: src/backend/parser/parse_collate.c. Leaves (Var,
//! Const, CaseTestExpr) get their collation when they are made; this pass
//! derives everything above them, bottom up. Only implicit collations
//! exist (COLLATE isn't supported yet).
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
}

/// `assign_collations_context`, minus locations (only used for errors).
#[derive(Clone, Copy)]
struct State {
    collation: Oid,
    strength: Strength,
}

const NONE: State = State {
    collation: 0,
    strength: Strength::None,
};

impl State {
    fn leaf(collation: Oid) -> State {
        State {
            collation,
            strength: if collation != 0 {
                Strength::Implicit
            } else {
                Strength::None
            },
        }
    }

    /// `merge_collation_state`.
    fn merge(&mut self, o: State) {
        if o.strength > self.strength {
            *self = o;
        } else if o.strength == self.strength
            && o.strength == Strength::Implicit
            && o.collation != self.collation
        {
            if self.collation == DEFAULT_COLLATION_OID {
                self.collation = o.collation;
            } else if o.collation != DEFAULT_COLLATION_OID {
                self.strength = Strength::Conflict;
            }
        }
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
        Expr::CoerceViaIO(r) => r.resultcollid = c,
        Expr::ArrayCoerce(r) => r.resultcollid = c,
        Expr::Case(k) => k.casecollid = c,
        Expr::Coalesce(k) => k.coalescecollid = c,
        Expr::Array(a) => a.array_collid = c,
        Expr::CoerceToDomain(d) => d.resultcollid = c,
        Expr::Aggref(a) => a.aggcollid = c,
        // Boolean results, or a collation fixed by the node itself.
        Expr::ScalarArrayOp(_)
        | Expr::Bool(_)
        | Expr::NullTest(_)
        | Expr::BooleanTest(_)
        | Expr::CaseTest(_)
        | Expr::CoerceToDomainValue(_)
        | Expr::SqlValueFunction(_)
        | Expr::NextValue(_) => {}
    }
}

/// `exprSetInputCollation`.
fn set_input_collation(e: &mut Expr, c: Oid) {
    match e {
        Expr::Func(f) => f.inputcollid = c,
        Expr::Op(o) => o.inputcollid = c,
        Expr::ScalarArrayOp(o) => o.inputcollid = c,
        Expr::Aggref(a) => a.inputcollid = c,
        _ => {}
    }
}

fn children_mut(e: &mut Expr) -> Vec<&mut Expr> {
    match e {
        Expr::Var(_)
        | Expr::Const(_)
        | Expr::CaseTest(_)
        | Expr::CoerceToDomainValue(_)
        | Expr::SqlValueFunction(_)
        | Expr::NextValue(_)
        | Expr::Case(_)
        | Expr::Aggref(_) => vec![],
        Expr::Func(f) => f.args.iter_mut().collect(),
        Expr::Op(o) => o.args.iter_mut().collect(),
        Expr::ScalarArrayOp(o) => o.args.iter_mut().collect(),
        Expr::Bool(b) => b.args.iter_mut().collect(),
        Expr::Relabel(r) => vec![&mut r.arg],
        Expr::CoerceViaIO(c) => vec![&mut c.arg],
        Expr::ArrayCoerce(c) => vec![&mut c.arg, &mut c.elemexpr],
        Expr::Coalesce(c) => c.args.iter_mut().collect(),
        Expr::Array(a) => a.elements.iter_mut().collect(),
        Expr::NullTest(n) => vec![&mut n.arg],
        Expr::BooleanTest(n) => vec![&mut n.arg],
        Expr::CoerceToDomain(c) => vec![&mut c.arg],
    }
}

/// `assign_collations_walker`: set `e`'s collations, return its state.
fn walk(cat: &CatalogSnapshot, e: &mut Expr) -> State {
    match e {
        Expr::Var(_) | Expr::Const(_) | Expr::CaseTest(_) | Expr::CoerceToDomainValue(_) => {
            return State::leaf(e.collation());
        }
        _ => {}
    }
    let mut loc = NONE;
    if let Expr::Case(c) = e {
        // The test expression was done on its own (transformCaseExpr).
        if let Some(a) = &mut c.arg {
            walk(cat, a);
        }
        for w in &mut c.args {
            loc.merge(walk(cat, &mut w.expr));
            loc.merge(walk(cat, &mut w.result));
        }
        loc.merge(walk(cat, &mut c.defresult));
    } else if let Expr::Aggref(a) = e {
        // assign_aggregate_collations: junk (ORDER BY) entries on their own.
        for t in &mut a.args {
            let st = walk(cat, &mut t.expr);
            if !t.resjunk {
                loc.merge(st);
            }
        }
    } else {
        for c in children_mut(e) {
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
            State::leaf(typcoll)
        }
    } else if loc.strength > Strength::None {
        loc
    } else {
        State::leaf(typcoll)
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
    st
}

/// `assign_expr_collations`.
pub(crate) fn assign_expr_collations(cat: &CatalogSnapshot, e: &mut Expr) {
    walk(cat, e);
}

/// `select_common_collation` with `none_ok`: 0 on a conflict.
pub(crate) fn common_collation(exprs: &[&Expr]) -> Oid {
    let mut st = NONE;
    for e in exprs {
        st.merge(State::leaf(e.collation()));
    }
    if st.strength == Strength::Conflict {
        0
    } else {
        st.collation
    }
}

/// `assign_query_collations`: every expression of `q` outside its range
/// table (subqueries and VALUES lists were done when they were made).
pub(crate) fn assign_query_collations(cat: &CatalogSnapshot, q: &mut Query) {
    fn join(cat: &CatalogSnapshot, n: &mut JoinNode) {
        if let JoinNode::Join(j) = n {
            join(cat, &mut j.larg);
            join(cat, &mut j.rarg);
            if let Some(e) = &mut j.quals {
                walk(cat, e);
            }
        }
    }
    for t in q.target_list.iter_mut().chain(&mut q.returning_list) {
        walk(cat, &mut t.expr);
    }
    for n in &mut q.jointree.fromlist {
        join(cat, n);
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
}
