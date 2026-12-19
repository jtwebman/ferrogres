//! EquivalenceClasses (optimizer/path/equivclass.c): mergejoinable
//! equalities of WHERE and inner-join ON quals (not below an outer join's
//! nullable side) are absorbed into classes of equal expressions
//! (`process_equivalence`). Afterwards `generate_base_implied_equalities`
//! gives each relation its restrictions back: `member = const` for every
//! member of a class with a constant, `prev = cur` for two members of one
//! relation; a class over several relations is left for the join search,
//! which makes one join clause per class at each join
//! (`generate_join_implied_equalities`).
//!
//! A class belongs to a join domain (the nullable side of an outer join is
//! a domain of its own, PG 16's `JoinDomain`). Members compare with their
//! Vars' `varnullingrels` ([`same`]): a WHERE equality reading a nullable
//! side above its outer join has nulled members, other than the Vars below
//! the join, and the join search computes them above it.
//! ponytail: classes are still kept per domain too (P1-365 slice b drops
//! that once nothing else relies on it).
//!
//! `reconsider_outer_join_clauses` (constants through outer-join clauses)
//! is the join search's ([`super::joinpath`]).
//!
//! ponytail: no child members (partitions / inheritance), no merging with ORDER BY's pathkey classes, no security
//! levels (a relation's `securityQuals` never enter a class).

use super::cost::{self, func_volatility};
pub(super) use super::relids::Relids;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use storage::Oid;

const BTREE_AM_OID: Oid = 403;
const BT_EQUAL: i16 = 3;
const BOOLOID: Oid = 16;

/// `EquivalenceMember`.
#[derive(Clone, Debug)]
pub(super) struct Em {
    pub expr: Expr,
    /// Level-0 relations it reads.
    pub relids: Relids,
    pub typ: Oid,
    pub is_const: bool,
}

/// `EquivalenceClass`.
#[derive(Clone, Debug)]
pub(super) struct Ec {
    /// `ec_opfamilies` (sorted).
    pub families: Vec<Oid>,
    pub coll: Oid,
    pub members: Vec<Em>,
    pub sources: Vec<Expr>,
    pub domain: usize,
}

impl Ec {
    pub fn has_const(&self) -> bool {
        self.members.iter().any(|m| m.is_const)
    }

    pub fn relids(&self) -> Relids {
        let mut r = Relids::default();
        self.members.iter().for_each(|m| r.union_with(&m.relids));
        r
    }

    /// The btree family pathkeys and merge joins use.
    pub fn family(&self) -> Oid {
        self.families[0]
    }
}

#[derive(Default)]
pub(super) struct Ecs(pub Vec<Ec>);

fn level0(e: &Expr) -> Relids {
    (e.vars().iter())
        .filter(|v| v.varlevelsup == 0)
        .map(|v| v.varno)
        .collect()
}

pub(super) fn has_sub(e: &Expr) -> bool {
    matches!(e, Expr::SubPlan(_) | Expr::SubLink(_)) || e.children().into_iter().any(has_sub)
}

/// `equal()` of members: Vars by their column and nulling (a Var above an
/// outer join nulling it is another member than below it).
pub(super) fn same(a: &Expr, b: &Expr) -> bool {
    match (cost::strip(a), cost::strip(b)) {
        (Expr::Var(x), Expr::Var(y)) => same_col(a, b) && x.varnullingrels.0 == y.varnullingrels.0,
        (x, y) => crate::nodes::nullingrels::equal(x, y),
    }
}

/// [`same`] ignoring the nulling (an outer join's own clause against a
/// qual above it reading the same columns).
pub(super) fn same_col(a: &Expr, b: &Expr) -> bool {
    match (cost::strip(a), cost::strip(b)) {
        (Expr::Var(x), Expr::Var(y)) => {
            x.varno == y.varno && x.varattno == y.varattno && x.varlevelsup == y.varlevelsup
        }
        (x, y) => x == y,
    }
}

/// `mergeopfamilies` of an equality clause the classes can take
/// (`check_mergejoinable` + `process_equivalence`'s preconditions).
pub(super) fn candidate(cat: &CatalogSnapshot, c: &Expr) -> Option<Vec<Oid>> {
    let Expr::Op(o) = c else { return None };
    if o.kind != OpKind::Op || o.args.len() != 2 || o.opretset {
        return None;
    }
    cat.oper(o.opno).filter(|op| op.oprcanmerge)?;
    if func_volatility(cat, c, b'v') {
        return None;
    }
    let mut fams: Vec<Oid> = cat
        .amops_of(o.opno)
        .filter(|a| a.amopmethod == BTREE_AM_OID && a.amopstrategy == BT_EQUAL)
        .map(|a| a.amopfamily)
        .collect();
    fams.sort_unstable();
    fams.dedup();
    (!fams.is_empty()).then_some(fams)
}

/// `select_equality_operator`.
pub(super) fn eq_op(cat: &CatalogSnapshot, families: &[Oid], l: Oid, r: Oid) -> Option<Oid> {
    families
        .iter()
        .find_map(|&f| cat.amop(f, l, r, BT_EQUAL))
        .map(|a| a.amopopr)
}

/// `l = r` by operator `opno` (`build_implied_join_equality`), each side
/// exposing the class's collation (`canonicalize_ec_expression`).
pub(super) fn make_eq(cat: &CatalogSnapshot, opno: Oid, coll: Oid, l: Expr, r: Expr) -> Expr {
    let canon = |e: Expr| match e.collation() == coll {
        true => e,
        false => {
            let (t, m) = (e.typ(), e.typmod());
            super::clauses::relabel(
                e,
                t,
                m,
                coll,
                parser::ast::CoercionForm::ImplicitCast,
                Loc(-1),
            )
        }
    };
    let (l, r) = (canon(l), canon(r));
    Expr::Op(OpExpr {
        kind: OpKind::Op,
        opno,
        opfuncid: cat.oper(opno).map_or(0, |o| o.oprcode),
        opresulttype: BOOLOID,
        opretset: false,
        opcollid: 0,
        inputcollid: coll,
        args: vec![l, r],
        location: Loc(-1),
    })
}

impl Ecs {
    /// `process_equivalence`: `Ok` if a class took `c`; else `c` back
    /// (as `x IS NOT NULL` for `x = x` with a strict operator).
    pub fn process(&mut self, cat: &CatalogSnapshot, c: Expr, domain: usize) -> Result<(), Expr> {
        self.process_with(cat, c, domain, &level0)
    }

    /// [`Ecs::process`] with `rels` giving a member's relations (a join
    /// PlaceHolderVar's: its `ph_eval_at`).
    pub fn process_with(
        &mut self,
        cat: &CatalogSnapshot,
        c: Expr,
        domain: usize,
        rels: &dyn Fn(&Expr) -> Relids,
    ) -> Result<(), Expr> {
        let Some(families) = candidate(cat, &c) else {
            return Err(c);
        };
        let Expr::Op(o) = &c else { unreachable!() };
        let (i1, i2) = (o.args[0].clone(), o.args[1].clone());
        if same(&i1, &i2) {
            let strict = cat
                .oper(o.opno)
                .and_then(|op| cat.proc(op.oprcode))
                .is_some_and(|p| p.proisstrict);
            if strict {
                return Err(Expr::NullTest(NullTest {
                    arg: Box::new(i1),
                    nulltesttype: parser::ast::NullTestType::IsNotNull,
                    argisrow: false,
                    location: Loc(-1),
                }));
            }
            return Err(c);
        }
        let (r1, r2) = (rels(&i1), rels(&i2));
        // (a member spanning relations another member reads, `t1.a =
        // PHV(t1, t2) + 0`, is a join's new member: the join search's
        // new_member_clauses)
        if r1.is_empty() && r2.is_empty() {
            return Err(c);
        }
        let Some(op) = cat.oper(o.opno) else {
            return Err(c);
        };
        let (t1, t2) = (op.oprleft, op.oprright);
        let coll = o.inputcollid;
        let find = |e: &Expr, t: Oid| {
            self.0.iter().enumerate().find_map(|(k, ec)| {
                (ec.domain == domain && ec.coll == coll && ec.families == families)
                    .then(|| {
                        ec.members
                            .iter()
                            .position(|m| m.typ == t && same(&m.expr, e))
                    })
                    .flatten()
                    .map(|_| k)
            })
        };
        let em = |e: Expr, relids: Relids, typ: Oid| Em {
            is_const: relids.is_empty(),
            expr: e,
            relids,
            typ,
        };
        match (find(&i1, t1), find(&i2, t2)) {
            (Some(a), Some(b)) if a == b => self.0[a].sources.push(c),
            (Some(a), Some(b)) => {
                // the left side's class takes the right side's members
                // after its own, wherever it is in the list
                let ec2 = self.0.remove(b);
                let ec1 = &mut self.0[if b < a { a - 1 } else { a }];
                ec1.members.extend(ec2.members);
                ec1.sources.extend(ec2.sources);
                ec1.sources.push(c);
            }
            (Some(a), None) => {
                self.0[a].members.push(em(i2, r2, t2));
                self.0[a].sources.push(c);
            }
            (None, Some(b)) => {
                self.0[b].members.push(em(i1, r1, t1));
                self.0[b].sources.push(c);
            }
            (None, None) => self.0.push(Ec {
                families,
                coll,
                members: vec![em(i1, r1, t1), em(i2, r2, t2)],
                sources: vec![c],
                domain,
            }),
        }
        Ok(())
    }

    /// `generate_base_implied_equalities` for a domain's classes: the
    /// clauses to distribute (restrictions, and `member = const` of
    /// multi-relation members); the classes over several relations
    /// without a constant stay for the join search.
    pub fn base_clauses(&mut self, cat: &CatalogSnapshot, domain: usize) -> Vec<Expr> {
        let mut out = Vec::new();
        let mut keep = Vec::new();
        for ec in std::mem::take(&mut self.0) {
            if ec.domain != domain {
                keep.push(ec);
                continue;
            }
            if ec.has_const() {
                // generate_base_implied_equalities_const
                if ec.members.len() == 2 && ec.sources.len() == 1 {
                    out.extend(ec.sources);
                    continue;
                }
                let k = (ec
                    .members
                    .iter()
                    .position(|m| matches!(m.expr, Expr::Const(_))))
                .or_else(|| ec.members.iter().position(|m| m.is_const))
                .expect("a constant member");
                let c = &ec.members[k];
                let mut made = Vec::new();
                let mut broken = false;
                for (i, m) in ec.members.iter().enumerate() {
                    if i == k {
                        continue;
                    }
                    let Some(op) = eq_op(cat, &ec.families, m.typ, c.typ) else {
                        broken = true;
                        break;
                    };
                    let mut e = make_eq(cat, op, ec.coll, m.expr.clone(), c.expr.clone());
                    if m.is_const {
                        super::fold_consts(cat, &mut e);
                        // a constant TRUE is dropped
                        if matches!(&e, Expr::Const(k) if k.value.as_ref().is_some_and(|d| d.as_bool()))
                        {
                            continue;
                        }
                    }
                    made.push(e);
                }
                // broken (no operator): the clauses made so far, then the
                // sources as written (generate_base_implied_equalities_broken)
                out.extend(made);
                if broken {
                    out.extend(ec.sources);
                }
                continue;
            }
            // generate_base_implied_equalities_no_const
            let mut prev: Vec<(usize, usize)> = Vec::new();
            let mut made = Vec::new();
            let mut broken = false;
            for (i, m) in ec.members.iter().enumerate() {
                if m.relids.len() != 1 {
                    continue;
                }
                let r = m.relids.first().expect("one rel");
                match prev.iter_mut().find(|p| p.0 == *r) {
                    Some(p) => {
                        let pm = &ec.members[p.1];
                        let Some(op) = eq_op(cat, &ec.families, pm.typ, m.typ) else {
                            broken = true;
                            break;
                        };
                        made.push(make_eq(cat, op, ec.coll, pm.expr.clone(), m.expr.clone()));
                        p.1 = i;
                    }
                    None => prev.push((*r, i)),
                }
            }
            // every pair of members but two of one relation needs an
            // operator for its join clause (a member reading two relations
            // is equated at a join with any other)
            let ms = &ec.members;
            broken |= (0..ms.len()).any(|i| {
                (i + 1..ms.len()).any(|j| {
                    !(ms[i].relids.len() == 1 && ms[i].relids == ms[j].relids)
                        && eq_op(cat, &ec.families, ms[i].typ, ms[j].typ).is_none()
                })
            });
            if broken {
                out.extend(ec.sources);
                continue;
            }
            out.extend(made);
            if ec.relids().len() > 1 {
                keep.push(ec);
            }
        }
        self.0 = keep;
        out
    }
}

/// The equivalence classes of one relation's quals (a lone FROM item):
/// the quals they don't take, then the restrictions they give back.
pub(super) fn base_quals(cat: &CatalogSnapshot, quals: Vec<Expr>) -> Vec<Expr> {
    let mut ecs = Ecs::default();
    let mut out = Vec::new();
    for c in quals {
        if let Err(c) = ecs.process(cat, c, 0) {
            out.push(c);
        }
    }
    out.extend(ecs.base_clauses(cat, 0));
    out
}
