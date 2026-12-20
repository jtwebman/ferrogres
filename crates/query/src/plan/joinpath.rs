//! The join search of a query level: which join order and join methods
//! (nested loop, nested loop over a materialized inner side, hash join,
//! merge join over sorted or presorted inputs) cost least, like stock
//! (src/backend/optimizer: plan/initsplan.c `deconstruct_jointree` /
//! `distribute_qual_to_rels`, path/allpaths.c `standard_join_search`,
//! path/joinrels.c `join_search_one_level` / `make_join_rel`,
//! path/joinpath.c `sort_inner_and_outer` / `match_unsorted_outer` /
//! `generate_mergejoin_paths` / `hash_inner_and_outer`, path/pathkeys.c,
//! util/pathnode.c `add_path`, plan/planner.c `create_ordered_paths`),
//! with the costs of [`Estimator`] (costsize.c).
//!
//! Inner joins and the FROM list are flattened into one join problem
//! whose items are joined in any order (within `join_collapse_limit` /
//! `from_collapse_limit`: past them a sub-joinlist is a sub-problem,
//! [`Item::Sub`]); each WHERE or inner ON conjunct
//! goes to the scan of the one relation it reads, else to the lowest join
//! that has all its relations. An outer join is built as one item: its
//! two sides are join problems of their own, an ON conjunct on its
//! nullable side alone filters that side, and a WHERE conjunct that can't
//! go below it filters its result; then [`Flat`] makes a LEFT or RIGHT
//! join's sides items of the problem holding it, with `min_lefthand` /
//! `min_righthand` (`make_outerjoininfo`), so `join_is_legal` lets it
//! commute by the outer-join identities. A semi or anti join (a pulled-up sublink) joins
//! its LHS into the problem and is an item for its RHS, which joins only
//! a relation holding its `min_lefthand`, or, for a semi join made unique
//! (`create_unique_paths`: HashAggregate or Sort + Unique), any relation
//! by an inner join.
//!
//! A relation keeps the paths `add_path` keeps (cheapest, and the ones
//! whose sort order a merge join or ORDER BY can use). Mergejoinable
//! equalities of WHERE, inner ON and semi join quals go into equivalence
//! classes ([`super::equivclass`]) while the problem is built; each join
//! gets one clause per class between its sides, plus one per member that
//! first becomes computable there (reading both sides)
//! (`generate_join_implied_equalities`), and a path's pathkey has the class
//! members of its relation.
//!
//! ponytail: FULL joins are never reordered with other joins, a join
//! relation is parameterized only by the LATERAL references it leaves
//! open (no parameterized join paths otherwise), no `have_join_order_restriction` for
//! semi and anti joins (a clauseless join one needs is tried only when a
//! level has no other join), no incremental sort, ORDER BY's order is used only without
//! LIMIT, no GEQO (at `geqo_threshold` items a beam search stands in),
//! and problems of more than 63 items keep the FROM order of nested
//! loops.

use super::HashMap;
use super::analyzejoins::{self, Distinct, JoinCol};
use super::cost::{self, Est, Rescan, clamp_row_est, func_volatility};
use super::equivclass::{self, Ec, Ecs};
use super::indxpath::{Enable, Env, ScanPaths, ScanRel};
use super::relids::Relids;
use super::{Planner, conjuncts, dummy, is_const_false, rels_of};
use crate::explain::Estimator;
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use ext::hooks::pgs;
use parser::ast::JoinType;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use storage::Oid;

mod eager;
mod param;
mod partwise;

/// The most items a problem's join search takes ([`Mask`]'s width; stock
/// has no limit). ponytail: past it the FROM order of nested loops (its
/// quals all on top: slow on big joins); u128 masks if anyone joins that
/// many.
const MAX_ITEMS: usize = 63;
/// The join relations per level that the search keeps past
/// `geqo_threshold` ([`Solver::solve_in`]).
const BEAM: usize = 16;
/// Equality operators whose hashability depends on the input type
/// (`op_hashjoinable`'s typcache cases, see `type_hashable`).
pub(super) const POLYMORPHIC_EQ: [storage::Oid; 4] = [1070, 2988, 3882, 2860];
/// The estimator's key for this query level (not a planned level).
pub(super) const LVL: usize = usize::MAX;
/// A join-pairing entry that is an equivalence class, not a clause.
const NO_CLAUSE: usize = usize::MAX;
/// `STD_FUZZ_FACTOR`.
const FUZZ: f64 = 1.01;

/// A FROM item of a join problem.
enum Item {
    Rel(usize),
    Outer(Box<OuterJoin>),
    /// A semi or anti join's RHS (pulled-up sublinks): joined only to
    /// relations having all of `lhs`.
    Semi(Box<SemiJoin>),
    /// A sub-joinlist past `join_collapse_limit` / `from_collapse_limit`
    /// (initsplan.c `deconstruct_recurse`): planned as a problem of its
    /// own whose result is one item here (allpaths.c
    /// `make_rel_from_joinlist`).
    Sub(Box<Problem>),
}

/// `SpecialJoinInfo` of a semi or anti join whose LHS is the rest of the
/// problem.
struct SemiJoin {
    jointype: JoinType,
    right: Problem,
    /// The join quals (indexes into the clauses) not taken by
    /// equivalence classes.
    on: Vec<usize>,
    /// All its quals (`compute_semijoin_info`).
    uniq: Vec<usize>,
    /// `min_lefthand`.
    lhs: Relids,
}

struct OuterJoin {
    jointype: JoinType,
    /// Its JOIN entry's rtindex (`ojrelid`).
    ojrelid: usize,
    left: Problem,
    right: Problem,
    /// ON conjuncts evaluated at the join (indexes into the clauses).
    on: Vec<usize>,
    /// Conjuncts filtering the join's result.
    filter: Vec<usize>,
    /// The relations all its ON conjuncts read, and those they are
    /// strict for (`find_nonnullable_rels`).
    clause_rels: Relids,
    strict_rels: Relids,
}

/// A child join's problem relations and outer joins over its partitions.
type KidParam = (Relids, Rc<Vec<Sj>>);

/// A LEFT join whose sides are items of the problem (`SpecialJoinInfo`;
/// a RIGHT join is turned around), see [`Flat`].
struct Sj {
    /// [`OuterJoin::ojrelid`].
    ojrelid: usize,
    syn_l: Relids,
    syn_r: Relids,
    min_l: Relids,
    min_r: Relids,
    /// The ON conjuncts are strict for an LHS relation.
    lhs_strict: bool,
    /// A qual above it and below an upper outer join reads its nullable
    /// side: the upper join can't commute with it (PG15's
    /// `delay_upper_joins`).
    delay_upper: bool,
    /// ON conjuncts evaluated at the join.
    on: Vec<usize>,
    /// The relations of the lower joins in its LHS it commutes with
    /// (identity 3, `commute_below_l`): done below them, it isn't
    /// complete (stock's joinrel lacks its relid) until they are.
    commute_below: Relids,
    /// It had ON conjuncts (some may have become constant TRUE in
    /// `reconsider_outer_join_clauses`): they join its sides.
    pairs: bool,
}

/// Items joined in any order, and the clauses between them.
#[derive(Default)]
struct Problem {
    items: Vec<Item>,
    clauses: Vec<usize>,
    /// Variable-free ON conjuncts of its inner joins.
    consts: Vec<usize>,
    /// Those checked below its top, where their inner join's relations
    /// are first joined ([`Flat::scope_consts`]).
    scoped: Vec<usize>,
    /// Its LEFT joins (after [`Flat`]).
    ojs: Vec<Sj>,
    /// The join domain it is the top of (0: none).
    domain: usize,
}

/// A set-aside outer-join clause `outervar = innervar`
/// (`OuterJoinClauseInfo`) of a LEFT or RIGHT join (`outer_left`: its
/// left operand is the non-nullable side's) or a FULL join.
#[derive(Clone, Copy)]
enum OjClause {
    Left {
        c: usize,
        outer_left: bool,
        /// The nullable side's join domain.
        domain: usize,
        /// The join domain the join is in.
        at: usize,
        /// The outer operand is on a lower outer join's nullable side:
        /// stock clones the clause (identity 3) and throws it back as is.
        keep: bool,
        /// Kept for identity 3 (a LEFT join on our nullable side).
        cloned: bool,
    },
    Full {
        c: usize,
        /// The join domains of the clause's left and right operands, and
        /// whether the operand is on no lower outer join's nullable side.
        l: (usize, bool),
        r: (usize, bool),
    },
}

/// A query level's join problem and its clauses.
pub(super) struct JoinSearch {
    top: Problem,
    clauses: Vec<Expr>,
    /// The relations in FROM order.
    rels: Vec<usize>,
    /// Equivalence classes over several relations, without constants.
    ecs: Vec<Ec>,
    /// The relations reading other relations of the level (LATERAL), and
    /// those they read, directly or not (`lateral_relids`).
    lateral: HashMap<usize, Relids>,
    /// Those they read directly (`direct_lateral_relids`).
    direct: HashMap<usize, Relids>,
    /// The relations of each equivalence class with a constant.
    const_ecs: Vec<Relids>,
    /// The relations a clause needs when they aren't the ones it reads
    /// (`required_relids`, see [`Flat::delay`]).
    req: HashMap<usize, Relids>,
    /// The foreign keys the join quals match.
    fks: Vec<Fk<FkEc>>,
    /// [`Flat::scoped`].
    scoped: Vec<(usize, Relids)>,
}

/// A foreign key column matched by a non-constant class: its two
/// members, and the class's families (resolved to the class later).
type FkEc = (Expr, Expr, Vec<Oid>);

/// A foreign key from relation `con` to `refr` whose every column the
/// join quals match (`ForeignKeyOptInfo` after initsplan.c
/// `match_foreign_keys_to_quals`); `ref_tuples`: `refr`'s table size.
struct Fk<E> {
    con: usize,
    refr: usize,
    ref_tuples: f64,
    cols: Vec<FkCol<E>>,
}

enum FkCol<E> {
    /// An equivalence class without a constant.
    Ec(E),
    /// A class with a constant: the referenced column's restriction
    /// (`find_derived_clause_for_ec_member`).
    Const(Expr),
    /// The non-class join clauses equating the two columns (`rinfos`).
    Loose(Vec<usize>),
}

pub(super) fn varnos(e: &Expr) -> Relids {
    e.vars().iter().map(|v| v.varno).collect()
}

/// `r` for the code outside the join search, which takes BTreeSets.
pub(super) fn bset(r: &Relids) -> std::collections::BTreeSet<usize> {
    r.iter().copied().collect()
}

/// [`varnos`] of a clause, its join PlaceHolderVars' Vars standing for
/// their `ph_eval_at` (var.c pull_varnos of a PlaceHolderVar).
pub(super) fn clause_varnos(q: &Query, e: &Expr) -> Relids {
    e.vars().iter().flat_map(|v| var_rels(q, v)).collect()
}

/// The relations Var `v` stands for: a join PlaceHolderVar's
/// `ph_eval_at`, else its own.
fn var_rels(q: &Query, v: &Var) -> Relids {
    match (q.placeholders.iter())
        .find(|p| !p.eval_at.is_empty() && (p.rti, p.attno) == (v.varno, v.varattno))
    {
        Some(p) => p.eval_at.iter().collect(),
        None => Relids::from([v.varno]),
    }
}

/// Per outer join (its JOIN entry's rtindex), the relations under it: a
/// Var it nulls is computable once they are all joined (stock's joinrel
/// has the `ojrelid` then; going by the syntactic sides is PG15's
/// `required_relids`, never earlier than stock).
fn null_scopes(q: &Query) -> HashMap<usize, Relids> {
    fn walk(n: &JoinNode, out: &mut HashMap<usize, Relids>) {
        if let JoinNode::Join(j) = n {
            walk(&j.larg, out);
            walk(&j.rarg, out);
            if j.jointype != JoinType::Inner {
                let mut rels = Relids::new();
                super::rels_of(n, &mut rels);
                out.insert(j.rtindex, rels);
            }
        }
    }
    let mut out = HashMap::default();
    for n in &q.jointree.fromlist {
        walk(n, &mut out);
    }
    out
}

/// The relations the outer joins nulling `e`'s Vars need ([`null_scopes`]).
fn nulled_rels(e: &Expr, scopes: &HashMap<usize, Relids>) -> Relids {
    (e.vars().iter())
        .filter(|v| v.varlevelsup == 0)
        .flat_map(|v| v.varnullingrels.iter())
        .filter_map(|r| scopes.get(r))
        .flatten()
        .copied()
        .collect()
}

/// [`varnos`] with the Vars of join PlaceHolderVars standing for the
/// relations they are evaluated at.
pub(super) fn phv_varnos(e: &Expr, phvs: &[JoinPhv]) -> Relids {
    let mut out = Relids::new();
    for v in e.vars() {
        match phvs.iter().find(|p| (p.0, p.1) == (v.varno, v.varattno)) {
            Some(p) => out.extend(&p.3),
            None => {
                out.insert(v.varno);
            }
        }
    }
    out
}

/// `e` with each PlaceHolderVar replaced by its expression, recursively
/// (pull_var_clause's PVC_RECURSE_PLACEHOLDERS).
pub(super) fn expand_phvs(e: &mut Expr, ph: &[PlaceHolder]) {
    if let Expr::Var(v) = e
        && v.varlevelsup == 0
        && v.varattno >= PHV_ATTNO
        && let Some(p) = ph
            .iter()
            .find(|p| (p.rti, p.attno) == (v.varno, v.varattno))
    {
        *e = p.expr.clone();
        return expand_phvs(e, ph);
    }
    e.children_mut().for_each(|c| expand_phvs(c, ph));
}

fn item_rels(it: &Item, out: &mut Relids) {
    match it {
        Item::Rel(r) => {
            out.insert(*r);
        }
        Item::Outer(o) => {
            problem_rels(&o.left, out);
            problem_rels(&o.right, out);
        }
        Item::Semi(s) => problem_rels(&s.right, out),
        Item::Sub(p) => problem_rels(p, out),
    }
}

fn problem_rels(p: &Problem, out: &mut Relids) {
    p.items.iter().for_each(|it| item_rels(it, out));
}

/// The join search level of an item: a semi join's RHS of k items is a
/// join relation of level k (stock joins its relations in the same
/// search, joinrels.c `join_search_one_level`).
fn item_level(it: &Item) -> usize {
    match it {
        Item::Semi(sj) => sj.right.items.iter().map(item_level).sum(),
        _ => 1,
    }
}

/// [`null_scopes`] with each outer join made an item of its problem
/// needing only its `min_lefthand` and `min_righthand` (and the lower
/// joins it commutes below, until which stock's joinrel lacks its relid).
fn sj_null_scopes(p: &Problem, out: &mut HashMap<usize, Relids>) {
    for sj in &p.ojs {
        out.insert(sj.ojrelid, &(&sj.min_l | &sj.min_r) | &sj.commute_below);
    }
    for it in &p.items {
        match it {
            Item::Rel(_) => {}
            Item::Outer(o) => {
                sj_null_scopes(&o.left, out);
                sj_null_scopes(&o.right, out);
            }
            Item::Semi(sj) => sj_null_scopes(&sj.right, out),
            Item::Sub(sp) => sj_null_scopes(sp, out),
        }
    }
}

/// The join scope of each outer, semi or anti join ON clause in `p`
/// (`ojscope`: the relations of its join's minimal sides).
fn oj_scopes(p: &Problem, out: &mut HashMap<usize, Relids>) {
    fn add(out: &mut HashMap<usize, Relids>, cs: &[usize], scope: &Relids) {
        for &c in cs {
            out.entry(c).or_default().extend(scope);
        }
    }
    for sj in &p.ojs {
        add(out, &sj.on, &(&sj.min_l | &sj.min_r));
    }
    for it in &p.items {
        match it {
            Item::Rel(_) => {}
            Item::Outer(o) => {
                let mut scope = Relids::new();
                problem_rels(&o.left, &mut scope);
                problem_rels(&o.right, &mut scope);
                add(out, &o.on, &scope);
                oj_scopes(&o.left, out);
                oj_scopes(&o.right, out);
            }
            Item::Semi(sj) => {
                let mut scope = sj.lhs.clone();
                problem_rels(&sj.right, &mut scope);
                add(out, &sj.on, &scope);
                oj_scopes(&sj.right, out);
            }
            Item::Sub(sp) => oj_scopes(sp, out),
        }
    }
}

/// `deconstruct_jointree`'s state.
struct Build<'c> {
    cat: &'c catalog::CatalogSnapshot,
    q: &'c Query,
    clauses: Vec<Expr>,
    pushed: HashMap<usize, Vec<Expr>>,
    /// `join_collapse_limit`, `from_collapse_limit`.
    limits: (usize, usize),
    ecs: Ecs,
    /// The join domain being built, and the last one made.
    domain: usize,
    ndomains: usize,
    /// LATERAL subqueries (and TABLESAMPLE tables: None) quals can be
    /// pushed into, with the relations they read.
    lat: HashMap<usize, (Relids, Option<&'c Query>)>,
    /// The set-aside outer-join clauses.
    oj: Vec<OjClause>,
    /// Restrictions for a join domain from `reconsider_full`.
    later: Vec<(usize, Expr)>,
    /// `expr = constant` conjuncts of the top join domain that aren't
    /// class members (their expression is on an outer join's nullable
    /// side), for `reconsider_outer_join_clause`.
    top_consts: Vec<Expr>,
    /// The relations of the inner join each variable-free ON conjunct
    /// is of (distribute_qual_to_rels' `qualscope`).
    const_scope: HashMap<usize, Relids>,
    /// [`null_scopes`].
    null_scope: HashMap<usize, Relids>,
    /// The WHERE conjuncts stock keeps below the semi and anti joins
    /// pull_up_sublinks stacks over the FROM list (its `newf`), with the
    /// lowest of those joins: distributed with that join's LHS, before
    /// the joins' own quals (so equivalence class members come in
    /// stock's order).
    base_pool: (Option<*const JoinTree>, Vec<Expr>),
}

/// The relations on the nullable side of an outer join (or an anti
/// join's RHS) within `p`.
fn nullable_rels(p: &Problem, out: &mut Relids) {
    for it in &p.items {
        match it {
            Item::Rel(_) => {}
            Item::Outer(o) => match o.jointype {
                JoinType::Left => {
                    nullable_rels(&o.left, out);
                    problem_rels(&o.right, out);
                }
                JoinType::Right => {
                    problem_rels(&o.left, out);
                    nullable_rels(&o.right, out);
                }
                _ => {
                    problem_rels(&o.left, out);
                    problem_rels(&o.right, out);
                }
            },
            Item::Semi(s) if s.jointype == JoinType::Semi => nullable_rels(&s.right, out),
            Item::Semi(s) => problem_rels(&s.right, out),
            Item::Sub(sp) => nullable_rels(sp, out),
        }
    }
}

/// lsyscache.c `get_mergejoin_opfamilies`: the btree families `opno` is
/// the equality of (sorted).
fn merge_families(cat: &catalog::CatalogSnapshot, opno: Oid) -> Vec<Oid> {
    let mut fams: Vec<Oid> = (cat.amops_of(opno))
        .filter(|a| a.amopmethod == 403 && a.amopstrategy == 3)
        .map(|a| a.amopfamily)
        .collect();
    fams.sort_unstable();
    fams.dedup();
    fams
}

fn level0(e: &Expr) -> Relids {
    (e.vars().iter())
        .filter(|v| v.varlevelsup == 0)
        .map(|v| v.varno)
        .collect()
}

impl Build<'_> {
    /// The LATERAL subquery a join conjunct can filter: one it reads
    /// whose other relations the subquery reads already, so it runs per
    /// row of them anyway (a restriction with parameters, which stock gets
    /// by pulling the subquery up). A LATERAL TABLESAMPLE's table likewise
    /// (its paths are parameterized by its references:
    /// `get_baserel_parampathinfo`'s movable join clauses).
    fn lat_push(&self, c: &Expr) -> Option<usize> {
        let r = varnos(c);
        (r.len() > 1).then_some(())?;
        r.iter().copied().find(|l| {
            self.lat.get(l).is_some_and(|(refs, sub)| {
                r.iter().all(|x| x == l || refs.contains(x))
                    // (else a Filter on its scan, with parameters)
                    && match sub {
                        None => true,
                        // (one it can't take: a Filter on its scan too,
                        // the parameterized path's clause)
                        Some(sub) if super::subquery_pushdown_safe(sub) => {
                            super::pushdown_safety(self.cat, sub).is_some_and(|s| {
                                match super::qual_pushdown_safe(self.cat, *l, sub, &s, c, false) {
                                    super::wincond::Pushdown::Safe => true,
                                    super::wincond::Pushdown::Unsafe => sub.set_operations.is_none(),
                                    _ => false,
                                }
                            })
                        }
                        Some(sub) => sub.set_operations.is_none(),
                    }
            })
        })
    }

    fn add(&mut self, e: Expr) -> usize {
        self.clauses.push(e);
        self.clauses.len() - 1
    }

    /// The join problem of `nodes`; their own quals are distributed
    /// before `pool` (the quals of the join above them), like
    /// `deconstruct_distribute`'s bottom-up order. `new_domain`: the
    /// nullable side of an outer join (a join domain of its own), whose
    /// equivalence classes give their restrictions back here.
    fn problem(&mut self, nodes: &[&JoinNode], pool: Vec<Expr>, new_domain: bool) -> Problem {
        let saved = self.domain;
        if new_domain {
            self.ndomains += 1;
            self.domain = self.ndomains;
        }
        let mut p = Problem::default();
        let mut own = Vec::new();
        self.fromlist(nodes, &mut p, &mut own);
        own.extend(pool);
        for c in own {
            self.distribute(&mut p, c);
        }
        // (its classes give their restrictions back after
        // reconsider_outer_join_clauses: [`Build::base_clauses`])
        if new_domain {
            p.domain = self.domain;
        }
        self.domain = saved;
        p
    }

    /// `generate_base_implied_equalities` of the join domains in `p`, the
    /// lowest first.
    fn base_clauses(&mut self, p: &mut Problem) {
        for it in &mut p.items {
            match it {
                Item::Rel(_) => {}
                Item::Outer(o) => {
                    self.base_clauses(&mut o.left);
                    self.base_clauses(&mut o.right);
                }
                Item::Semi(s) => self.base_clauses(&mut s.right),
                Item::Sub(sp) => self.base_clauses(sp),
            }
        }
        if p.domain == 0 {
            return;
        }
        let later: Vec<Expr> = (self.later.iter())
            .filter(|l| l.0 == p.domain)
            .map(|l| l.1.clone())
            .collect();
        for c in self
            .ecs
            .base_clauses(self.cat, p.domain)
            .into_iter()
            .chain(later)
        {
            if level0(&c).is_empty() {
                let i = self.add(c);
                p.consts.push(i);
            } else {
                self.place(p, c);
            }
        }
    }

    /// The set-aside clause of an outer join of `left` and `right`, if
    /// conjunct `c` relates an expression of each side
    /// (`distribute_qual_to_rels`' `left_join_clauses` /
    /// `right_join_clauses` / `full_join_clauses`), with operands on no
    /// lower outer join's nullable side of their own (as class members).
    fn oj_clause(
        &self,
        jointype: JoinType,
        c: usize,
        (left, lrels): (&Problem, &Relids),
        (right, rrels): (&Problem, &Relids),
    ) -> Option<OjClause> {
        let e = &self.clauses[c];
        equivclass::candidate(self.cat, e)?;
        let Expr::Op(o) = e else { return None };
        let (a, b) = (level0(&o.args[0]), level0(&o.args[1]));
        if a.is_empty() || b.is_empty() || !a.is_disjoint(&b) {
            return None;
        }
        let ok = Self::ec_ok;
        match jointype {
            JoinType::Full => {
                let (l, r) = if a.is_subset(lrels) && b.is_subset(rrels) {
                    ((left.domain, ok(&a, left)), (right.domain, ok(&b, right)))
                } else if a.is_subset(rrels) && b.is_subset(lrels) {
                    ((right.domain, ok(&a, right)), (left.domain, ok(&b, left)))
                } else {
                    return None;
                };
                Some(OjClause::Full { c, l, r })
            }
            JoinType::Left | JoinType::Right => {
                let (nonnull, nonnull_rels, nullable, nullable_rels) = match jointype {
                    JoinType::Left => (left, lrels, right, rrels),
                    _ => (right, rrels, left, lrels),
                };
                let (outer, inner, outer_left) =
                    if a.is_subset(nonnull_rels) && b.is_disjoint(nonnull_rels) {
                        (a, b, true)
                    } else if b.is_subset(nonnull_rels) && a.is_disjoint(nonnull_rels) {
                        (b, a, false)
                    } else {
                        return None;
                    };
                (inner.is_subset(nullable_rels) && ok(&inner, nullable)).then_some(())?;
                Some(OjClause::Left {
                    c,
                    outer_left,
                    domain: nullable.domain,
                    at: self.domain,
                    keep: !ok(&outer, nonnull),
                    cloned: false,
                })
            }
            _ => None,
        }
    }

    /// `reconsider_outer_join_clauses`: a LEFT join's clause
    /// `outervar = innervar` whose outervar a class equates to constants
    /// gives `innervar = constant` to the nullable side's join domain,
    /// repeatedly; the clause becomes constant TRUE, which still joins the
    /// two sides. (FULL joins: [`Build::reconsider_full`].)
    // matches src/backend/optimizer/path/equivclass.c reconsider_outer_join_clauses
    fn reconsider(&mut self) {
        loop {
            let mut found = false;
            let mut k = 0;
            while k < self.oj.len() {
                let OjClause::Left {
                    c,
                    outer_left,
                    domain,
                    at,
                    keep,
                    cloned,
                } = self.oj[k]
                else {
                    k += 1;
                    continue;
                };
                let Some(top) = self.reconsider_left(c, outer_left, domain, at) else {
                    k += 1;
                    continue;
                };
                found = true;
                self.oj.remove(k);
                if !keep || top && !cloned {
                    self.clauses[c] = super::clauses::bool_const(Some(true));
                }
            }
            if !found {
                break;
            }
        }
    }

    /// equivclass.c `reconsider_outer_join_clause`: whether it matched
    /// (by a top-level conjunct, not a class: Some(true)).
    fn reconsider_left(
        &mut self,
        c: usize,
        outer_left: bool,
        domain: usize,
        at: usize,
    ) -> Option<bool> {
        let q = self.q;
        let cat = self.cat;
        let e = self.clauses[c].clone();
        let families = equivclass::candidate(cat, &e)?;
        let Expr::Op(o) = &e else { return None };
        let op = cat.oper(o.opno)?;
        let (outer, inner, inner_typ) = if outer_left {
            (&o.args[0], &o.args[1], op.oprright)
        } else {
            (&o.args[1], &o.args[0], op.oprleft)
        };
        let ec = self.ecs.0.iter().find(|ec| {
            ec.has_const()
                && ec.coll == o.inputcollid
                && ec.families == families
                // (a nulled member: by top_consts, as before classes had them)
                && (ec.members.iter()).any(|m| {
                    !crate::nodes::nullingrels::nulled(&m.expr)
                        && equivclass::same_col(outer, &m.expr)
                })
        });
        let made: Vec<Expr> = match ec {
            Some(ec) => (ec.members.iter())
                .filter(|m| m.is_const)
                .filter_map(|m| {
                    let op = equivclass::eq_op(cat, &ec.families, inner_typ, m.typ)?;
                    Some(equivclass::make_eq(
                        cat,
                        op,
                        ec.coll,
                        inner.clone(),
                        m.expr.clone(),
                    ))
                })
                .collect(),
            // (stock's class has the nulled expression as a member: a
            // top-level `outer = constant` above a join in the top domain
            // holds on every row the join returns)
            None if at == 1 => (self.top_consts.iter())
                .filter_map(|q| {
                    let Expr::Op(qo) = q else { return None };
                    if qo.inputcollid != o.inputcollid
                        || equivclass::candidate(cat, q).as_ref() != Some(&families)
                    {
                        return None;
                    }
                    let k = match (&qo.args[0], &qo.args[1]) {
                        (x, k) if equivclass::same_col(outer, x) && level0(k).is_empty() => k,
                        (k, x) if equivclass::same_col(outer, x) && level0(k).is_empty() => k,
                        _ => return None,
                    };
                    let op = equivclass::eq_op(cat, &families, inner_typ, k.typ())?;
                    Some(equivclass::make_eq(
                        cat,
                        op,
                        o.inputcollid,
                        inner.clone(),
                        k.clone(),
                    ))
                })
                .collect(),
            None => return None,
        };
        let top = ec.is_none();
        let mut matched = false;
        for e in made {
            matched |= self
                .ecs
                .process_with(cat, e, domain, &|e| {
                    clause_varnos(q, e).into_iter().collect()
                })
                .is_ok();
        }
        matched.then_some(top)
    }

    /// equivclass.c `reconsider_full_join_clause`, for a qual
    /// `COALESCE(leftvar, rightvar) = constant` above a FULL join with the
    /// clause `leftvar = rightvar` (a merged FULL JOIN USING column): the
    /// sides get `leftvar = constant` and `rightvar = constant`; the qual
    /// (stock drops the COALESCE member) and the clause go.
    fn reconsider_full(&mut self, q: &Expr) -> bool {
        let qq = self.q;
        let cat = self.cat;
        let Some(families) = equivclass::candidate(cat, q) else {
            return false;
        };
        let Expr::Op(qo) = q else { return false };
        let Some(qop) = cat.oper(qo.opno) else {
            return false;
        };
        let (coal, k, k_typ) = match (&qo.args[0], &qo.args[1]) {
            (Expr::Coalesce(x), k) if level0(k).is_empty() => (x, k, qop.oprright),
            (k, Expr::Coalesce(x)) if level0(k).is_empty() => (x, k, qop.oprleft),
            _ => return false,
        };
        let [cfirst, csecond] = coal.args.as_slice() else {
            return false;
        };
        let Some(i) = self.oj.iter().position(|oc| match *oc {
            OjClause::Full { c, .. } => matches!(&self.clauses[c], Expr::Op(o)
                if o.inputcollid == qo.inputcollid
                    && equivclass::same_col(&o.args[0], cfirst)
                    && equivclass::same_col(&o.args[1], csecond)
                    && equivclass::candidate(cat, &self.clauses[c]).as_ref() == Some(&families)),
            _ => false,
        }) else {
            return false;
        };
        let OjClause::Full { c, l, r } = self.oj[i] else {
            return false;
        };
        let Expr::Op(o) = self.clauses[c].clone() else {
            return false;
        };
        let Some(op) = cat.oper(o.opno) else {
            return false;
        };
        let mut matched = true;
        let mut later = Vec::new();
        for (var, typ, (domain, native)) in
            [(&o.args[0], op.oprleft, l), (&o.args[1], op.oprright, r)]
        {
            matched &= equivclass::eq_op(cat, &families, typ, k_typ).is_some_and(|eq| {
                let e = equivclass::make_eq(cat, eq, qo.inputcollid, var.clone(), k.clone());
                // (on a lower outer join's nullable side: no class member;
                // the restriction filters that join, as stock's nulled
                // member's would)
                if native {
                    self.ecs
                        .process_with(cat, e, domain, &|e| {
                            clause_varnos(qq, e).into_iter().collect()
                        })
                        .is_ok()
                } else {
                    later.push((domain, e));
                    true
                }
            });
        }
        if matched {
            self.later.extend(later);
        }
        if matched {
            self.oj.remove(i);
            self.clauses[c] = super::clauses::bool_const(Some(true));
        }
        matched
    }

    /// Whether a conjunct reading level-0 `rels` can join an equivalence
    /// class of `p`'s domain: not on a nullable side.
    /// process_equivalence: with security quals in the query, a user
    /// qual (security_level > 0) joins a class only if leakproof.
    fn secure(&self, c: &Expr) -> bool {
        super::qual_level(&self.q.rtable) == 0 || !super::clauses::contain_leaked_vars(self.cat, c)
    }

    /// Whether every Var of `c` on a nullable side of `p` is marked nulled
    /// (read above the outer joins; Vars the planner made unmarked aren't
    /// trusted).
    fn nulled_above(&self, c: &Expr, p: &Problem) -> bool {
        let mut nulls = Relids::new();
        nullable_rels(p, &mut nulls);
        (c.vars().iter())
            .filter(|v| v.varlevelsup == 0)
            .all(|v| !v.varnullingrels.is_empty() || var_rels(self.q, v).is_disjoint(&nulls))
    }

    fn ec_ok(rels: &Relids, p: &Problem) -> bool {
        let mut nulls = Relids::new();
        nullable_rels(p, &mut nulls);
        !rels.is_empty() && rels.is_disjoint(&nulls)
    }

    /// The length of `p`'s joinlist in stock (what `deconstruct_recurse`
    /// counts against the collapse limits): an outer join item counts its
    /// sides' items when [`Flat`] can make them items here.
    fn width(&self, p: &Problem) -> usize {
        let jl = self.limits.0;
        (p.items.iter())
            .map(|it| match it {
                Item::Rel(_) | Item::Sub(_) => 1,
                Item::Outer(o) if o.jointype == JoinType::Full => 1,
                Item::Outer(o) => match self.width(&o.left) + self.width(&o.right) {
                    w if w <= jl => w,
                    _ => 2,
                },
                Item::Semi(sj) => self.width(&sj.right).min(jl).max(1),
            })
            .sum()
    }

    /// `sp`'s items added to `p`.
    fn concat(p: &mut Problem, sp: Problem) {
        p.items.extend(sp.items);
        p.consts.extend(sp.consts);
    }

    /// A join's side past `join_collapse_limit`: its item, or a
    /// sub-problem of several ("avoid creating useless 1-element
    /// sublists").
    fn part(&self, p: &mut Problem, sp: Problem) {
        if self.width(&sp) <= 1 {
            Self::concat(p, sp);
        } else {
            p.items.push(Item::Sub(Box::new(sp)));
        }
    }

    /// A FROM list's (`FromExpr`'s) joinlist added to `p`: an item's
    /// joinlist is merged while the result stays within
    /// `from_collapse_limit` (always, for one of one item), else it is a
    /// sub-problem.
    // matches src/backend/optimizer/plan/initsplan.c deconstruct_recurse
    fn fromlist(&mut self, kids: &[&JoinNode], p: &mut Problem, pool: &mut Vec<Expr>) {
        let mut fp = Problem::default();
        for (k, n) in kids.iter().enumerate() {
            let mut sp = Problem::default();
            self.flatten(n, &mut sp, pool);
            let (w, remaining) = (self.width(&sp), kids.len() - k - 1);
            if w <= 1 || self.width(&fp) + w + remaining <= self.limits.1 {
                Self::concat(&mut fp, sp);
            } else {
                fp.items.push(Item::Sub(Box::new(sp)));
            }
        }
        Self::concat(p, fp);
    }

    fn flatten(&mut self, n: &JoinNode, p: &mut Problem, pool: &mut Vec<Expr>) {
        match n {
            JoinNode::Rel(r) => p.items.push(Item::Rel(*r)),
            JoinNode::Join(j) if matches!(j.jointype, JoinType::Semi | JoinType::Anti) => {
                // the LHS joins this problem; quals of one side alone go
                // below the join (an anti join keeps its LHS ones)
                let mut lp = Problem::default();
                let mark = pool.len();
                self.flatten(&j.larg, &mut lp, pool);
                if self.base_pool.0 == Some(&**j as *const JoinTree) {
                    pool.append(&mut self.base_pool.1);
                }
                // (the LHS's own join quals go first: deconstruct_jointree
                // distributes a join's after its children's)
                for c in pool.drain(mark..).collect::<Vec<_>>() {
                    self.distribute(&mut lp, c);
                }
                let mut lrels = Relids::new();
                rels_of(&j.larg, &mut lrels);
                let mut rrels = Relids::new();
                rels_of(&j.rarg, &mut rrels);
                let (mut rpool, mut onq) = (Vec::new(), Vec::new());
                let mut lhs = Relids::new();
                // the ON conjuncts of the RHS's inner joins reading the LHS
                // (a pulled-up IN subquery's LATERAL references) are the
                // semi join's, before its WHERE (lower in the tree)
                let mut qs = Vec::new();
                let mut rarg = j.rarg.clone();
                lateral_on_quals(&mut rarg, &rrels, &mut qs);
                if let Some(q) = j.quals.clone() {
                    conjuncts(q, &mut qs);
                }
                for c in qs {
                    let r = varnos(&c);
                    lhs.union_with(&(&r & &lrels));
                    // (one a LATERAL subquery of the RHS can filter: it
                    // runs per outer row anyway, get_baserel_parampathinfo)
                    if !r.is_empty() && r.is_subset(&rrels)
                        || self.lat_push(&c).is_some_and(|l| rrels.contains(&l))
                    {
                        rpool.push(c);
                    } else if j.jointype == JoinType::Semi && !r.is_empty() && r.is_disjoint(&rrels)
                    {
                        pool.push(c);
                    } else {
                        onq.push(c);
                    }
                }
                if lhs.is_empty() {
                    lhs = lrels;
                }
                let right = self.problem(&[&rarg], rpool, j.jointype != JoinType::Semi);
                // a semi join's quals join the equivalence classes (an
                // anti join's are outer-join quals)
                let (mut on, mut uniq) = (Vec::new(), Vec::new());
                let sq = self.q;
                for c in onq {
                    let ok = j.jointype == JoinType::Semi
                        && self.secure(&c)
                        && Self::ec_ok(&level0(&c), &lp)
                        && Self::ec_ok(&level0(&c), &right);
                    let c = if ok {
                        match self
                            .ecs
                            .process_with(self.cat, c.clone(), self.domain, &|e| {
                                clause_varnos(sq, e).into_iter().collect()
                            }) {
                            Ok(()) => {
                                uniq.push(self.add(c));
                                continue;
                            }
                            Err(c) => c,
                        }
                    } else {
                        c
                    };
                    let i = self.add(c);
                    on.push(i);
                    uniq.push(i);
                }
                // (stock's rule for a join's sides, the RHS staying one item)
                if self.width(&lp) + self.width(&right) <= self.limits.0 {
                    Self::concat(p, lp);
                } else {
                    self.part(p, lp);
                }
                p.items.push(Item::Semi(Box::new(SemiJoin {
                    jointype: j.jointype,
                    right,
                    on,
                    uniq,
                    lhs,
                })));
            }
            JoinNode::Join(j) if j.jointype == JoinType::Inner => {
                // (an empty RESULT entry joins nothing: a FromExpr of the
                // other side, [`super::pullup`])
                let empty = |n: &JoinNode| matches!(n, JoinNode::Rel(r) if super::pullup::empty_result(self.q.rte(*r)));
                let mut on = Vec::new();
                let mut before = Relids::new();
                problem_rels(p, &mut before);
                if j.rtindex == 0 {
                    // a FROM list (a pulled-up subquery's): the left spine
                    // of join-less inner joins
                    // ponytail: a FROM list first in another reads as part
                    // of it (the joins don't say where one ends)
                    let mut kids = Vec::new();
                    let mut n = n;
                    while let JoinNode::Join(j) = n
                        && j.jointype == JoinType::Inner
                        && j.rtindex == 0
                    {
                        if let Some(q) = j.quals.clone() {
                            conjuncts(q, &mut on);
                        }
                        kids.push(&j.rarg);
                        n = &j.larg;
                    }
                    kids.push(n);
                    kids.reverse();
                    if kids.iter().any(|k| !empty(k)) {
                        kids.retain(|k| !empty(k));
                    } else {
                        kids.drain(..kids.len() - 1);
                    }
                    self.fromlist(&kids, p, pool);
                } else {
                    let (mut lp, mut rp) = (Problem::default(), Problem::default());
                    if !empty(&j.larg) {
                        self.flatten(&j.larg, &mut lp, pool);
                    }
                    if !empty(&j.rarg) || empty(&j.larg) {
                        self.flatten(&j.rarg, &mut rp, pool);
                    }
                    if self.width(&lp) + self.width(&rp) <= self.limits.0 {
                        Self::concat(p, lp);
                        Self::concat(p, rp);
                    } else {
                        self.part(p, lp);
                        self.part(p, rp);
                    }
                    if let Some(q) = j.quals.clone() {
                        conjuncts(q, &mut on);
                    }
                }
                let mut scope = Relids::new();
                problem_rels(p, &mut scope);
                scope.retain(|r| !before.contains(r));
                for c in on {
                    if !c.has_vars() {
                        let i = self.add(c);
                        p.consts.push(i);
                        if !scope.is_empty() {
                            self.const_scope.insert(i, scope.clone());
                        }
                    } else {
                        pool.push(c);
                    }
                }
            }
            JoinNode::Join(j) => {
                let (mut lrels, mut rrels) = (Relids::new(), Relids::new());
                rels_of(&j.larg, &mut lrels);
                rels_of(&j.rarg, &mut rrels);
                let (mut lpool, mut rpool, mut on) = (Vec::new(), Vec::new(), Vec::new());
                // the inner-join quals of the nullable side reading the
                // other side (a pulled-up LATERAL subquery's) are this
                // join's quals, before its own: deconstruct_distribute's
                // lateral_clauses (else they'd filter the join's output)
                // matches src/backend/optimizer/plan/initsplan.c deconstruct_distribute
                let mut qs = Vec::new();
                let (mut larg, mut rarg) = (j.larg.clone(), j.rarg.clone());
                match j.jointype {
                    JoinType::Left => lateral_on_quals(&mut rarg, &rrels, &mut qs),
                    JoinType::Right => lateral_on_quals(&mut larg, &lrels, &mut qs),
                    _ => {}
                }
                if let Some(q) = j.quals.clone() {
                    conjuncts(q, &mut qs);
                }
                let clause_rels = qs.iter().flat_map(varnos).collect();
                let strict_rels = super::outerjoin::nonnullable_rels(self.cat, self.q, &qs)
                    .iter()
                    .collect();
                for c in qs {
                    let r = varnos(&c);
                    match j.jointype {
                        JoinType::Left if !r.is_empty() && r.is_subset(&rrels) => rpool.push(c),
                        JoinType::Left if self.lat_push(&c).is_some_and(|l| rrels.contains(&l)) => {
                            rpool.push(c)
                        }
                        JoinType::Right if !r.is_empty() && r.is_subset(&lrels) => lpool.push(c),
                        _ => on.push(self.add(c)),
                    }
                }
                let left = self.problem(&[&larg], lpool, j.jointype != JoinType::Left);
                let right = self.problem(&[&rarg], rpool, j.jointype != JoinType::Right);
                for &c in &on {
                    if let Some(oc) =
                        self.oj_clause(j.jointype, c, (&left, &lrels), (&right, &rrels))
                    {
                        self.oj.push(oc);
                    }
                }
                // a LEFT join on our nullable side that commutes out of it
                // (identity 3: our clauses read its LHS, not its RHS) has
                // its clauses cloned by stock (`commute_above_r`): they stay
                let nullable = match j.jointype {
                    JoinType::Left => Some(&right),
                    JoinType::Right => Some(&left),
                    _ => None,
                };
                let ours: Relids = on.iter().flat_map(|&c| varnos(&self.clauses[c])).collect();
                for it in nullable.iter().flat_map(|p| &p.items) {
                    let Item::Outer(lo) = it else { continue };
                    let (lo_l, lo_r) = match lo.jointype {
                        JoinType::Left => (&lo.left, &lo.right),
                        JoinType::Right => (&lo.right, &lo.left),
                        _ => continue,
                    };
                    let (mut lr, mut rr) = (Relids::new(), Relids::new());
                    problem_rels(lo_l, &mut lr);
                    problem_rels(lo_r, &mut rr);
                    if ours.is_disjoint(&lr) || !ours.is_disjoint(&rr) {
                        continue;
                    }
                    for oc in &mut self.oj {
                        if let OjClause::Left {
                            c, keep, cloned, ..
                        } = oc
                            && lo.on.contains(c)
                        {
                            *keep = true;
                            *cloned = true;
                        }
                    }
                }
                p.items.push(Item::Outer(Box::new(OuterJoin {
                    jointype: j.jointype,
                    ojrelid: j.rtindex,
                    left,
                    right,
                    on,
                    filter: Vec::new(),
                    clause_rels,
                    strict_rels,
                })));
            }
        }
    }

    /// `distribute_qual_to_rels` of a conjunct with variables: into an
    /// equivalence class if it can, else [`Build::place`].
    fn distribute(&mut self, p: &mut Problem, c: Expr) {
        if self.reconsider_full(&c) {
            return;
        }
        if let Some(l) = self.lat_push(&c) {
            let mut nulls = Relids::new();
            nullable_rels(p, &mut nulls);
            if !nulls.contains(&l) {
                self.pushed.entry(l).or_default().push(c);
                return;
            }
        }
        let ok = Self::ec_ok(&clause_varnos(self.q, &c), p);
        if !ok
            && self.domain == 1
            && self.secure(&c)
            && equivclass::candidate(self.cat, &c).is_some()
            && matches!(&c, Expr::Op(o)
                if level0(&o.args[0]).is_empty() != level0(&o.args[1]).is_empty())
        {
            self.top_consts.push(c.clone());
        }
        // a conjunct reading a nullable side above the outer joins nulling
        // it (its Vars marked so) is a class's too: its nulled members are
        // other members than the Vars below the joins, computable above
        // them (distribute_qual_to_rels, process_equivalence)
        let c = if (ok || self.nulled_above(&c, p)) && self.secure(&c) {
            let (q, scope) = (self.q, &self.null_scope);
            match self.ecs.process_with(self.cat, c, self.domain, &|e| {
                (&clause_varnos(q, e) | &nulled_rels(e, scope))
                    .into_iter()
                    .collect()
            }) {
                Ok(()) => return,
                Err(c) => c,
            }
        } else {
            c
        };
        self.place(p, c);
    }

    /// The scan, join or outer-join filter a conjunct goes to.
    fn place(&mut self, p: &mut Problem, c: Expr) {
        let r = clause_varnos(self.q, &c);
        let holder = p.items.iter().position(|it| {
            let mut s = Relids::new();
            item_rels(it, &mut s);
            r.is_subset(&s)
        });
        let Some(i) = holder else {
            let i = self.add(c);
            p.clauses.push(i);
            return;
        };
        match &mut p.items[i] {
            Item::Rel(rti) => self.pushed.entry(*rti).or_default().push(c),
            Item::Outer(o) => {
                // below the join only on its non-nullable side
                let side = match o.jointype {
                    JoinType::Left => Some(&mut o.left),
                    JoinType::Right => Some(&mut o.right),
                    _ => None,
                }
                .filter(|s| {
                    let mut rels = Relids::new();
                    problem_rels(s, &mut rels);
                    r.is_subset(&rels)
                });
                match side {
                    Some(s) => self.place(s, c),
                    None => {
                        let i = self.add(c);
                        o.filter.push(i);
                    }
                }
            }
            Item::Semi(sj) => self.place(&mut sj.right, c),
            Item::Sub(sp) => self.place(sp, c),
        }
    }
}

/// Move the ON conjuncts of `n`'s inner joins that read relations
/// outside `rels` to `out`.
fn lateral_on_quals(n: &mut JoinNode, rels: &Relids, out: &mut Vec<Expr>) {
    let JoinNode::Join(j) = n else { return };
    if j.jointype != JoinType::Inner {
        return;
    }
    lateral_on_quals(&mut j.larg, rels, out);
    lateral_on_quals(&mut j.rarg, rels, out);
    if let Some(q) = j.quals.take() {
        let mut cs = Vec::new();
        conjuncts(q, &mut cs);
        let (away, stay): (Vec<Expr>, Vec<Expr>) =
            cs.into_iter().partition(|c| !varnos(c).is_subset(rels));
        out.extend(away);
        j.quals = (!stay.is_empty()).then(|| super::sublinks::and_of(stay));
    }
}

/// The most items of a problem in `p`.
fn max_items(p: &Problem) -> usize {
    (p.items.iter())
        .map(|it| match it {
            Item::Rel(_) => 0,
            Item::Outer(o) => max_items(&o.left).max(max_items(&o.right)),
            Item::Semi(sj) => max_items(&sj.right),
            Item::Sub(sp) => max_items(sp),
        })
        .fold(p.items.len(), usize::max)
}

fn collect_rels(p: &Problem, out: &mut Vec<usize>) {
    for it in &p.items {
        match it {
            Item::Rel(r) => out.push(*r),
            Item::Outer(o) => {
                collect_rels(&o.left, out);
                collect_rels(&o.right, out);
            }
            Item::Semi(s) => collect_rels(&s.right, out),
            Item::Sub(sp) => collect_rels(sp, out),
        }
    }
}

/// `inner_join_rels` of a problem as [`Build`] makes it (before
/// [`Flat`]): the relations an inner join joins in it.
fn inner_rels(p: &Problem) -> Relids {
    let mut out = Relids::new();
    match p.items.as_slice() {
        [Item::Rel(_)] => {}
        [Item::Outer(o)] => {
            out.extend(inner_rels(&o.left));
            out.extend(inner_rels(&o.right));
        }
        [Item::Sub(sp)] => out = inner_rels(sp),
        _ => problem_rels(p, &mut out),
    }
    out
}

/// Outer joins made items of the problem holding them, so they can be
/// reordered (initsplan.c `deconstruct_recurse`, PG15's
/// `make_outerjoininfo` and `check_outerjoin_delay`): a LEFT or RIGHT
/// join's two sides join the problem as an [`Sj`] when the problem stays
/// within the collapse limit. A FULL join, and an outer join with a
/// variable-free inner ON conjunct below it or a LATERAL reference out of
/// its nullable side to other than its LHS or from a nullable side of
/// several items, stays one item.
/// ponytail: no nullingrels: quals keep their place by the relations they
/// need (PG15's `required_relids`), not by Vars marked as nulled.
struct Flat<'a> {
    q: &'a Query,
    cat: &'a catalog::CatalogSnapshot,
    clauses: &'a [Expr],
    /// [`Build::const_scope`].
    scope: &'a HashMap<usize, Relids>,
    /// The conjuncts checked below their problem's top, with their scopes.
    scoped: Vec<(usize, Relids)>,
    /// `join_collapse_limit`.
    join_limit: usize,
    lateral: &'a HashMap<usize, Relids>,
    req: HashMap<usize, Relids>,
    /// The PlaceHolderVars' `ph_eval_at`.
    phvs: Vec<Relids>,
    /// The constant FALSE quals of a flattened nullable side of one table
    /// (process_implied_equality's qualscope) and volatile variable-free
    /// quals scoped to one table: that table's restrictions.
    gating: Vec<(usize, usize)>,
}

impl Flat<'_> {
    fn problem(&mut self, p: Problem) -> Problem {
        let Problem {
            items,
            clauses,
            consts,
            ..
        } = p;
        let mut n = items.len();
        let mut out = Problem {
            consts,
            ..Problem::default()
        };
        let mut semi_quals = Vec::new();
        for it in items {
            match it {
                Item::Outer(o) => self.outer(*o, &mut out, &mut n),
                Item::Semi(mut sj) => {
                    sj.right = self.problem(std::mem::take(&mut sj.right));
                    semi_quals.extend(&sj.uniq);
                    out.items.push(Item::Semi(sj));
                }
                Item::Rel(r) => out.items.push(Item::Rel(r)),
                Item::Sub(sp) => out.items.push(Item::Sub(Box::new(self.problem(*sp)))),
            }
        }
        let mut rels = Relids::new();
        problem_rels(&out, &mut rels);
        self.scope_consts(&mut out, &rels);
        // its own quals (and its semi joins') are above its outer joins
        for c in semi_quals {
            self.delay(c, &mut out.ojs, true);
        }
        for c in clauses {
            self.delay(c, &mut out.ojs, true);
            out.clauses.push(c);
        }
        out
    }

    /// `check_outerjoin_delay`: a clause reading a nullable side of an
    /// outer join below it needs that join's relations (repeatedly);
    /// `pushed`: a pushed-down qual, which keeps the join from commuting
    /// with an upper one.
    fn delay(&mut self, c: usize, ojs: &mut [Sj], pushed: bool) {
        let read = varnos(&self.clauses[c]);
        let mut rels = clause_varnos(self.q, &self.clauses[c]);
        loop {
            let mut more = false;
            for sj in ojs.iter_mut() {
                if rels.is_disjoint(&sj.min_r) {
                    continue;
                }
                if !sj.min_l.is_subset(&rels) || !sj.min_r.is_subset(&rels) {
                    rels.extend(&sj.min_l | &sj.min_r);
                    more = true;
                }
                sj.delay_upper |= pushed;
            }
            if !more {
                break;
            }
        }
        if rels != read {
            self.req.insert(c, rels);
        }
    }

    /// matches initsplan.c distribute_qual_to_rels: a pseudoconstant
    /// conjunct of an inner join is checked by a gating Result where its
    /// join's relations (`qualscope`) are first joined (createplan.c
    /// create_gating_plan); one whose scope is below `rels` leaves `p`'s
    /// own check for [`Builder::gate`].
    fn scope_consts(&mut self, p: &mut Problem, rels: &Relids) {
        for c in std::mem::take(&mut p.consts) {
            let e = &self.clauses[c];
            let volatile = cost::func_volatility(self.cat, e, b'v');
            match self.scope.get(&c) {
                // a volatile one isn't a pseudoconstant: it runs per row
                // where its syntactic level's relations are (first) joined
                // (one table's: its restriction)
                Some(s)
                    if volatile && (s.len() < rels.len() || s.len() == 1) && s.is_subset(rels) =>
                {
                    match s.iter().collect::<Vec<_>>()[..] {
                        [&r] => self.gating.push((r, c)),
                        _ => {
                            self.req.insert(c, s.clone());
                            p.clauses.push(c);
                        }
                    }
                }
                Some(s)
                    if s.len() < rels.len()
                        && s.is_subset(rels)
                        && !is_const_false(e)
                        && !volatile =>
                {
                    p.scoped.push(c);
                    self.scoped.push((c, s.clone()));
                }
                _ => p.consts.push(c),
            }
        }
    }

    fn outer(&mut self, o: OuterJoin, out: &mut Problem, n: &mut usize) {
        let OuterJoin {
            jointype,
            ojrelid,
            left,
            right,
            on,
            filter,
            clause_rels,
            strict_rels,
        } = o;
        // (the constant TRUE replacements of reconsider_outer_join_clauses
        // only join the sides: extract_actual_join_clauses drops them)
        let pairs = !on.is_empty();
        let on: Vec<usize> = (on.into_iter())
            .filter(|&c| !matches!(&self.clauses[c], Expr::Const(k) if k.value.as_ref().is_some_and(|d| d.as_bool())))
            .collect();
        // a RIGHT join is a LEFT join turned around
        let (left, right, jointype) = match jointype {
            JoinType::Right => (right, left, JoinType::Left),
            jt => (left, right, jt),
        };
        let inner_r = inner_rels(&right);
        let (mut l, mut r) = (self.problem(left), self.problem(right));
        let (mut syn_l, mut syn_r) = (Relids::new(), Relids::new());
        problem_rels(&l, &mut syn_l);
        problem_rels(&r, &mut syn_r);
        // (each side's own: checked within it once flattened)
        if jointype == JoinType::Left {
            let all = &syn_l | &syn_r;
            self.scope_consts(&mut l, &all);
            self.scope_consts(&mut r, &all);
        }
        let size = l.items.len() + r.items.len();
        // (a nullable side of one table proven empty: its relation's)
        let one = match &r.items[..] {
            [Item::Rel(x)]
                if r.ojs.is_empty()
                    && r.consts.iter().all(|&c| is_const_false(&self.clauses[c])) =>
            {
                Some(*x)
            }
            _ => None,
        };
        let flat = jointype == JoinType::Left
            && l.consts.is_empty()
            && (r.consts.is_empty() || one.is_some())
            && size <= self.join_limit
            && *n + size - 1 <= self.join_limit
            // (a LATERAL reference out of the nullable side only into the
            // LHS: join_is_legal keeps the referencer inside the nullable
            // side until that joins its LHS)
            && (syn_r.iter())
                .filter_map(|x| self.lateral.get(x))
                .all(|refs| refs.iter().all(|x| syn_l.contains(x) || syn_r.contains(x)));
        if !flat {
            out.items.push(Item::Outer(Box::new(OuterJoin {
                jointype,
                ojrelid,
                left: l,
                right: r,
                on,
                filter,
                clause_rels,
                strict_rels,
            })));
            return;
        }
        if let Some(x) = one {
            self.gating.extend(r.consts.iter().map(|&c| (x, c)));
        }
        *n += size - 1;
        // make_outerjoininfo
        let mut min_l: Relids = &clause_rels & &syn_l;
        let mut min_r: Relids = &(&clause_rels | &inner_r) & &syn_r;
        // an outer join kept one item is a barrier (a FULL join's way)
        for (side, min) in [(&l, &mut min_l), (&r, &mut min_r)] {
            for it in &side.items {
                if let Item::Outer(_) = it {
                    item_rels(it, min);
                }
            }
        }
        // a lower one in our LHS whose RHS our ON conjuncts read and
        // aren't strict for can't commute with us (identity 3 needs it);
        // if they read its LHS too, it must be complete below us (our
        // min_lefthand keeps its ojrelid)
        let mut commute_below = Relids::new();
        for lo in &l.ojs {
            if clause_rels.is_disjoint(&lo.syn_r) {
                continue;
            }
            if strict_rels.is_disjoint(&lo.min_r) {
                min_l.extend(&lo.syn_l | &lo.syn_r);
            } else if clause_rels.is_disjoint(&lo.syn_l) {
                commute_below.extend(&lo.min_l | &lo.min_r);
                commute_below.extend(&lo.commute_below);
            } else {
                min_l.extend(&lo.min_l | &lo.min_r);
                min_l.extend(&lo.commute_below);
            }
        }
        // one in our RHS commutes out of it only if its ON conjuncts are
        // strict for its LHS, ours read its LHS but not its RHS, and no qual
        // between us reads its RHS
        for lo in &r.ojs {
            if !clause_rels.is_disjoint(&lo.syn_r)
                || clause_rels.is_disjoint(&lo.min_l)
                || !lo.lhs_strict
                || lo.delay_upper
            {
                min_r.extend(&lo.syn_l | &lo.syn_r);
            }
        }
        // a PlaceHolderVar it nulls is computed in its RHS (nullingrels
        // keep stock from commuting the join below its evaluation)
        for e in &self.phvs {
            if e.is_subset(&syn_r) {
                min_r.extend(e.iter());
            }
        }
        if min_l.is_empty() {
            min_l = syn_l.clone();
        }
        if min_r.is_empty() {
            min_r = syn_r.clone();
        }
        let sj = Sj {
            ojrelid,
            lhs_strict: !strict_rels.is_disjoint(&syn_l),
            syn_l,
            syn_r,
            min_l,
            min_r,
            delay_upper: false,
            on,
            commute_below,
            pairs,
        };
        for p in [l, r] {
            out.items.extend(p.items);
            out.clauses.extend(p.clauses);
            out.ojs.extend(p.ojs);
            out.scoped.extend(p.scoped);
        }
        out.ojs.push(sj);
        // quals from above it on its nullable side
        for &c in &filter {
            self.delay(c, &mut out.ojs, true);
        }
        out.clauses.extend(filter);
    }
}

/// A set of a problem's items (bit k: item k).
type Mask = u64;

/// An [`Sj`] in items of its problem (bitmasks).
struct SjMask {
    min_l: Mask,
    min_r: Mask,
    lhs_strict: bool,
}

/// joinrels.c `join_is_legal` for the LEFT joins: `Err` if joining `m1`
/// and `m2` breaks one, else the one it does, with whether `m2` holds its
/// LHS. (Semi and anti joins: see `make_join_rel`.)
fn join_is_legal(
    ojs: &[SjMask],
    m1: Mask,
    m2: Mask,
) -> std::result::Result<Option<(usize, bool)>, ()> {
    let j = m1 | m2;
    let mut found = None;
    let mut must_be_left = false;
    for (k, sj) in ojs.iter().enumerate() {
        // not relevant unless the join overlaps its RHS without being
        // within it, and it isn't done in an input already
        if sj.min_r & j == 0 || j & !sj.min_r == 0 {
            continue;
        }
        let done = |m: Mask| (sj.min_l | sj.min_r) & !m == 0;
        if done(m1) || done(m2) {
            continue;
        }
        let side = if sj.min_l & !m1 == 0 && sj.min_r & !m2 == 0 {
            Some(false)
        } else if sj.min_l & !m2 == 0 && sj.min_r & !m1 == 0 {
            Some(true)
        } else {
            None
        };
        match side {
            Some(rev) => {
                if found.is_some() {
                    return Err(());
                }
                found = Some((k, rev));
            }
            // both inputs overlap its RHS: an earlier allowed violation
            None if m1 & sj.min_r != 0 && m2 & sj.min_r != 0 => {}
            // associating into its RHS: must not touch its LHS, and must
            // be a strict LEFT join itself (identity 3)
            None if j & sj.min_l != 0 => return Err(()),
            None => must_be_left = true,
        }
    }
    if must_be_left && !found.is_some_and(|(k, _)| ojs[k].lhs_strict) {
        return Err(());
    }
    Ok(found)
}

/// joinrels.c `has_join_restriction` (outer joins): `m` overlaps an outer
/// join's sides without holding it.
fn has_join_restriction(ojs: &[SjMask], m: Mask) -> bool {
    ojs.iter()
        .any(|sj| (sj.min_l | sj.min_r) & !m != 0 && (sj.min_l & m != 0 || sj.min_r & m != 0))
}

/// joinrels.c `have_join_order_restriction` (outer joins; the caller
/// checks `has_legal_joinclause`): the two do an outer join, or both
/// hold part of its LHS or RHS.
fn have_join_order_restriction(ojs: &[SjMask], a: Mask, b: Mask) -> bool {
    ojs.iter().any(|sj| {
        let within = |x: Mask, y: Mask| sj.min_l & !x == 0 && sj.min_r & !y == 0;
        within(a, b)
            || within(b, a)
            || sj.min_r & a != 0 && sj.min_r & b != 0
            || sj.min_l & a != 0 && sj.min_l & b != 0
    })
}

/// An equivalence class member: an index into [`Members`].
type VarKey = usize;

/// A side of a merge-joinable clause (`EquivalenceMember`): the
/// expression, the relations it reads, the operator's input type.
struct Member {
    expr: Expr,
    relids: Relids,
    typ: Oid,
}

#[derive(Default)]
struct Members(Vec<Member>);

impl Members {
    /// The member `e` is, if any.
    fn find(&self, e: &Expr) -> Option<VarKey> {
        let e = cost::strip(e);
        self.0.iter().position(|m| same_member(&m.expr, e))
    }

    fn add(&mut self, e: &Expr, typ: Oid) -> VarKey {
        if let Some(k) = self.find(e) {
            return k;
        }
        let e = cost::strip(e).clone();
        self.0.push(Member {
            relids: varnos(&e),
            expr: e,
            typ,
        });
        self.0.len() - 1
    }

    /// The members reading join PlaceHolderVars read their `ph_eval_at`.
    /// (A nulled member's: the relations its outer joins need too.)
    fn phv_relids(&mut self, phvs: &[JoinPhv], scopes: &HashMap<usize, Relids>) {
        for m in &mut self.0 {
            m.relids = &phv_varnos(&m.expr, phvs) | &nulled_rels(&m.expr, scopes);
        }
    }
}

/// `equal()` of two members: Vars by their column and nulling.
fn same_member(a: &Expr, b: &Expr) -> bool {
    match (a, b) {
        (Expr::Var(x), Expr::Var(y)) => {
            x.varno == y.varno
                && x.varattno == y.varattno
                && x.varlevelsup == y.varlevelsup
                && x.varnullingrels.0 == y.varnullingrels.0
        }
        (x, y) => crate::nodes::nullingrels::equal(x, y),
    }
}

/// A path's sort order (`PathKey`): by btree `opfamily` under collation
/// `coll`, ascending unless `reverse`, on each of `vars` (all equal in the
/// path's relation: the members of its equivalence class there).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Pk {
    vars: Rc<[VarKey]>,
    opfamily: Oid,
    coll: Oid,
    reverse: bool,
    nulls_first: bool,
}

/// A merge-joinable clause `l = r` (`mergeopfamilies`): its sides and
/// first btree opfamily.
#[derive(Clone, Copy, Debug)]
struct MClause {
    l: VarKey,
    r: VarKey,
    family: Oid,
    /// The operator's input collation (`ec_collation`).
    coll: Oid,
}

/// How a join is done.
#[derive(Clone, PartialEq)]
enum Method {
    Nest,
    /// A nested loop over a parameterized inner scan, with the join
    /// relation's rows.
    NestParam {
        rows: f64,
    },
    /// A nested loop over a Material of the inner side.
    NestMat,
    /// `parallel`: a Parallel Hash Join (a shared table built from a
    /// partial inner side).
    Hash {
        batches: f64,
        parallel: bool,
        /// The table's estimated rows and width, and a Parallel Hash's
        /// other participants (for [`Plan::Hash`]).
        size: (f64, i32, u32),
    },
    /// A merge join; the sides are sorted on these pathkeys first if
    /// they aren't already; `mat`: a Material over the inner side.
    Merge {
        outer_sort: Option<Vec<Pk>>,
        /// Leading outer sort keys the outer side is already sorted on
        /// (an Incremental Sort when nonzero).
        outer_presorted: usize,
        inner_sort: Option<Vec<Pk>>,
        mat: bool,
        strategies: Vec<(Oid, bool, bool)>,
    },
}

/// A join path's plan shape.
enum Shape {
    /// A scan path of a relation (its scan paths' index).
    Rel(usize, usize),
    /// A parameterized scan of a relation.
    Param(usize, Rc<ParamPath>),
    /// A Memoize over a parameterized inner side.
    Memo(Rc<Shape>, Rc<Memo>),
    Join {
        method: Method,
        jointype: JoinType,
        outer: Rc<Shape>,
        inner: Rc<Shape>,
        /// Hash or merge clauses, each with whether to commute it (outer
        /// side first).
        conds: Vec<(usize, bool)>,
        joinqual: Vec<usize>,
        qual: Vec<usize>,
        /// `inner_unique`, with the join's `SemiAntiJoinFactors`.
        unique: Option<(f64, f64)>,
        /// A parameterized join's required outer relations: their Vars in
        /// its quals are an upper nested loop's parameters.
        req: Relids,
        /// The path's rows (all workers') and width, for the plan
        /// (`copy_generic_path_info`); `None`: EXPLAIN recomputes them.
        size: Option<(f64, i32)>,
    },
    /// Proven empty (a constant FALSE inner join clause).
    Dummy(Rc<Shape>, Relids),
    /// A gating Result over `child` checking variable-free quals once
    /// (createplan.c `create_gating_plan`).
    Gate(Rc<Shape>, Vec<usize>),
    /// A partitionwise join: an Append of child joins, each a shape of
    /// its partition position's solver.
    /// With merge keys a Merge Append (the children flagged sorted first).
    PwAppend(Vec<(usize, Rc<Shape>, bool)>, Relids, Option<Rc<Vec<Pk>>>),
    /// A Gather over a partial path; with `merge` keys a Gather Merge
    /// (the child sorted on them first if `Some`, incrementally on that
    /// many presorted keys if more than 0).
    Gather {
        child: Rc<Shape>,
        workers: u32,
        merge: Option<(Vec<Pk>, Option<usize>)>,
        /// The path's rows, for the plan.
        rows: Option<f64>,
    },
    /// A semi join RHS made unique on `keys` (each with its btree
    /// opfamily and the join operator's collation): a hashed Agg, else a
    /// Unique over the child (sorted on `sort` first if given; on `keys`
    /// if that is empty: pathkeys carry no collation).
    Unique {
        child: Rc<Shape>,
        keys: Vec<(Expr, Oid, Oid)>,
        sort: Option<Vec<Pk>>,
        hash: Option<AggHash>,
    },
    /// A join the foreign tables' wrapper does remotely (a `ForeignPath`
    /// of a join relation).
    Foreign(Rc<FdwRel>, Relids, Est),
    /// Eager aggregation's Partial Agg of a grouped relation over `child`
    /// (sorted on the keys first if `sort`; hashed with `hash`).
    PartialAgg {
        child: Rc<Shape>,
        info: Rc<eager::AggInfo>,
        aggs: Rc<Vec<Aggref>>,
        /// (its presorted keys: an incremental sort if more than 0)
        sort: Option<usize>,
        hash: Option<AggHash>,
    },
}

/// A parameterized index scan of a base relation (an `IndexPath` with
/// `param_info`).
struct ParamPath {
    plan: Plan,
    est: Est,
    disabled: u32,
    /// The nested loop parameters it reads (`NestLoopParam`s).
    params: Vec<(usize, Expr)>,
    /// The join clauses it enforces (`ppi_clauses`).
    clauses: Vec<usize>,
}

/// A `MemoizePath`'s cache keys and estimates.
#[derive(Clone)]
struct Memo {
    keys: Vec<Expr>,
    binary: bool,
    calls: f64,
    ndistinct: f64,
    entries: u32,
    hit_ratio: f64,
    mem_limit: u64,
}

/// [`Solver::hash_parts`]: hash clauses, inner keys, other quals.
type HashParts<'a> = (
    Vec<(usize, bool)>,
    Vec<&'a Expr>,
    Vec<&'a Expr>,
    cost::SemiCost,
);

/// A parameterized path of a relation (one with `param_info`): its
/// required outer relations (`PATH_REQ_OUTER`, no LATERAL ones) and the
/// clauses it enforces (`get_param_path_clause_serials`).
#[derive(Clone)]
struct PPath {
    path: Path,
    req: Relids,
    serials: Rc<Relids>,
}

/// A relation's parameterized paths, and its join's row counts per
/// parameterization (`ppilist`'s `ppi_rows`).
#[derive(Default)]
struct ParamRel {
    paths: Vec<PPath>,
    ppi: Vec<(Relids, f64)>,
}

/// `add_path` of a parameterized path (pathnode.c): a path goes when
/// another is no worse in cost, pathkeys, rows and parallel safety and
/// needs no more outer relations. `unparam`: the relation's other paths,
/// which only remove (their outer relations are none).
fn add_ppath(list: &mut Vec<PPath>, new: PPath, unparam: &[Path]) {
    use std::cmp::Ordering::*;
    let none = Relids::new();
    // add_path's comparison of `new` and `old`: (remove old, accept new)
    let cmp = |new: &Path, nreq: &Relids, old: &Path, oreq: &Relids| {
        // bms_subset_compare: Less = `new` needs a subset
        let outer = match (nreq.is_subset(oreq), oreq.is_subset(nreq)) {
            (true, true) => Some(Equal),
            (true, false) => Some(Less),
            (false, true) => Some(Greater),
            _ => None,
        };
        let (Some(costcmp), Some(keyscmp)) = (
            compare(new, old, FUZZ, false),
            compare_pathkeys(&new.pathkeys, &old.pathkeys),
        ) else {
            return (false, true);
        };
        let new_wins = matches!(outer, Some(Equal | Less))
            && new.est.rows <= old.est.rows
            && new.par_unsafe <= old.par_unsafe;
        let old_wins = matches!(outer, Some(Equal | Greater))
            && new.est.rows >= old.est.rows
            && new.par_unsafe >= old.par_unsafe;
        match (costcmp, keyscmp) {
            (Equal, Equal) if outer == Some(Equal) => {
                let remove = if new.par_unsafe != old.par_unsafe {
                    !new.par_unsafe && old.par_unsafe
                } else if new.est.rows != old.est.rows {
                    new.est.rows < old.est.rows
                } else {
                    compare(new, old, 1.0000000001, false) == Some(Less)
                };
                (remove, remove)
            }
            (Equal, Equal) => (new_wins, !old_wins),
            (Equal, Less) | (Less, Equal | Less) => (new_wins, true),
            (Equal, Greater) | (Greater, Equal | Greater) => (false, !old_wins),
            _ => (false, true),
        }
    };
    if unparam
        .iter()
        .any(|u| !cmp(&new.path, &new.req, u, &none).1)
    {
        return;
    }
    let mut insert_at = 0;
    let mut i = 0;
    while i < list.len() {
        let old = &list[i];
        let (remove, accept) = cmp(&new.path, &new.req, &old.path, &old.req);
        if !accept {
            return;
        }
        if remove {
            list.remove(i);
            continue;
        }
        if new.path.disabled > old.path.disabled
            || (new.path.disabled == old.path.disabled && new.path.est.total >= old.path.est.total)
        {
            insert_at = i + 1;
        }
        i += 1;
    }
    list.insert(insert_at, new);
}

/// [`Solver::left_paths`]'s parameterized paths: the join's, the sides'
/// (LHS, RHS), `param_source_rels` and the problem's LEFT joins.
type LeftParam<'x> = (
    &'x mut ParamRel,
    &'x [PPath],
    &'x [PPath],
    &'x Relids,
    &'x [Sj],
);

/// Class-made join clauses by who made them first: a join's restriction
/// list (`joins`; [`Builder::joined`] orients them), else a parameterized
/// join, its outer relations' member first (`first`: that member's
/// relations).
#[derive(Default)]
struct EcMade {
    joins: super::HashSet<usize>,
    first: HashMap<usize, Relids>,
    /// Made before any join: by an index's paths, that table's member
    /// first ([`index_made`]: whether that is the clause's left side).
    index: HashMap<usize, bool>,
}

/// Parameterized paths by (relation, required outer relations).
type ParamPaths = HashMap<(usize, Relids), Option<Rc<ParamPath>>>;

#[derive(Clone)]
struct Path {
    /// Not `parallel_safe` (has a Gather, or its relation isn't); `add_path`
    /// keeps a parallel-safe path that an unsafe one beats only on cost.
    par_unsafe: bool,
    disabled: u32,
    est: Est,
    shape: Rc<Shape>,
    pathkeys: Vec<Pk>,
}

/// `compare_path_costs_fuzzily`; `None` = different (one cheaper in
/// total, the other at startup, with `startup`: `consider_startup`).
fn compare(a: &Path, b: &Path, fuzz: f64, startup: bool) -> Option<std::cmp::Ordering> {
    compare_costs((a.disabled, a.est), (b.disabled, b.est), fuzz, startup)
}

/// [`compare`] of (disabled nodes, estimate) pairs.
fn compare_costs(
    (ad, a): (u32, Est),
    (bd, b): (u32, Est),
    fuzz: f64,
    startup: bool,
) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering::*;
    if ad != bd {
        return Some(ad.cmp(&bd));
    }
    Some(if a.total > b.total * fuzz {
        if startup && b.startup > a.startup * fuzz {
            return None;
        }
        Greater
    } else if b.total > a.total * fuzz {
        if startup && a.startup > b.startup * fuzz {
            return None;
        }
        Less
    } else if a.startup > b.startup * fuzz {
        Greater
    } else if b.startup > a.startup * fuzz {
        Less
    } else {
        Equal
    })
}

/// Pathkeys of the same equivalence class and order (`a` of some
/// relation, `b` on the whole class).
fn same_ec(a: &Pk, b: &Pk) -> bool {
    a.opfamily == b.opfamily
        && a.coll == b.coll
        && a.reverse == b.reverse
        && a.nulls_first == b.nulls_first
        && a.vars.iter().any(|v| b.vars.contains(v))
}

/// `compare_pathkeys`: `Less` = `a` is better (longer), `None` = different.
fn compare_pathkeys(a: &[Pk], b: &[Pk]) -> Option<std::cmp::Ordering> {
    let n = a.len().min(b.len());
    (a[..n] == b[..n]).then(|| b.len().cmp(&a.len()))
}

/// `pathkeys_contained_in(want, have)`.
fn contained_in(want: &[Pk], have: &[Pk]) -> bool {
    want.len() <= have.len() && want == &have[..want.len()]
}

/// `add_path` among paths of one relation (same rows, no
/// parameterization); `startup`: the relation's `consider_startup`.
fn add_path(list: &mut Vec<Path>, new: Path, startup: bool) {
    use std::cmp::Ordering::*;
    let mut insert_at = 0;
    let mut i = 0;
    while i < list.len() {
        let old = &list[i];
        let mut remove_old = false;
        let costcmp = compare(&new, old, FUZZ, startup);
        if let (Some(costcmp), Some(keyscmp)) =
            (costcmp, compare_pathkeys(&new.pathkeys, &old.pathkeys))
        {
            match (costcmp, keyscmp) {
                // (a parallel-safe path goes only to a parallel-safe one)
                (Equal, Less) => remove_old = new.par_unsafe <= old.par_unsafe,
                (Equal, Greater) if new.par_unsafe >= old.par_unsafe => return,
                (Equal, Equal) if new.par_unsafe != old.par_unsafe => {
                    if new.par_unsafe {
                        return;
                    }
                    remove_old = true;
                }
                (Equal, Equal) => {
                    if compare(&new, old, 1.0000000001, startup) == Some(Less) {
                        remove_old = true;
                    } else {
                        return;
                    }
                }
                (Less, k) if k != Greater => remove_old = new.par_unsafe <= old.par_unsafe,
                (Greater, k) if k != Less && new.par_unsafe >= old.par_unsafe => return,
                _ => {}
            }
        }
        if remove_old {
            list.remove(i);
        } else {
            if new.disabled > old.disabled
                || (new.disabled == old.disabled && new.est.total >= old.est.total)
            {
                insert_at = i + 1;
            }
            i += 1;
        }
    }
    list.insert(insert_at, new);
}

/// `add_path_precheck`: false if [`add_path`] would reject a path of
/// `disabled` nodes, estimate `est`, `pathkeys` and `par_unsafe` (an old
/// path cheaper, its pathkeys as good), so the caller needn't build it.
/// Like stock's it stops at the first old path not cheaper (the list is
/// in cost order). Stock's runs on initial (lower bound) costs and
/// ignores parallel safety; ours gets final costs, so it checks parallel
/// safety as add_path does and rejects exactly what add_path would (no
/// old path it passes could be one add_path removes: those are cheaper).
// matches src/backend/optimizer/util/pathnode.c add_path_precheck
fn precheck(
    list: &[Path],
    disabled: u32,
    est: Est,
    pathkeys: &[Pk],
    par_unsafe: bool,
    startup: bool,
) -> bool {
    use std::cmp::Ordering::*;
    for old in list {
        if old.disabled != disabled {
            if disabled < old.disabled {
                break;
            }
        } else if est.total <= old.est.total * FUZZ {
            break;
        }
        if compare_costs((disabled, est), (old.disabled, old.est), FUZZ, startup) == Some(Greater)
            && matches!(
                compare_pathkeys(pathkeys, &old.pathkeys),
                Some(Equal | Greater)
            )
            && par_unsafe >= old.par_unsafe
        {
            return false;
        }
    }
    true
}

/// Stock's `add_path_precheck` on a join's initial (lower bound) costs
/// `(startup, total)` and `disabled` nodes, before final costing: false
/// if an old path of `list` beats them with pathkeys as good (parallel
/// safety not looked at).
// matches src/backend/optimizer/util/pathnode.c add_path_precheck
fn precheck_initial(
    list: &[Path],
    disabled: u32,
    (startup, total): (f64, f64),
    pathkeys: &[Pk],
    consider_startup: bool,
) -> bool {
    use std::cmp::Ordering::*;
    for old in list {
        if old.disabled != disabled {
            if disabled < old.disabled {
                break;
            }
        } else if total <= old.est.total * FUZZ {
            break;
        }
        if (startup > old.est.startup * FUZZ || !consider_startup)
            && matches!(
                compare_pathkeys(pathkeys, &old.pathkeys),
                Some(Equal | Greater)
            )
        {
            return false;
        }
    }
    true
}

/// `add_partial_path_precheck`: [`precheck_initial`] of a partial path
/// against the partial paths `list` (decided by the first one clearly
/// better or worse), else against the relation's complete paths.
// matches src/backend/optimizer/util/pathnode.c add_partial_path_precheck
fn partial_precheck_initial(
    list: &[Path],
    complete: &[Path],
    disabled: u32,
    (startup, total): (f64, f64),
    pathkeys: &[Pk],
    consider_startup: bool,
) -> bool {
    use std::cmp::Ordering::*;
    for old in list {
        // (Less: the new path is cheaper; None: each wins on one cost)
        let costcmp = if old.disabled != disabled {
            Some(disabled.cmp(&old.disabled))
        } else if total > old.est.total * FUZZ {
            if consider_startup && old.est.startup > startup * FUZZ {
                None
            } else {
                Some(Greater)
            }
        } else if old.est.total > total * FUZZ {
            if consider_startup && startup > old.est.startup * FUZZ {
                None
            } else {
                Some(Less)
            }
        } else if startup > old.est.startup * FUZZ {
            Some(Greater)
        } else if old.est.startup > startup * FUZZ {
            Some(Less)
        } else {
            Some(Equal)
        };
        let (Some(costcmp), Some(keyscmp)) = (costcmp, compare_pathkeys(pathkeys, &old.pathkeys))
        else {
            continue;
        };
        if costcmp == Greater && keyscmp != Less {
            return false;
        }
        if costcmp == Less && keyscmp != Greater {
            return true;
        }
    }
    precheck_initial(
        complete,
        disabled,
        (startup, total),
        pathkeys,
        consider_startup,
    )
}

/// `compare_path_costs`: `startup` (STARTUP_COST) or total first.
fn cheaper(a: &Path, b: &Path, startup: bool) -> std::cmp::Ordering {
    let (a1, a2, b1, b2) = if startup {
        (a.est.startup, a.est.total, b.est.startup, b.est.total)
    } else {
        (a.est.total, a.est.startup, b.est.total, b.est.startup)
    };
    a.disabled
        .cmp(&b.disabled)
        .then(a1.partial_cmp(&b1).unwrap_or(std::cmp::Ordering::Equal))
        .then(a2.partial_cmp(&b2).unwrap_or(std::cmp::Ordering::Equal))
}

/// `set_cheapest`: the index of the cheapest total (or startup) path.
fn cheapest_of(list: &[Path], startup: bool) -> usize {
    use std::cmp::Ordering::*;
    let mut best = 0;
    for (i, p) in list.iter().enumerate().skip(1) {
        let c = cheaper(&list[best], p, startup);
        if c == Greater
            || (c == Equal && compare_pathkeys(&list[best].pathkeys, &p.pathkeys) == Some(Greater))
        {
            best = i;
        }
    }
    best
}

fn cheapest(list: &[Path]) -> Path {
    list[cheapest_of(list, false)].clone()
}

/// [`dummy_paths`] of the join of `a` and `b` (its columns are both
/// sides').
fn dummy_join(a: &[Path], b: &[Path], jointype: JoinType, relids: &Relids) -> Vec<Path> {
    let (ca, cb) = (cheapest(a), cheapest(b));
    let join = Path {
        par_unsafe: false,
        shape: Rc::new(Shape::Join {
            method: Method::Nest,
            jointype,
            outer: ca.shape.clone(),
            inner: cb.shape.clone(),
            conds: Vec::new(),
            joinqual: Vec::new(),
            qual: Vec::new(),
            unique: None,
            req: Relids::new(),
            size: None,
        }),
        est: Est {
            width: ca.est.width + cb.est.width,
            ..ca.est
        },
        ..ca
    };
    dummy_paths(&[join], relids)
}

/// `mark_dummy_rel`: the one path of a relation proven empty.
fn dummy_paths(list: &[Path], relids: &Relids) -> Vec<Path> {
    let best = cheapest(list);
    let shape = match &*best.shape {
        Shape::Dummy(_, r) if r == relids => best.shape.clone(),
        _ => Rc::new(Shape::Dummy(best.shape.clone(), relids.clone())),
    };
    vec![Path {
        par_unsafe: false,
        disabled: 0,
        est: Est {
            width: best.est.width,
            ..Est::default()
        },
        pathkeys: Vec::new(),
        shape,
    }]
}

/// `get_cheapest_path_for_pathkeys`.
fn cheapest_for_pathkeys<'p>(list: &'p [Path], keys: &[Pk], startup: bool) -> Option<&'p Path> {
    let mut best: Option<&Path> = None;
    for p in list {
        if !contained_in(keys, &p.pathkeys) {
            continue;
        }
        if best.is_none_or(|b| cheaper(b, p, startup) == std::cmp::Ordering::Greater) {
            best = Some(p);
        }
    }
    best
}

/// A join relation of a problem: its items (bitmask), relations, rows
/// and paths.
struct JoinRel {
    /// What the wrapper of its foreign tables knows of it (`fdw_private`;
    /// set once, from the first pair of input relations: `fdw_tried`).
    fdw: Option<FdwRel>,
    fdw_tried: bool,
    mask: Mask,
    relids: Relids,
    rows: f64,
    paths: Vec<Path>,
    /// `partial_pathlist`, cheapest first.
    partial: Vec<Path>,
    /// `consider_parallel`.
    safe: bool,
    /// Its partitioning, if partitionwise joinable.
    pw: Option<Box<partwise::PwJoin>>,
    /// A child relation's grouped relation (eager aggregation; a parent's
    /// are by mask in the join search).
    grouped: Option<Box<eager::Grouped>>,
    /// Its parameterized paths.
    param: ParamRel,
}

/// A relation the wrapper of its foreign tables can do remotely: one of
/// them (the routine's), their server, and the wrapper's state.
#[derive(Clone)]
struct FdwRel {
    relid: Oid,
    server: Oid,
    /// `RelOptInfo.userid` (0: the current user).
    user: Oid,
    private: crate::fdw::RelPrivate,
    /// A join's: its foreign path's estimates.
    est: Option<Est>,
    /// A join's path with pathkeys: its remote query sorts.
    sorted: bool,
    /// A join's local join path EvalPlanQual rechecks a row with
    /// (`fdw_outerpath`), and its pathkeys.
    epq: Option<(Rc<Shape>, Rc<Vec<Pk>>)>,
    /// A sorted join's: the keys its local join path is sorted on first
    /// (postgres_fdw's add_paths_with_pathkeys_for_rel `sorted_epq_path`).
    epq_sort: Option<Rc<Vec<Pk>>>,
    /// postgres_fdw's `use_remote_estimate`: a join's, either side's.
    remote_est: bool,
    /// In a local join path (`epq_shape`): built as its own local join
    /// path (a sorted join's sorts), not as the Foreign Scan.
    as_local: bool,
}

/// What one `add_paths_to_joinrel` call joins.
#[derive(Clone, Copy)]
struct JoinSides<'p> {
    jointype: JoinType,
    outer: &'p [Path],
    orels: &'p Relids,
    inner: &'p [Path],
    irels: &'p Relids,
    /// The join relation's relations.
    jrels: &'p Relids,
    /// Clauses evaluated at the join and (outer joins) after it; only
    /// `quals` can be hash or merge clauses.
    quals: &'p [usize],
    filter: &'p [usize],
    rows: f64,
    /// The join relation's rows (`rows` is a partial path's share).
    rel_rows: f64,
    /// `SemiAntiJoinFactors` (semi, anti and unique-inner joins).
    factors: Option<(f64, f64)>,
    /// `inner_unique`: an outer row has at most one inner match.
    unique: bool,
    /// The join relation's `consider_parallel`.
    safe: bool,
    /// The inner side is a grouped relation (eager aggregation): no
    /// parameterized scans of its relations.
    grouped_inner: bool,
    /// Making partial paths ([`Solver::add_partial`]): the join
    /// relation's complete paths (for `add_partial_path_precheck`).
    complete: Option<&'p [Path]>,
}

/// An inheritance parent of a join search: its members' scans (as
/// `ScanRel`s over their own columns), its restriction clauses and
/// whether run-time pruning applies (a partitioned table).
struct InhRel<'a> {
    /// Each member and its scan (none: a RESULT member).
    members: Vec<(InhChild, Option<ScanRel<'a>>)>,
    quals: &'a [Expr],
    relid: Oid,
    pruning: bool,
}

struct Solver<'s, 'a> {
    est: &'s Estimator<'a>,
    plans: &'a HashMap<usize, ScanPaths>,
    clauses: &'a [Expr],
    /// Per clause: an operator clause a hash join could use.
    hashop: Vec<bool>,
    /// Per clause: a merge-joinable one.
    mclause: Vec<Option<MClause>>,
    /// Merge-joinable join clauses with a variable-free side: the other
    /// side and the family ([`const_merge_side`]).
    cmerge: Vec<(VarKey, Oid)>,
    members: &'s Members,
    ec: &'s EcInfo,
    /// The join clauses (of inner joins and outer joins' ON).
    joinclauses: Vec<usize>,
    /// ORDER BY's pathkeys (`query_pathkeys`), on whole classes.
    query: Vec<Pk>,
    /// `query_pathkeys`: [`query`](Self::query), else a grouped or
    /// DISTINCT query's (`standard_qp_callback`), on whole classes.
    qp: Vec<Pk>,
    /// GROUP BY's and DISTINCT's pathkeys, on whole classes: leading
    /// keys among them in any order are useful (`group_pathkeys`,
    /// `distinct_pathkeys`).
    unordered: Vec<Vec<Pk>>,
    en: Enable,
    env: &'s Env<'a>,
    /// The level as planner hooks see it, when there are any.
    jadv: Option<&'s ext::hooks::QueryLevel>,
    /// EvalPlanQual may recheck the joins' rows (UPDATE, DELETE, row
    /// marks): a foreign join keeps a local join path for it.
    epq: bool,
    /// The tables whose parameterized index scans a nested loop can use.
    scanrels: &'s HashMap<usize, ScanRel<'a>>,
    /// The inheritance parents whose parameterized Appends it can use.
    inh_rels: &'s HashMap<usize, InhRel<'a>>,
    /// Their parameterized paths by (relation, required outer relations).
    ppaths: RefCell<ParamPaths>,
    /// The parameter of each outer Var such a scan reads, and the next
    /// free parameter number.
    pvars: &'s RefCell<Vec<(Var, usize)>>,
    next_param: &'s Cell<usize>,
    /// Semi join RHSs made unique, with their rows
    /// (`adjust_rowcount_for_semijoins`).
    semi_unique: RefCell<Vec<(Relids, f64)>>,
    /// `lateral_relids` of the LATERAL relations.
    lateral: &'s HashMap<usize, Relids>,
    /// Their `direct_lateral_relids`.
    direct: &'s HashMap<usize, Relids>,
    /// [`JoinSearch::const_ecs`].
    const_ecs: &'s [Relids],
    /// The members, btree families and collation of the classes with a
    /// constant (a unique-ified semi join key in one is redundant).
    const_classes: &'s [(Vec<Expr>, Vec<Oid>, Oid)],
    /// Their scans' parameters.
    lparams: &'s HashMap<usize, Vec<(usize, Expr)>>,
    /// A table computing lateral PlaceHolderVars: its Memoize cache keys
    /// (joinpath.c `extract_lateral_vars_from_PHVs`).
    lkeys: &'s HashMap<usize, Vec<Expr>>,
    phvs: &'s [JoinPhv],
    /// [`super::Level::attr_needed`] and the columns only their scans'
    /// quals read (a foreign join's remote EXPLAIN's target list).
    attr_needed: &'s super::AttrNeeded,
    scan_only: &'s super::HashSet<(usize, i16)>,
    /// The query's PlaceHolderVars (scan and join ones).
    placeholders: &'a [PlaceHolder],
    /// A table's scan computing PlaceHolderVars (`Planner::virtual_scan`).
    virt: &'s dyn Fn(usize, Plan) -> Plan,
    /// The relations `innerrel_is_unique` may prove distinct.
    distinct: &'s HashMap<usize, Distinct<'a>>,
    /// [`JoinSearch::req`].
    req: &'s HashMap<usize, Relids>,
    /// The top join relation's partial paths (for partial aggregation).
    top_partial: RefCell<Vec<Path>>,
    /// Solving a semi join's RHS: the relations outside it its paths may
    /// be parameterized by (stock joins the RHS in the same search), and
    /// the RHS relation's parameterized paths when solved.
    outer_prels: RefCell<Relids>,
    /// While solving a semi or anti join's RHS: the ON conjuncts of the
    /// joins it is the RHS of (in its tables' `joininfo`, so in their
    /// parameterized paths).
    semi_on: RefCell<Vec<usize>>,
    top_param: RefCell<Vec<PPath>>,
    /// [`JoinSearch::scoped`].
    scoped: &'s [(usize, Relids)],
    /// The relations of the problem being searched when a variable-free
    /// conjunct of it is parallel restricted: that join relation isn't
    /// `consider_parallel` (no partial paths).
    restricted: RefCell<Relids>,
    /// Eager aggregation's setup, and the top grouped relation's paths.
    eager: Option<&'s eager::Setup>,
    top_grouped: RefCell<Vec<Path>>,
    /// The query's LIMIT with a row count (or an EXISTS subquery's one
    /// row): `tuple_fraction > 0`, so relations `consider_startup`.
    limit: Option<super::cost::LimitArgs>,
    /// Per partition position, its solver (partitionwise joins).
    kids: Vec<Solver<'s, 'a>>,
    pw: Option<&'s partwise::Setup>,
    /// The partition position this solver joins (a child join's).
    kid: Option<&'a partwise::Kid>,
    /// The partitioning of the last solved problem's (or outer join
    /// item's) relation.
    top_pw: RefCell<Option<Box<partwise::PwJoin>>>,
    /// Its wrapper's state, if its foreign tables' wrapper can do it.
    top_fdw: RefCell<Option<FdwRel>>,
    /// The join clauses pushed into LATERAL TABLESAMPLE scans (still join
    /// clauses for `have_partkey_equi_join`).
    lat_quals: &'s [Expr],
    /// Each join relation's first pair of input relations
    /// ([`super::JoinOrder`]).
    pairs: &'s RefCell<Vec<(Relids, Relids)>>,
    /// The level's range table length.
    nrtable: usize,
    /// The join clauses of the problem being joined (for parameterized
    /// paths).
    /// `None`: no parameterized join paths here.
    joininfo: RefCell<Option<param::JoinInfo>>,
    /// [`EcMade`].
    ec_made: &'s RefCell<EcMade>,
    /// Per clause list: its selectivity (one clause: RestrictInfo's `norm_selec`),
    /// and its merge scan fractions by first pathkey's strategy
    /// (`scansel_cache`): computed once, not per join pair.
    sel_cache: RefCell<HashMap<Vec<usize>, f64>>,
    scansel_cache: ScanselCache,
    /// A hash clause's inner key's bucket stats by (clause, inner key is
    /// its left arg): RestrictInfo's left/right_bucketsize and mcvfreq,
    /// like stock kept from the first call though they depend on its
    /// bucket count.
    bucket_cache: RefCell<HashMap<(usize, bool), (f64, f64)>>,
    /// [`Solver::join_pathkeys`] by join relation set (as a bit word),
    /// then outer pathkeys (stock's are canonical: it only truncates them).
    #[allow(clippy::type_complexity)]
    jpk_cache: RefCell<HashMap<u64, Vec<(Vec<Pk>, Vec<Pk>)>>>,
    /// Parallel safety of a base relation's plan (`(r, k)`), of a base
    /// relation (`(r, usize::MAX)`): stock's RelOptInfo/Path parallel_safe,
    /// set once.
    safe_cache: RefCell<HashMap<(usize, usize), bool>>,
    /// Parallel safety of a clause by index (RestrictInfo's).
    clause_safe: RefCell<HashMap<usize, bool>>,
    /// [`super::type_hashable`] by type (the typcache's).
    hashable: RefCell<HashMap<Oid, bool>>,
    /// A child join's solver: the problem's relations (outside semi joins'
    /// RHSs) and outer joins over its partitions, for parameterized paths
    /// (set with `joininfo`).
    kid_param: RefCell<Option<KidParam>>,
    /// [`Solver::unneeded_width`] by relation set: the same for every
    /// path of a join relation (stock computes it once in build_joinrel_tlist).
    /// (keyed by the range table indexes' bits; sets with one >= 64 are
    /// not cached)
    unneeded: RefCell<HashMap<u64, i32>>,
}

/// [`Solver::scansel_cache`]: (clause, (btree family, descending, nulls
/// first)) to its left then right side's fractions.
type ScanselCache = RefCell<HashMap<(usize, (Oid, bool, bool)), (f64, f64, f64, f64)>>;

impl<'a> Solver<'_, 'a> {
    /// The initial-cost precheck of a join path of `s` into `list`
    /// ([`precheck_initial`], or [`partial_precheck_initial`] when making
    /// partial paths); `disabled`: initial_cost_*'s disabled nodes.
    fn pre(
        &self,
        list: &[Path],
        s: &JoinSides,
        disabled: u32,
        cost: (f64, f64),
        pathkeys: &[Pk],
    ) -> bool {
        let startup = self.limit.is_some();
        match s.complete {
            Some(c) => partial_precheck_initial(list, c, disabled, cost, pathkeys, startup),
            None => precheck_initial(list, disabled, cost, pathkeys, startup),
        }
    }

    /// [`add_path`] into a relation's (not partial) path list.
    fn add_path(&self, list: &mut Vec<Path>, new: Path) {
        add_path(list, new, self.limit.is_some())
    }

    /// `add_partial_path`: [`add_path`] into a relation's partial path
    /// list, whose fuzzy cost comparison counts startup costs too where
    /// the relation's `consider_startup` (a LIMIT: tuple_fraction > 0).
    // matches src/backend/optimizer/util/pathnode.c add_partial_path
    fn add_partial_path(&self, list: &mut Vec<Path>, new: Path) {
        add_path(list, new, self.limit.is_some())
    }

    /// approx_tuple_count's product of the clauses' selectivities, each
    /// cached.
    fn clause_sels(&self, ids: impl IntoIterator<Item = usize>) -> f64 {
        ids.into_iter().map(|c| self.sel(&[c])).product()
    }

    /// The selectivity of the clauses `ids` together, cached.
    fn sel(&self, ids: &[usize]) -> f64 {
        if let Some(&v) = self.sel_cache.borrow().get(ids) {
            return v;
        }
        let v = self.est.selectivity(&self.exprs(ids), LVL);
        self.sel_cache.borrow_mut().insert(ids.to_vec(), v);
        v
    }

    fn type_hashable(&self, t: Oid) -> bool {
        let cached = self.hashable.borrow().get(&t).copied();
        cached.unwrap_or_else(|| {
            let v = super::type_hashable(self.est.cat, t);
            self.hashable.borrow_mut().insert(t, v);
            v
        })
    }

    /// The relations outside `rels` that LATERAL references in them read
    /// (a path's `required_outer`).
    fn req(&self, rels: &Relids) -> Relids {
        if self.lateral.is_empty() {
            return Relids::new();
        }
        (rels.iter())
            .filter_map(|r| self.lateral.get(r))
            .flatten()
            .filter(|r| !rels.contains(r))
            .copied()
            .collect()
    }

    /// The relations clause `c` needs (`required_relids`).
    fn req_rels(&self, c: usize) -> Relids {
        (self.req.get(&c).cloned()).unwrap_or_else(|| varnos(&self.clauses[c]))
    }

    fn exprs(&self, ids: &[usize]) -> Vec<&'a Expr> {
        ids.iter().map(|&i| &self.clauses[i]).collect()
    }

    fn plan_of(&self, r: usize, k: usize) -> &'a Plan {
        &self.plans[&r][k].0
    }

    /// costsize.c `get_foreign_key_join_selectivity` of an inner or left
    /// join of `a` and `b`: the foreign keys' clauses leave `quals`, and
    /// their selectivity is 1 / the referenced table's size.
    /// ponytail: not for semi / anti joins (stock uses the referenced
    /// relation's restriction selectivity there).
    fn fk_sel(&self, a: &Relids, b: &Relids, quals: &mut Vec<usize>) -> f64 {
        let mut sel = 1.0;
        for fk in &self.ec.fks {
            let across = |x: &Relids, y: &Relids| x.contains(&fk.con) && y.contains(&fk.refr);
            if !across(a, b) && !across(b, a) {
                continue;
            }
            let matches = |c: usize| {
                fk.cols.iter().any(|col| match col {
                    FkCol::Ec(k) => self.ec.of.get(&c) == Some(k),
                    FkCol::Loose(l) => l.contains(&c),
                    FkCol::Const(_) => false,
                })
            };
            let (removed, rest): (Vec<usize>, Vec<usize>) =
                quals.iter().partition(|&&c| matches(c));
            // (every clause expected, else it might double-count)
            let want: usize = (fk.cols.iter())
                .map(|col| match col {
                    FkCol::Ec(_) => 1,
                    FkCol::Loose(l) => l.len(),
                    FkCol::Const(_) => 0,
                })
                .sum();
            if removed.is_empty() || removed.len() != want {
                continue;
            }
            *quals = rest;
            sel *= 1.0 / fk.ref_tuples.max(1.0);
            // a column a class with a constant restricts on both sides:
            // the referenced side's restriction divided out
            for col in &fk.cols {
                if let FkCol::Const(e) = col {
                    let s0 = self.est.selectivity(&[e], LVL);
                    if s0 > 0.0 {
                        sel /= s0;
                    }
                }
            }
        }
        sel.clamp(0.0, 1.0)
    }

    /// [`dummy_paths`] of a LEFT join's nullable side (`mark_dummy_rel`:
    /// a base relation's rows become 0 too).
    fn dummy_rel(&self, list: &[Path], relids: &Relids) -> Vec<Path> {
        if let [r] = relids.iter().collect::<Vec<_>>()[..] {
            self.est.mark_dummy(LVL, *r);
        }
        dummy_paths(list, relids)
    }

    /// `is_dummy_rel`.
    fn is_dummy(&self, list: &[Path]) -> bool {
        list.iter().any(|p| match &*p.shape {
            Shape::Dummy(..) => true,
            Shape::Rel(r, k) => super::is_dummy_plan(self.plan_of(*r, *k)),
            _ => false,
        })
    }

    /// `restriction_is_constant_false`.
    fn const_false(&self, ids: &[usize]) -> bool {
        ids.iter().any(|&c| is_const_false(&self.clauses[c]))
    }

    /// `cost_rescan` of a path.
    fn rescan(&self, p: &Path) -> (f64, f64) {
        match &*p.shape {
            Shape::Rel(r, k) => self.est.rescan(self.plan_of(*r, *k), p.est, LVL),
            Shape::Param(_, pp) => self.est.rescan(&pp.plan, p.est, LVL),
            Shape::Memo(_, m) => {
                (self.est.cp).memoize_rescan(p.est, m.ndistinct, m.entries, m.hit_ratio)
            }
            Shape::Join {
                method: Method::Hash { batches, .. },
                ..
            } => self.est.cp.rescan_of(
                Rescan::HashJoin {
                    one_batch: *batches == 1.0,
                },
                p.est,
            ),
            _ => self.est.cp.rescan_of(Rescan::Plain, p.est),
        }
    }

    /// `ExecMaterializesOutput` of a path's node.
    fn materializes(&self, p: &Path) -> bool {
        matches!(&*p.shape, Shape::Rel(r, k) if matches!(
            self.plan_of(*r, *k),
            Plan::FunctionScan { .. }
                | Plan::TableFuncScan { .. }
                | Plan::CteScan { .. }
                | Plan::WorkTableScan { .. }
        ))
    }

    /// `ExecSupportsMarkRestore` of a path's node.
    fn supports_mark(&self, p: &Path) -> bool {
        matches!(&*p.shape, Shape::Rel(r, k) if matches!(self.plan_of(*r, *k), Plan::IndexScan { .. }))
    }

    /// The hash clauses among `ids` for these sides (`hash_inner_and_outer`).
    fn hash_clauses(&self, ids: &[usize], outer: &Relids, inner: &Relids) -> Vec<(usize, bool)> {
        let mut out = Vec::new();
        for &i in ids {
            if !self.hashop[i] {
                continue;
            }
            let Expr::Op(o) = &self.clauses[i] else {
                continue;
            };
            // (a join PlaceHolderVar reads its ph_eval_at)
            let (l, r) = (
                phv_varnos(&o.args[0], self.phvs),
                phv_varnos(&o.args[1], self.phvs),
            );
            // matches util/restrictinfo.c make_restrictinfo_internal
            // can_join: both sides read relations, different ones (else
            // `t1.a = 1` would pass clause_sides_match_join as a hash clause)
            if l.is_empty() || r.is_empty() || !l.is_disjoint(&r) {
                continue;
            }
            if l.is_subset(outer) && r.is_subset(inner) {
                out.push((i, false));
            } else if l.is_subset(inner)
                && r.is_subset(outer)
                && self.est.cat.oper(o.opno).is_some_and(|op| op.oprcom != 0)
            {
                out.push((i, true));
            }
        }
        out
    }

    // --- pathkeys (pathkeys.c), equivalence classes as closures ---

    /// The Vars equal to `seed` in a relation of `rels` by `family`: the
    /// equivalence class members there, in class order.
    fn closure(
        &self,
        seed: &[VarKey],
        rels: Option<&Relids>,
        family: Oid,
        coll: Oid,
    ) -> Vec<VarKey> {
        self.ec.closure(self.members, seed, rels, family, coll)
    }

    fn member_rels(&self, v: VarKey) -> &Relids {
        &self.members.0[v].relids
    }

    /// The outer and inner Var of merge clause `c`.
    fn sides(&self, c: usize, outer_is_left: bool) -> (MClause, VarKey, VarKey) {
        let m = self.mclause[c].expect("a merge clause");
        if outer_is_left {
            (m, m.l, m.r)
        } else {
            (m, m.r, m.l)
        }
    }

    /// `pathkeys_useful_for_merging` + `truncate_useless_pathkeys` (no
    /// query pathkeys) for a relation of `rels`.
    fn useful(&self, rels: &Relids, mut keys: Vec<Pk>) -> Vec<Pk> {
        // pathkeys_useful_for_ordering
        let order = (keys.iter().zip(&self.qp))
            .take_while(|(k, q)| same_ec(k, q))
            .count();
        if order == keys.len() {
            return keys;
        }
        // count_common_leading_pathkeys_unordered
        let order = (self.unordered.iter())
            .map(|set| {
                (keys.iter())
                    .take_while(|k| set.iter().any(|q| same_ec(k, q)))
                    .count()
            })
            .fold(order, usize::max);
        let n = keys
            .iter()
            .take_while(|pk| {
                self.right_merge_direction(pk)
                    && self.joinclauses.iter().any(|&c| {
                        self.mclause[c].is_some_and(|m| {
                            let (l, r) = (self.member_rels(m.l), self.member_rels(m.r));
                            m.family == pk.opfamily
                                && (pk.vars.contains(&m.l) || pk.vars.contains(&m.r))
                                && !(l.is_disjoint(rels) && r.is_disjoint(rels))
                                && !(l.is_subset(rels) && r.is_subset(rels))
                        })
                    })
                    // ponytail: a relation alone (we can't tell when the
                    // clause's join is formed: stock's PlaceHolderVar side)
                    || rels.len() == 1 && self.cmerge.iter().any(|&(k, f)| {
                        f == pk.opfamily && pk.vars.contains(&k) && self.member_rels(k) == rels
                    })
            })
            .count();
        keys.truncate(n.max(order));
        keys
    }

    /// `right_merge_direction`: ORDER BY's direction for its class, else
    /// ascending.
    fn right_merge_direction(&self, pk: &Pk) -> bool {
        match (self.qp.iter()).find(|q| {
            q.opfamily == pk.opfamily
                && q.coll == pk.coll
                && pk.vars.iter().any(|v| q.vars.contains(v))
        }) {
            Some(q) => q.reverse == pk.reverse,
            None => !pk.reverse,
        }
    }

    /// `build_join_pathkeys`.
    fn join_pathkeys(&self, s: &JoinSides, outer: &[Pk]) -> Vec<Pk> {
        if matches!(
            s.jointype,
            JoinType::Full | JoinType::Right | JoinType::RightAnti
        ) {
            return Vec::new();
        }
        let word = s.jrels.word();
        if let Some(w) = word
            && let Some(es) = self.jpk_cache.borrow().get(&w)
            && let Some(e) = es.iter().find(|e| e.0 == outer)
        {
            return e.1.clone();
        }
        let keys = outer
            .iter()
            .map(|pk| Pk {
                vars: self
                    .closure(&pk.vars, Some(s.jrels), pk.opfamily, pk.coll)
                    .into(),
                ..pk.clone()
            })
            .collect();
        let v = self.useful(s.jrels, keys);
        if let Some(w) = word {
            let mut c = self.jpk_cache.borrow_mut();
            c.entry(w).or_default().push((outer.to_vec(), v.clone()));
        }
        v
    }

    /// `select_mergejoin_clauses`: the merge clauses (with whether the
    /// outer side is the left one), and whether a merge join may be done.
    fn merge_clauses(&self, s: &JoinSides) -> (Vec<(usize, bool)>, bool) {
        let mut out = Vec::new();
        let mut nonmergeable = false;
        for &c in s.quals {
            let Some(m) = self.mclause[c] else {
                if !matches!(self.clauses[c], Expr::Const(_)) {
                    nonmergeable = true;
                }
                continue;
            };
            let (l, r) = (self.member_rels(m.l), self.member_rels(m.r));
            let left = if l.is_subset(s.orels) && r.is_subset(s.irels) {
                true
            } else if l.is_subset(s.irels) && r.is_subset(s.orels) {
                let Expr::Op(o) = &self.clauses[c] else {
                    unreachable!()
                };
                if self.est.cat.oper(o.opno).is_none_or(|op| op.oprcom == 0) {
                    nonmergeable = true;
                    continue;
                }
                false
            } else {
                nonmergeable = true;
                continue;
            };
            out.push((c, left));
        }
        let allowed = !(matches!(
            s.jointype,
            JoinType::Right | JoinType::Full | JoinType::RightAnti
        ) && nonmergeable);
        (out, allowed)
    }

    /// `select_outer_pathkeys_for_merge` (no query pathkeys).
    fn outer_pathkeys_for_merge(&self, s: &JoinSides, mcs: &[(usize, bool)]) -> Vec<Pk> {
        let mut ecs: Vec<(Pk, i64)> = Vec::new();
        for &(c, left) in mcs {
            let (m, o, _) = self.sides(c, left);
            let pk = Pk {
                vars: self.closure(&[o], Some(s.orels), m.family, m.coll).into(),
                opfamily: m.family,
                coll: m.coll,
                reverse: false,
                nulls_first: false,
            };
            if ecs.iter().any(|(e, _)| *e == pk) {
                continue;
            }
            let score = (self.closure(&[o], None, m.family, m.coll).iter())
                .filter(|&&v| self.member_rels(v).is_disjoint(s.jrels))
                .count() as i64;
            ecs.push((pk, score));
        }
        let mut out = Vec::new();
        if !self.qp.is_empty() {
            // the ORDER BY keys first if they are all merge classes
            let found: Vec<Option<usize>> = (self.qp.iter())
                .map(|q| {
                    ecs.iter().position(|(e, _)| {
                        e.opfamily == q.opfamily
                            && e.coll == q.coll
                            && e.vars.iter().any(|v| q.vars.contains(v))
                    })
                })
                .collect();
            let matches = found.iter().take_while(|f| f.is_some()).count();
            let as_outer = |ecs: &[(Pk, i64)], q: &Pk, j: usize| Pk {
                vars: ecs[j].0.vars.clone(),
                ..q.clone()
            };
            if matches == found.len() {
                for (q, j) in self.qp.iter().zip(&found) {
                    let j = j.expect("matched");
                    out.push(as_outer(&ecs, q, j));
                    ecs[j].1 = -1;
                }
            } else if matches == mcs.len() {
                return (self.qp.iter().zip(&found))
                    .take(matches)
                    .map(|(q, j)| as_outer(&ecs, q, j.expect("matched")))
                    .collect();
            }
        }
        while let Some(best) = (0..ecs.len()).fold(None, |b: Option<usize>, j| match b {
            Some(b) if ecs[j].1 <= ecs[b].1 => Some(b),
            _ if ecs[j].1 >= 0 => Some(j),
            b => b,
        }) {
            ecs[best].1 = -1;
            out.push(ecs[best].0.clone());
        }
        out
    }

    /// `find_mergeclauses_for_outer_pathkeys`.
    fn mergeclauses_for(&self, keys: &[Pk], mcs: &[(usize, bool)]) -> Vec<(usize, bool)> {
        let mut out = Vec::new();
        for pk in keys {
            let matched: Vec<(usize, bool)> = mcs
                .iter()
                .copied()
                .filter(|&(c, left)| {
                    let (m, o, _) = self.sides(c, left);
                    m.family == pk.opfamily && m.coll == pk.coll && pk.vars.contains(&o)
                })
                .collect();
            if matched.is_empty() {
                break;
            }
            out.extend(matched);
        }
        out
    }

    /// `make_inner_pathkeys_for_merge`.
    fn inner_pathkeys(&self, s: &JoinSides, mcs: &[(usize, bool)], outer: &[Pk]) -> Vec<Pk> {
        let mut out: Vec<Pk> = Vec::new();
        let mut lop = outer.iter();
        let mut opk: Option<&Pk> = None;
        for &(c, left) in mcs {
            let (m, o, i) = self.sides(c, left);
            if opk.is_none_or(|p| !p.vars.contains(&o)) {
                opk = lop.next();
            }
            let Some(op) = opk else { break };
            let pk = Pk {
                vars: self.closure(&[i], Some(s.irels), m.family, m.coll).into(),
                opfamily: op.opfamily,
                coll: op.coll,
                reverse: op.reverse,
                nulls_first: op.nulls_first,
            };
            if !out.iter().any(|p| p.vars == pk.vars) {
                out.push(pk);
            }
        }
        out
    }

    /// `trim_mergeclauses_for_inner_pathkeys`.
    fn trim_mergeclauses(&self, mcs: &[(usize, bool)], keys: &[Pk]) -> Vec<(usize, bool)> {
        let mut out = Vec::new();
        let mut it = keys.iter();
        let Some(mut pk) = it.next() else {
            return out;
        };
        let mut matched = false;
        for &(c, left) in mcs {
            let (_, _, i) = self.sides(c, left);
            if !pk.vars.contains(&i) {
                if !matched {
                    break;
                }
                let Some(next) = it.next() else { break };
                pk = next;
            }
            if pk.vars.contains(&i) {
                out.push((c, left));
                matched = true;
            } else {
                break;
            }
        }
        out
    }

    // --- join paths (joinpath.c) ---

    /// `cheapest_parameterized_paths` of the inner side when it is a
    /// table: one per set of outer relations a join clause needs
    /// (`consider_index_join_outer_rels`), within the outer side.
    /// ponytail: no unions of clauses' outer relations (an index on
    /// columns joined to two other tables uses one of them). None for a
    /// grouped inner side (its paths are Partial Aggs, not the table's).
    fn param_paths(&self, s: &JoinSides) -> Vec<(usize, Relids, Rc<ParamPath>)> {
        let Some(&r) = s.irels.first().filter(|_| !s.grouped_inner) else {
            return Vec::new();
        };
        if s.irels.len() != 1 || !(self.scanrels.contains_key(&r) || self.inh_rels.contains_key(&r))
        {
            return Vec::new();
        }
        let rset = Relids::from([r]);
        let mut reqs: Vec<Relids> = Vec::new();
        // (a LATERAL relation's paths are parameterized by its references
        // too: get_baserel_parampathinfo's required_outer)
        let lat: Relids = (self.lateral.get(&r))
            .map(|l| l & s.orels)
            .unwrap_or_default();
        // (and by what the outer side is: a sub-problem's relation
        // reading one outside it)
        let avail = s.orels | &self.req(s.orels);
        let mut push = |v: Relids| {
            let v = &v | &lat;
            if !v.is_empty() && v.is_subset(&avail) && !v.is_disjoint(s.orels) && !reqs.contains(&v)
            {
                reqs.push(v);
            }
        };
        push(Relids::new());
        for &c in s.quals {
            let mut v = phv_varnos(&self.clauses[c], self.phvs);
            if !self.ec.of.contains_key(&c) && v.remove(&r) {
                push(v);
            }
        }
        for keys in &self.ec.keys {
            if keys.iter().any(|&m| *self.member_rels(m) == rset) {
                for &m in keys {
                    if self.member_rels(m).is_disjoint(&rset) {
                        push(self.member_rels(m).clone());
                    }
                }
            }
        }
        reqs.into_iter()
            .filter_map(|req| Some((r, req.clone(), self.param_path(r, req, s.quals)?)))
            .filter(|(_, _, pp)| !pp.clauses.is_empty())
            .collect()
    }

    /// `paraminfo_get_equal_hashops` over a parameterized path's join
    /// clauses: their outer-side expressions, and whether to compare them
    /// bytewise (a clause that isn't a hashable equality).
    // matches src/backend/optimizer/path/joinpath.c paraminfo_get_equal_hashops
    fn clause_keys(&self, clauses: &[usize], s: &JoinSides) -> Option<(Vec<Expr>, bool)> {
        let mut keys: Vec<Expr> = Vec::new();
        let mut binary = false;
        for &c in clauses {
            let Expr::Op(op) = &self.clauses[c] else {
                return None;
            };
            if op.args.len() != 2 {
                return None;
            }
            binary |= !self.hashop[c];
            // clause_sides_match_join: one side the outer relations', the
            // other the inner ones' (not a SubPlan reading the outer side
            // too: its other Params would be no key)
            let (a, b) = (varnos(&op.args[0]), varnos(&op.args[1]));
            let k = if !a.is_empty() && a.is_subset(s.orels) && b.is_disjoint(s.orels) {
                &op.args[0]
            } else if !b.is_empty() && b.is_subset(s.orels) && a.is_disjoint(s.orels) {
                &op.args[1]
            } else {
                return None;
            };
            if !keys.contains(k) {
                keys.push(k.clone());
            }
        }
        (!keys.is_empty()).then_some((keys, binary))
    }

    /// `innerrel_is_unique` (analyzejoins.c) of this join direction,
    /// with add_paths_to_joinrel's cases: the inner side is one relation
    /// proven distinct on the join's own mergejoinable clauses.
    fn inner_unique(&self, s: &JoinSides) -> bool {
        match s.jointype {
            JoinType::Semi | JoinType::UniqueInnerPartial => return false,
            JoinType::UniqueInner => return true,
            _ => {}
        }
        if s.irels.len() != 1 {
            return false;
        }
        let r = *s.irels.first().expect("one relation");
        // (a LATERAL relation's join clauses moved into its scan are still
        // the join's restriction list)
        let jr = s.orels | s.irels;
        let lat: Vec<&Expr> = match self.lateral.contains_key(&r) {
            true => (self.lat_quals.iter())
                .filter(|e| {
                    let v = varnos(e);
                    v.contains(&r) && v.is_subset(&jr)
                })
                .collect(),
            false => Vec::new(),
        };
        if s.quals.is_empty() && s.filter.is_empty() && lat.is_empty() {
            return false;
        }
        let Some(d) = self.distinct.get(&r) else {
            return false;
        };
        let cat = self.est.cat;
        let cols: Vec<JoinCol> = (s.quals.iter())
            .filter(|&&c| self.mclause[c].is_some())
            .map(|&c| &self.clauses[c])
            .chain(lat.into_iter().filter(|e| {
                matches!(e, Expr::Op(o) if o.args.len() == 2
                    && cat.oper(o.opno).is_some_and(|op| op.oprcanmerge))
            }))
            .filter_map(|e| {
                let Expr::Op(op) = e else {
                    return None;
                };
                let (l, rr) = (varnos(&op.args[0]), varnos(&op.args[1]));
                let inner = if l.is_subset(s.orels) && rr.is_subset(s.irels) {
                    &op.args[1]
                } else if rr.is_subset(s.orels) && l.is_subset(s.irels) {
                    &op.args[0]
                } else {
                    return None;
                };
                Some(JoinCol { op, inner })
            })
            .collect();
        analyzejoins::is_distinct_for(self.est.cat, r, d, &cols)
    }

    /// [`Self::inner_unique`] of `s`, and then its `SemiAntiJoinFactors`
    /// if it had none (`compute_semi_anti_join_factors`: `rhs` and
    /// `rhs_rows` are the join's `min_righthand` side, whichever side is
    /// inner).
    fn with_unique<'p>(&self, s: JoinSides<'p>, rhs: &Relids, rhs_rows: f64) -> JoinSides<'p> {
        let unique = self.inner_unique(&s);
        let factors = match s.factors {
            None if unique => {
                let quals = self.exprs(s.quals);
                let inner_rows = cheapest(s.inner).est.rows;
                Some(match s.jointype {
                    // eqjoinsel goes by the SpecialJoinInfo's join type:
                    // a plain join's selectivity, not a semi join's
                    JoinType::Inner | JoinType::Left | JoinType::Right | JoinType::Full => {
                        let sel = self.sel(s.quals);
                        let count = if sel > 0.0 { inner_rows.max(1.0) } else { 1.0 };
                        (sel, count)
                    }
                    _ => self
                        .est
                        .semi_factors(&quals, &bset(rhs), rhs_rows, inner_rows, LVL),
                })
            }
            f => f,
        };
        JoinSides {
            unique,
            factors,
            ..s
        }
    }

    /// A LATERAL join relation's path is parameterized by the outer side:
    /// the join clauses movable into it go to its own quals
    /// (`get_joinrel_parampathinfo`, `join_clause_is_movable_into`); the
    /// path, and the clauses left to the join of `s`.
    fn push_into_lateral_join(&self, s: &JoinSides, ci: Path) -> (Path, Vec<usize>) {
        // (not those the inner join took already: make_join_rel)
        let mut inside = Vec::new();
        self.outside_clauses(&ci.shape, &mut inside);
        let quals: Vec<usize> = (s.quals.iter().copied())
            .filter(|c| !inside.contains(c))
            .collect();
        let Shape::Join {
            method,
            jointype,
            outer,
            inner,
            conds,
            joinqual,
            qual,
            unique,
            req,
            size,
        } = &*ci.shape
        else {
            return (ci, quals);
        };
        // (a LEFT join's ON clauses too: an outer-join clause only can't go
        // into the join's outer side)
        if !matches!(
            s.jointype,
            JoinType::Inner | JoinType::Semi | JoinType::Left
        ) {
            return (ci, quals);
        }
        let need = self.req(s.irels);
        // (not one movable into a parameterized input of the inner join:
        // that input's, as stock sees it; get_joinrel_parampathinfo)
        let inputs: Vec<(Relids, Relids)> = [outer, inner]
            .iter()
            .filter_map(|sh| {
                let r = shape_rels(sh);
                let mut req = self.req(&r);
                let mut pc = Vec::new();
                param_clauses(sh, &mut pc);
                req.extend(pc.iter().flat_map(|&c| varnos(&self.clauses[c])));
                (!req.is_subset(&r)).then(|| (&r | &req, r))
            })
            .collect();
        // (and none its parameterized paths enforce: create_nestloop_path
        // drops those, get_param_path_clause_serials)
        let mut done = Vec::new();
        param_clauses(&ci.shape, &mut done);
        let (moved, rest): (Vec<usize>, Vec<usize>) = (quals.iter())
            .filter(|c| !done.contains(c))
            .partition(|&&c| {
                let v = self.req_rels(c);
                v.is_subset(s.jrels)
                    && !v.is_disjoint(s.irels)
                    && !v.is_disjoint(&need)
                    && !(inputs.iter())
                        .any(|(and_req, r)| v.is_subset(and_req) && !v.is_disjoint(r))
            });
        if moved.is_empty() {
            return (ci, rest);
        }
        let (mut joinqual, mut qual) = (joinqual.clone(), qual.clone());
        match jointype {
            JoinType::Inner | JoinType::Semi => joinqual.extend(&moved),
            _ => qual.extend(&moved),
        }
        let shape = Shape::Join {
            method: method.clone(),
            jointype: *jointype,
            outer: outer.clone(),
            inner: inner.clone(),
            conds: conds.clone(),
            joinqual,
            qual,
            unique: *unique,
            req: req | &need,
            size: *size,
        };
        (
            Path {
                shape: Rc::new(shape),
                ..ci
            },
            rest,
        )
    }

    /// The clauses joins within `s` evaluate that read relations outside
    /// them (moved into a LATERAL join: make_join_rel).
    fn outside_clauses(&self, s: &Shape, out: &mut Vec<usize>) {
        match s {
            Shape::Join {
                outer,
                inner,
                conds,
                joinqual,
                qual,
                ..
            } => {
                let rels = shape_rels(s);
                out.extend(
                    (conds.iter().map(|c| c.0))
                        .chain(joinqual.iter().chain(qual).copied())
                        .filter(|&c| !self.req_rels(c).is_subset(&rels)),
                );
                self.outside_clauses(outer, out);
                self.outside_clauses(inner, out);
            }
            Shape::Memo(c, _) | Shape::Unique { child: c, .. } | Shape::Gate(c, _) => {
                self.outside_clauses(c, out)
            }
            _ => {}
        }
    }

    /// `get_memoize_path`: a Memoize over inner path `ip` for outer path
    /// `o`, caching by `keys` (`binary`: compared bytewise).
    fn memoize_path(
        &self,
        s: &JoinSides,
        o: &Path,
        ip: &Path,
        mut keys: Vec<Expr>,
        mut binary: bool,
    ) -> Option<Path> {
        if !self.en.memoize
            || !self.adv_allows(s, pgs::NESTLOOP_MEMOIZE)
            || o.est.rows < 2.0
            || keys.is_empty()
        {
            return None;
        }
        // (a semi or anti join only with a unique inner side, whose
        // Memoize then stops at the first row)
        if !matches!(
            s.jointype,
            JoinType::Inner | JoinType::Left | JoinType::UniqueOuter
        ) && !(s.unique && matches!(s.jointype, JoinType::Semi | JoinType::Anti))
        {
            return None;
        }
        let cat = self.est.cat;
        if keys.iter().any(|k| func_volatility(cat, k, b'v')) {
            return None;
        }
        // paraminfo_get_equal_hashops: the key types need a hash function
        // (lookup_type_cache TYPECACHE_HASH_PROC: never plain RECORD)
        if !keys.iter().all(|k| self.type_hashable(k.typ())) {
            return None;
        }
        // paraminfo_get_equal_hashops: an outer query level's Param buried
        // in a key is a key by itself too (binary mode); here every
        // PARAM_EXEC Param a key holds is one (InitPlan outputs are SubPlans;
        // a SubPlan's own output Params, in its test, are not)
        fn exec_params(e: &Expr, out: &mut Vec<Expr>) {
            match e {
                Expr::Param(p) if p.paramkind == ParamKind::Exec => {
                    if !out.contains(e) {
                        out.push(e.clone());
                    }
                }
                Expr::SubPlan(sp) => sp.args.iter().for_each(|a| exec_params(a, out)),
                _ => e.children().for_each(|c| exec_params(c, out)),
            }
        }
        let mut params = Vec::new();
        keys.iter().for_each(|k| exec_params(k, &mut params));
        for p in params {
            if cat
                .default_opclass(p.typ(), HASH_AM_OID)
                .ok()
                .flatten()
                .is_some()
            {
                if !keys.contains(&p) {
                    keys.push(p);
                }
                binary = true;
            }
        }
        let calls = clamp_row_est(o.est.rows);
        // a child join's keys are its top parents' columns
        // (get_memoize_path: paraminfo_get_equal_hashops of outerrel->top_parent)
        let parent_keys: Vec<Expr> = match self.kid {
            Some(kd) => keys.iter().map(|k| kd.to_parent(k)).collect(),
            None => keys.clone(),
        };
        // (estimate_num_groups: PlaceHolderVars by their expressions,
        // PVC_RECURSE_PLACEHOLDERS)
        let parent_keys: Vec<Expr> = (parent_keys.into_iter())
            .map(|mut k| {
                expand_phvs(&mut k, self.placeholders);
                k
            })
            .collect();
        let refs: Vec<&Expr> = parent_keys.iter().collect();
        let (nd, default) = self.est.num_groups(&refs, calls, LVL);
        let ndistinct = if default { calls } else { nd };
        let est = Est {
            startup: ip.est.startup + self.est.cp.cpu_tuple_cost,
            total: ip.est.total + self.est.cp.cpu_tuple_cost,
            ..ip.est
        };
        let key_width = keys.iter().map(|k| cost::expr_width(cat, k)).sum();
        let (entries, hit_ratio) = self
            .est
            .cp
            .memoize_estimates(est, calls, ndistinct, key_width);
        Some(Path {
            par_unsafe: false,
            disabled: ip.disabled,
            est,
            shape: Rc::new(Shape::Memo(
                ip.shape.clone(),
                Rc::new(Memo {
                    keys,
                    binary,
                    calls,
                    ndistinct,
                    entries,
                    hit_ratio,
                    mem_limit: self.est.cp.hash_mem() as u64,
                }),
            )),
            pathkeys: ip.pathkeys.clone(),
        })
    }

    /// The cheapest parameterized index scan of `r` given `req`'s rows
    /// (`get_baserel_parampathinfo`: the join clauses movable into it,
    /// one per equivalence class; `get_loop_count`).
    fn param_path(&self, r: usize, req: Relids, quals: &[usize]) -> Option<Rc<ParamPath>> {
        let key = (r, req);
        if let Some(p) = self.ppaths.borrow().get(&key) {
            return p.clone();
        }
        let req = &key.1;
        let rset = Relids::from([r]);
        let jr: Relids = req | &rset;
        let mut clauses: Vec<usize> = (quals.iter().copied())
            .filter(|c| {
                let v = phv_varnos(&self.clauses[*c], self.phvs);
                !self.ec.of.contains_key(c) && v.contains(&r) && v.is_subset(&jr)
            })
            .collect();
        for k in 0..self.ec.keys.len() {
            let c = self.ec.join_clause(
                &self.hashop,
                self.members,
                k,
                |v| self.member_rels(v).is_subset(req),
                |v| *self.member_rels(v) == rset,
            );
            if let Some(c) = c {
                clauses.push(c);
            }
        }
        let mut params = Vec::new();
        let ppi: Vec<Expr> = (clauses.iter())
            .map(|&c| {
                let e = self.scan_phvs(&self.clauses[c], req);
                self.parameterize(&e, req, &mut params)
            })
            .collect();
        // generate_implied_equalities_for_column: each member of `r` with
        // the first member of `req`
        let mut ec_clauses: Vec<(Expr, usize)> = Vec::new();
        // (each one's clause, for its orientation)
        let mut ec_ids: Vec<usize> = Vec::new();
        for (k, keys) in self.ec.keys.iter().enumerate() {
            let Some(&x) = keys.iter().find(|&&x| self.member_rels(x).is_subset(req)) else {
                continue;
            };
            for &m in keys.iter().filter(|&&m| *self.member_rels(m) == rset) {
                if let Some(&c) = self.ec.pair.get(&(k, x, m)) {
                    let e = self.parameterize(&self.clauses[c], req, &mut params);
                    ec_clauses.push((e, k));
                    ec_ids.push(c);
                }
            }
        }
        for (i, &c) in clauses.iter().enumerate() {
            if let Some(&k) = self.ec.of.get(&c) {
                if let Some(j) = ec_clauses.iter().position(|(e, _)| *e == ppi[i]) {
                    ec_clauses.remove(j);
                    ec_ids.remove(j);
                }
                ec_clauses.insert(0, (ppi[i].clone(), k));
                ec_ids.insert(0, c);
            }
        }
        let loop_count = (req.iter())
            .map(|x| {
                // a child join's inner paths are parameterized by the
                // outer partition's top parent (reparameterize_path_by_child
                // runs at createplan): its rows
                let top = self.kid.map_or(*x, |kd| kd.to_parent_rel(*x));
                let top = if self.plans.contains_key(&top) {
                    top
                } else {
                    *x
                };
                let rows = self.est.est(self.plan_of(top, 0), LVL).rows;
                // (adjust_rowcount_for_semijoins: a child relation is in
                // no semi join's syn_lefthand)
                (self.semi_unique.borrow().iter())
                    .filter(|(rhs, _)| self.kid.is_none() && rhs.contains(x) && !rhs.contains(&r))
                    .fold(rows, |n, u| n.min(u.1))
            })
            .fold(f64::INFINITY, f64::min);
        // a member's (or a child join's partition's) class-made join
        // clause is built outer member first (generate_join_implied_equalities
        // makes it anew for child members)
        let orient = |e: &Expr, k: usize| match e {
            Expr::Op(op)
                if op.args.len() == 2
                    && varnos(&op.args[1]).is_empty()
                    && !varnos(&op.args[0]).is_empty() =>
            {
                let ec = &self.ec.ecs[k];
                let (l, rr) = (op.args[1].clone(), op.args[0].clone());
                match equivclass::eq_op(self.est.cat, &ec.families, l.typ(), rr.typ()) {
                    Some(o) => equivclass::make_eq(self.est.cat, o, ec.coll, l, rr),
                    None => e.clone(),
                }
            }
            _ => e.clone(),
        };
        // a plain table's: built by whichever of the two tables' paths
        // came first (set_base_rel_pathlists goes by range table index):
        // its index paths, the member matching an index column first
        // (generate_implied_equalities_for_column), else its
        // parameterized paths, the outer member first
        // (get_baserel_parampathinfo)
        let flip = |e: &Expr| match e {
            Expr::Op(op) if op.args.len() == 2 && varnos(&op.args[0]).is_empty() => {
                commute(self.est.cat, e)
            }
            _ => e.clone(),
        };
        let indexed = |rel: usize, c: usize, k: usize| {
            let (Some(sr), Expr::Op(op)) = (self.scanrels.get(&rel), &self.clauses[c]) else {
                return false;
            };
            let rels = Relids::from([rel]);
            op.args.iter().any(|a| {
                varnos(a) == rels
                    && matches!(cost::strip(a), Expr::Var(v)
                        // (ctid: a TID scan's, ec_member_matches_ctid)
                        if v.varnullingrels.is_empty() && (v.varattno == -1 || v.varattno > 0
                        && indexed_col(self.est.cat, sr.relid, v.varattno, &self.ec.ecs[k].families)))
            })
        };
        let plain = |c: usize, e: &Expr, k: usize| -> Expr {
            let others: Vec<usize> = varnos(&self.clauses[c])
                .into_iter()
                .filter(|&x| x != r)
                .collect();
            let [x] = others[..] else { return e.clone() };
            let (lo, hi) = (r.min(x), r.max(x));
            let lo_first = if let Some(f) = self.fdw_first(lo, k, hi) {
                f
            } else if indexed(lo, c, k) {
                true
            } else if lo == r
                || (self.scanrels.contains_key(&lo)
                    && self.param_path(lo, Relids::from([hi]), quals).is_some())
            {
                false
            } else if let Some(f) = self.fdw_first(hi, k, lo) {
                !f
            } else {
                !indexed(hi, c, k)
            };
            if (lo == r) == lo_first {
                flip(&orient(e, k))
            } else {
                orient(e, k)
            }
        };
        let (ppi, ec_clauses): (Vec<Expr>, Vec<(Expr, usize)>) =
            match self.inh_rels.contains_key(&r) || self.kid.is_some() {
                true => (
                    (clauses.iter().zip(&ppi))
                        .map(|(c, e)| match self.ec.of.get(c) {
                            Some(&k) => orient(e, k),
                            None => e.clone(),
                        })
                        .collect(),
                    (ec_clauses.iter())
                        .map(|(e, k)| (orient(e, *k), *k))
                        .collect(),
                ),
                false => (
                    (clauses.iter().zip(&ppi))
                        .map(|(&c, e)| match self.ec.of.get(&c) {
                            Some(&k) => plain(c, e, k),
                            None => e.clone(),
                        })
                        .collect(),
                    (ec_clauses.iter().zip(&ec_ids))
                        .map(|((e, k), &c)| (plain(c, e, *k), *k))
                        .collect(),
                ),
            };
        let found = match self.inh_rels.get(&r) {
            // (a LATERAL parent's members' seq scans are parameterized too)
            Some(ir) => {
                let lat = self.lateral.get(&r).is_some_and(|l| req.is_subset(l));
                let classes: Vec<Option<usize>> =
                    clauses.iter().map(|c| self.ec.of.get(c).copied()).collect();
                let ppi = (&ppi[..], &classes[..]);
                self.append_param_path(r, ir, ppi, &ec_clauses, loop_count, (req, lat))
            }
            // a LATERAL table's seq scan is parameterized too (by its
            // references alone: create_seqscan_path's required_outer), the
            // join clauses its filters
            None if self.lateral.get(&r).is_some_and(|l| req.is_subset(l)) => {
                super::indxpath::child_param_path(
                    self.est.cat,
                    self.env,
                    &self.scanrels[&r],
                    &ppi,
                    &ec_clauses,
                    loop_count,
                )
                .ok()
                .map(|(plan, cost, disabled, _)| ((self.virt)(r, plan), cost, disabled))
            }
            // a foreign table's: its wrapper's (postgresGetForeignPaths)
            None if crate::fdw::param_paths(self.est.cat, self.scanrels[&r].relid) => self
                .fdw_param_path(&self.scanrels[&r], self.plan_of(r, 0), req, &ppi)
                .map(|(plan, c)| ((self.virt)(r, plan), c, 0)),
            None => super::indxpath::param_path(
                self.est.cat,
                self.env,
                &self.scanrels[&r],
                &ppi,
                &ec_clauses,
                loop_count,
            )
            .ok()
            .flatten()
            .map(|(plan, disabled)| {
                let c = match &plan {
                    Plan::IndexScan { cost, .. }
                    | Plan::BitmapHeapScan { cost, .. }
                    | Plan::TidScan { cost, .. } => *cost,
                    _ => ScanCost::default(),
                };
                // (a scan computing PlaceHolderVars: their projection)
                ((self.virt)(r, plan), [c.startup, c.total, c.rows], disabled)
            }),
        };
        // (not `self.est.est`: that memoizes by address)
        let width = self.est.est(self.plan_of(r, 0), LVL).width;
        let pp = found.map(|(plan, [startup, total, rows], disabled)| {
            Rc::new(ParamPath {
                est: Est {
                    startup,
                    total,
                    rows,
                    width,
                },
                plan,
                disabled,
                params,
                clauses,
            })
        });
        self.ppaths.borrow_mut().insert(key, pp.clone());
        pp
    }

    /// Whether foreign table `t`'s wrapper made the join clause of class
    /// `k` to relation `x` with `t`'s member first (`None`: `t` makes no
    /// parameterized paths). postgresGetForeignPaths makes the clauses of
    /// the first class with a member of `t` (and other relations') that
    /// way (generate_implied_equalities_for_column), then its
    /// parameterized paths by those relations make their other classes'
    /// clauses outer member first (get_baserel_parampathinfo); and so on
    /// class by class. ponytail: assumes every such clause can go remote
    /// (stock skips the paths of clauses that can't).
    fn fdw_first(&self, t: usize, k: usize, x: usize) -> Option<bool> {
        let sr = self.scanrels.get(&t)?;
        if !crate::fdw::param_paths(self.est.cat, sr.relid) {
            return None;
        }
        Some(self.fdw_first_of(t, k, x))
    }

    /// [`Self::fdw_first`] of relation `t` (an appendrel member: its
    /// parent's classes).
    fn fdw_first_of(&self, t: usize, k: usize, x: usize) -> bool {
        fdw_made_first(&self.ec.ecs, t, k, x)
    }

    /// Whether member `sr` of appendrel `r` made the join clause of class `k`
    /// whose own side is `side` (to outer relations `req`) itself:
    /// its index leads with that column, or its wrapper makes
    /// parameterized paths and made it first ([`Self::fdw_first`]); and
    /// no outer relation made it before (an index of its own).
    fn member_first(
        &self,
        (r, sr): (usize, &ScanRel),
        side: &Expr,
        k: usize,
        req: &Relids,
    ) -> bool {
        let cat = self.est.cat;
        let Expr::Var(v) = cost::strip(side) else {
            return false;
        };
        if v.varno != sr.rti || v.varlevelsup != 0 || !v.varnullingrels.is_empty() {
            return false;
        }
        let [x] = req.iter().copied().collect::<Vec<_>>()[..] else {
            return false;
        };
        let outer_made = self.scanrels.get(&x).is_some_and(|xr| {
            (self.ec.keys[k].iter()).any(|&m| {
                *self.member_rels(m) == Relids::from([x])
                    && matches!(cost::strip(&self.members.0[m].expr), Expr::Var(ov)
                        if ov.varattno > 0
                        && indexed_col(cat, xr.relid, ov.varattno, &self.ec.ecs[k].families))
            }) || self.fdw_first(x, k, r) == Some(true)
        });
        if outer_made {
            return false;
        }
        match crate::fdw::param_paths(cat, sr.relid) {
            true => self.fdw_first_of(r, k, x),
            false => {
                v.varattno > 0 && indexed_col(cat, sr.relid, v.varattno, &self.ec.ecs[k].families)
            }
        }
    }

    /// A foreign table's parameterized scan: its wrapper's path enforcing
    /// join clauses `ppi` (outer Vars as Params) for outer relations
    /// `req`, if it makes one (`GetForeignPaths` with the
    /// `ParamPathInfo`), planned with the scan's quals then `ppi`
    /// (create_scan_plan, `order_qual_clauses`).
    fn fdw_param_path(
        &self,
        sr: &ScanRel,
        plain: &Plan,
        req: &Relids,
        ppi: &[Expr],
    ) -> Option<(Plan, [f64; 3])> {
        let cat = self.est.cat;
        let scan = match plain {
            Plan::Project { child, .. } => &**child,
            p => p,
        };
        let Plan::SeqScan {
            cols, fdw: Some(f), ..
        } = scan
        else {
            return None;
        };
        let routine = crate::fdw::routine_by_relid(cat, sr.relid).ok()?;
        let rel = crate::fdw::ForeignRel {
            cat,
            relid: sr.relid,
            rti: sr.rti,
            cols: &f.attrs,
            width: self.est.est(plain, LVL).width,
            lock: f.lock,
            user: f.user,
        };
        let quals = super::order_qual_clauses(
            cat,
            sr.quals.iter().chain(ppi).cloned().collect(),
            sr.security,
            sr.qual_level,
        );
        let planner = crate::fdw::api::HostPlanner::of(self.est, LVL);
        let req: Vec<usize> = req.iter().copied().collect();
        let (scan, local, (startup, total, rows)) =
            routine.param_scan(&rel, (&sr.quals, ppi, quals), &req, &planner)?;
        let plan = Plan::SeqScan {
            parallel: 0,
            scanrelid: sr.rti,
            relid: sr.relid,
            cols: cols.clone(),
            qual_only: 0,
            qual: local,
            sample: None,
            fdw: Some(Box::new(scan)),
        };
        Some((plan, [startup, total, rows]))
    }

    /// A parameterized Append of inheritance parent `r` (`ppi`, `ecs` and
    /// `loop_count` as for [`super::indxpath::param_path`], over the
    /// parent's columns): each member's cheapest scan with the join
    /// clauses (`get_cheapest_parameterized_child_path`), when some member
    /// has a parameterized path (add_paths_to_append_rel's
    /// `all_child_outers`); costed as `cost_append`. With run-time
    /// pruning the join clauses prune too (create_append_plan's
    /// `prmquals`). ponytail: one partitioning level of Append (members
    /// that are Appends themselves aren't flattened here).
    fn append_param_path(
        &self,
        r: usize,
        ir: &InhRel<'a>,
        (ppi, classes): (&[Expr], &[Option<usize>]),
        ecs: &[(Expr, usize)],
        loop_count: f64,
        (req, lateral): (&Relids, bool),
    ) -> Option<(Plan, [f64; 3], u32)> {
        // the plain Append, or the Parallel Append under a Gather when that
        // is cheaper (add_path dropped the plain one; its members are in
        // cost order, so only Result-free ones line up with `ir.members`)
        let Plan::Append {
            children,
            apprelid,
            cols,
            prune,
            merge,
            ordered: false,
            parallel,
            ..
        } = (self.plans[&r].iter().map(|p| match &p.0 {
            Plan::Gather { child, .. } => &**child,
            p => p,
        }))
        .find(|p| matches!(p, Plan::Append { ordered: false, .. }))?
        else {
            return None;
        };
        if *apprelid != r
            || !merge.is_empty()
            || children.len() != ir.members.len()
            || *parallel > 0 && children.iter().any(|c| matches!(c, Plan::Result { .. }))
        {
            return None;
        }
        let mut out = Vec::new();
        let (mut startup, mut total, mut rows, mut disabled) = (0.0, 0.0, 0.0, 0);
        let mut any_param = false;
        for (i, (child, (ic, sr))) in children.iter().zip(&ir.members).enumerate() {
            // (a member computing PlaceHolderVars: not rebuilt here)
            if matches!(child, Plan::Project { .. }) {
                return None;
            }
            let tr = |e: &Expr| {
                let mut e = e.clone();
                super::inherit::translate(&mut e, r, ic);
                e
            };
            // (a class-made clause a member made itself, with its index or
            // its wrapper's parameterized paths
            // (generate_implied_equalities_for_column): its member first;
            // else as the parent's, the outer member first)
            let own = |e: Expr, k: Option<usize>| match (e, k, sr) {
                (Expr::Op(op), Some(k), Some(sr))
                    if op.args.len() == 2 && self.member_first((r, sr), &op.args[1], k, req) =>
                {
                    commute(self.est.cat, &Expr::Op(op))
                }
                (e, ..) => e,
            };
            let cppi: Vec<Expr> = (ppi.iter().zip(classes))
                .map(|(e, k)| own(tr(e), *k))
                .collect();
            let cecs: Vec<(Expr, usize)> = ecs
                .iter()
                .map(|(e, k)| (own(tr(e), Some(*k)), *k))
                .collect();
            // a RESULT member: its Result, the join clauses gating it
            // (create_resultscan_path / cost_resultscan with the
            // ParamPathInfo; create_resultscan_plan's resconstantqual)
            let Some(sr) = sr else {
                let Plan::Result {
                    tlist,
                    qual,
                    child: None,
                } = child
                else {
                    return None;
                };
                let mut qual = qual.clone();
                qual.extend(cppi);
                let qc = self.est.qual_cost(qual.iter());
                let c = [
                    qc.startup,
                    qc.startup + self.est.cp.cpu_tuple_cost + qc.per_tuple,
                    1.0,
                ];
                if i == 0 {
                    startup = c[0];
                }
                total += c[1];
                rows += c[2];
                any_param = true;
                out.push(Plan::Result {
                    tlist: tlist.clone(),
                    qual,
                    child: None,
                });
                continue;
            };
            // (a foreign member: its wrapper's parameterized path, else none:
            // reparameterize_path has no foreign scans)
            let (plan, c, d, own) = match crate::fdw::param_paths(self.est.cat, sr.relid) {
                true => {
                    let (plan, c) = self.fdw_param_path(sr, child, req, &cppi)?;
                    (plan, c, 0, true)
                }
                false => super::indxpath::child_param_path(
                    self.est.cat,
                    self.env,
                    sr,
                    &cppi,
                    &cecs,
                    loop_count,
                )
                .ok()?,
            };
            any_param |= own;
            // (a UNION ALL member's projection: the child rel's reltarget
            // cost, in cost_index's pathtarget charge)
            let mut c = c;
            if let Plan::Result { tlist, .. } = child {
                let tc = self.est.qual_cost(tlist.iter());
                c[0] += tc.startup;
                c[1] += tc.startup + tc.per_tuple * c[2];
            }
            if i == 0 {
                startup = c[0];
            }
            total += c[1];
            rows += c[2];
            disabled += d;
            out.push(match child {
                Plan::Result {
                    tlist,
                    qual,
                    child: Some(_),
                } => Plan::Result {
                    tlist: tlist.clone(),
                    qual: qual.clone(),
                    child: Some(Box::new(plan)),
                },
                _ => plan,
            });
        }
        if !any_param && !lateral {
            return None;
        }
        total += self.est.cp.cpu_tuple_cost * 0.5 * rows;
        let mut prune = prune.clone();
        if ir.pruning && ir.members.len() > 1 {
            let quals: Vec<Expr> = ir.quals.iter().chain(ppi).cloned().collect();
            let rt = super::partprune::prune(
                self.est.cat,
                ir.relid,
                r,
                &quals,
                super::partprune::Target::Check,
                &mut |_| unreachable!("checking evaluates nothing"),
                None,
            )
            .ok()?;
            if (rt.mutable || rt.exec_param) && !rt.contradictory {
                prune = vec![AppendPrune {
                    relid: ir.relid,
                    rti: r,
                    quals,
                    parts: ir.members.iter().map(|(c, _)| c.relid).collect(),
                    initial: rt.mutable,
                    exec: rt.exec_param,
                }];
            }
        }
        let plan = Plan::Append {
            children: out,
            apprelid: r,
            relid: ir.relid,
            cols: cols.clone(),
            prune,
            merge: Vec::new(),
            exprs: Vec::new(),
            ordered: false,
            parallel: 0,
            aware: None,
        };
        Some((plan, [startup, total, rows], disabled))
    }

    /// `replace_nestloop_params`: `e` with the Vars of `req` as the
    /// nested loop's parameters (one per Var).
    /// `v` is a join PlaceHolderVar computed within `req`: a parameter
    /// (replace_nestloop_param_placeholdervar).
    fn phv_param(&self, v: &Var, req: &Relids) -> bool {
        (self.phvs.iter()).any(|p| (p.0, p.1) == (v.varno, v.varattno) && p.3.is_subset(req))
    }

    /// A join clause moved into a scan parameterized by `req`: its join
    /// PlaceHolderVars not computed within `req` are their expressions
    /// (setrefs.c fix_scan_expr).
    fn scan_phvs(&self, e: &Expr, req: &Relids) -> Expr {
        let mut e = e.clone();
        crate::nodes::read::map_vars(&mut e, 0, &mut |v, depth| {
            if v.varlevelsup != 0 || depth != 0 {
                return None;
            }
            if let Some(p) = (self.placeholders.iter()).find(|p| {
                p.eval_at.is_empty()
                    && !req.contains(&p.rti)
                    && (p.rti, p.attno) == (v.varno, v.varattno)
            }) {
                // (and the scan's own ones under them)
                return Some(self.scan_phvs(&p.expr, req));
            }
            let p = (self.phvs.iter()).find(|p| (p.0, p.1) == (v.varno, v.varattno))?;
            (!p.3.is_subset(req)).then(|| self.scan_phvs(&p.2, req))
        });
        e
    }

    fn parameterize(&self, e: &Expr, req: &Relids, params: &mut Vec<(usize, Expr)>) -> Expr {
        let mut e = e.clone();
        crate::nodes::read::map_vars(&mut e, 0, &mut |v, depth| {
            if v.varlevelsup != 0
                || depth != 0
                || !req.contains(&v.varno) && !self.phv_param(v, req)
            {
                return None;
            }
            let mut pv = self.pvars.borrow_mut();
            let id = match pv.iter().find(|(x, _)| x == v) {
                Some(&(_, id)) => id,
                None => {
                    let id = self.next_param.get();
                    self.next_param.set(id + 1);
                    pv.push((v.clone(), id));
                    id
                }
            };
            if !params.iter().any(|(i, _)| *i == id) {
                params.push((id, Expr::Var(v.clone())));
            }
            Some(Expr::Param(Param {
                paramkind: ParamKind::Exec,
                paramid: id,
                paramtype: v.vartype,
                paramtypmod: v.vartypmod,
                paramcollid: v.varcollid,
                location: Loc(-1),
            }))
        });
        e
    }

    /// The width of the table scans' reltarget columns of `rels` that
    /// nothing above their join needs.
    fn unneeded_width(&self, rels: &Relids) -> i32 {
        let Some(rt) = self.est.reltarget_cur else {
            return 0;
        };
        let key = rels
            .iter()
            .try_fold(0u64, |m, &r| (r < 64).then(|| m | 1 << r));
        if let Some(w) = key.and_then(|k| self.unneeded.borrow().get(&k).copied()) {
            return w;
        }
        let mut w = 0;
        for &r in rels {
            let (Some(atts), Some(relid)) = (rt.get(&r), self.est.rel_relid(LVL, r)) else {
                continue;
            };
            for &a in atts {
                if !needed_above(self.attr_needed, self.scan_only, self.kid, &(r, a), rels) {
                    w += self.est.cols_width(LVL, r, relid, &[a]);
                }
            }
        }
        if let Some(k) = key {
            self.unneeded.borrow_mut().insert(k, w);
        }
        w
    }

    /// A join path's estimate `est` (its inputs' widths summed) with the
    /// width of its relation's target: build_joinrel_tlist keeps only the
    /// columns needed above the join (`set_joinrel_size_estimates`' width).
    // matches src/backend/optimizer/util/relnode.c build_joinrel_tlist
    pub(super) fn join_width(&self, est: Est, s: &JoinSides) -> Est {
        let dropped = self.unneeded_width(s.jrels)
            - self.unneeded_width(s.orels)
            - self.unneeded_width(s.irels);
        Est {
            width: (est.width - dropped).max(0),
            ..est
        }
    }

    /// [`Self::join_path`] into `list` ([`add_path`]), unless [`precheck`]
    /// shows `add_path` would reject it: then it isn't built.
    #[allow(clippy::too_many_arguments)]
    fn add_join(
        &self,
        list: &mut Vec<Path>,
        s: &JoinSides,
        method: Method,
        o: &Path,
        i: &Path,
        conds: Vec<(usize, bool)>,
        est: Est,
        disabled: u32,
        pathkeys: &[Pk],
    ) {
        // (join_path's disabled count and parallel safety)
        let all_off = o.disabled + i.disabled + disabled + self.advice_off(s, &method, o, i);
        let par_unsafe = o.par_unsafe || i.par_unsafe || !s.safe;
        // a nested loop's initial_cost_nestloop and precheck (merge and hash
        // joins do theirs before final costing)
        let cp = self.est.cp;
        let semi = s.factors.is_some();
        let init = match &method {
            Method::Nest | Method::NestParam { .. } => {
                Some(cp.nestloop_initial(o.est, i.est, self.rescan(i), semi))
            }
            Method::NestMat => {
                let m = cp.material(i.est);
                Some(cp.nestloop_initial(o.est, m, cp.rescan_of(Rescan::Materialized, m), semi))
            }
            _ => None,
        };
        if init.is_some_and(|c| !self.pre(list, s, all_off, c, pathkeys)) {
            return;
        }
        if !precheck(
            list,
            all_off,
            est,
            pathkeys,
            par_unsafe,
            self.limit.is_some(),
        ) {
            return;
        }
        let p = self.join_path(s, method, o, i, conds, est, disabled, pathkeys.to_vec());
        self.add_path(list, p);
    }

    #[allow(clippy::too_many_arguments)]
    fn join_path(
        &self,
        s: &JoinSides,
        method: Method,
        o: &Path,
        i: &Path,
        conds: Vec<(usize, bool)>,
        est: Est,
        disabled: u32,
        pathkeys: Vec<Pk>,
    ) -> Path {
        let used: Vec<usize> = conds.iter().map(|h| h.0).collect();
        let disabled = disabled + self.advice_off(s, &method, o, i);
        let est = self.join_width(est, s);
        let width = est.width;
        Path {
            par_unsafe: o.par_unsafe || i.par_unsafe || !s.safe,
            disabled: o.disabled + i.disabled + disabled,
            est,
            pathkeys,
            shape: Rc::new(Shape::Join {
                method,
                jointype: s.jointype,
                outer: o.shape.clone(),
                inner: i.shape.clone(),
                conds,
                joinqual: (s.quals.iter().copied())
                    .filter(|q| !used.contains(q))
                    .collect(),
                qual: s.filter.to_vec(),
                unique: if s.unique { s.factors } else { None },
                // (clauses moved into a LATERAL join read the nested loop's
                // parameters: make_join_rel)
                req: match self.req(s.jrels) {
                    need if need.is_empty() => need,
                    need => (s.quals.iter().chain(s.filter))
                        .flat_map(|&c| self.req_rels(c))
                        .filter(|r| need.contains(r))
                        .collect(),
                },
                size: Some((s.rel_rows, width)),
            }),
        }
    }

    /// The Gather bits the planner hooks clear from the join relation of
    /// `relids` and its partitionwise outcome (1: only partitionwise, -1:
    /// no Append, 0: either; `joinrel_setup_hook`'s `pgs_mask`).
    fn rel_advice(&self, relids: &Relids) -> (u64, i8) {
        let Some(level) = self.jadv else {
            return (0, 0);
        };
        let relids: Vec<usize> = relids.iter().copied().collect();
        let m = crate::modules::join_rel_mask(&self.env.planner_hooks, level, &relids);
        let pw = if m & pgs::JOIN_ANY == 0 {
            1
        } else if m & (pgs::APPEND | pgs::MERGE_APPEND) == 0 {
            -1
        } else {
            0
        };
        (
            !m & (pgs::GATHER | pgs::GATHER_MERGE | pgs::CONSIDER_NONPARTIAL),
            pw,
        )
    }

    /// 1 if the planner hooks disable a path joining `s` with `method`
    /// (the join relation's and `join_path_setup_hook`'s pgs_mask: a
    /// partitionwise join forced, a non-partial path where the relation
    /// must be gathered, a join strategy cleared).
    fn advice_off(&self, s: &JoinSides, method: &Method, o: &Path, i: &Path) -> u32 {
        if self.jadv.is_none() {
            return 0;
        }
        let (gdeny, pw) = self.rel_advice(s.jrels);
        // (PARTITIONWISE: only the partitionwise join's Append)
        if pw > 0 || self.workers(&o.shape) == 0 && gdeny & pgs::CONSIDER_NONPARTIAL != 0 {
            return 1;
        }
        let bit = match method {
            Method::Nest | Method::NestParam { .. } if matches!(&*i.shape, Shape::Memo(..)) => {
                pgs::NESTLOOP_MEMOIZE
            }
            Method::Nest | Method::NestParam { .. } => pgs::NESTLOOP_PLAIN,
            Method::NestMat => pgs::NESTLOOP_MATERIALIZE,
            Method::Hash { .. } => pgs::HASHJOIN,
            Method::Merge { mat: true, .. } => pgs::MERGEJOIN_MATERIALIZE,
            Method::Merge { .. } => pgs::MERGEJOIN_PLAIN,
        };
        !self.adv_allows(s, bit) as u32
    }

    /// The join strategy `bit` is left in the pgs_mask the planner hooks
    /// set for joins of `s` (`join_path_setup_hook`): stock doesn't make
    /// paths of a cleared one (a plain nested loop always, disabled).
    fn adv_allows(&self, s: &JoinSides, bit: u64) -> bool {
        let Some(level) = self.jadv else {
            return true;
        };
        let v = |r: &Relids| r.iter().copied().collect::<Vec<_>>();
        let hooks = &self.env.planner_hooks;
        crate::modules::join_path_mask(hooks, level, &v(s.orels), &v(s.irels), s.jointype) & bit
            != 0
    }

    /// `try_mergejoin_path`.
    #[allow(clippy::too_many_arguments)]
    fn try_mergejoin(
        &self,
        list: &mut Vec<Path>,
        s: &JoinSides,
        o: &Path,
        i: &Path,
        pathkeys: Vec<Pk>,
        mcs: Vec<(usize, bool)>,
        outer_sort: Option<Vec<Pk>>,
        inner_sort: Option<Vec<Pk>>,
    ) {
        let cp = self.est.cp;
        let outer_sort = outer_sort.filter(|k| !contained_in(k, &o.pathkeys));
        let inner_sort = inner_sort.filter(|k| !contained_in(k, &i.pathkeys));
        let mut disabled = 0;
        // initial_cost_mergejoin: an incremental sort of the outer side
        // when it has presorted keys (never of the inner one: no
        // mark/restore)
        let outer_presorted = match &outer_sort {
            Some(k) if self.en.incremental_sort => (k.iter().zip(&o.pathkeys))
                .take_while(|(a, b)| a == b)
                .count(),
            _ => 0,
        };
        let oe = match &outer_sort {
            Some(k) if outer_presorted > 0 => {
                // (each class's first member: cost_incremental_sort)
                let owned: Vec<Expr> = (k[..outer_presorted].iter())
                    .map(|pk| self.first_member(pk))
                    .collect();
                let exprs: Vec<&Expr> = owned.iter().collect();
                let rows = o.est.rows.max(2.0);
                let (groups, _) = self.est.num_groups(&exprs, rows, LVL);
                cp.incremental_sort(o.est, Some(groups), None)
            }
            Some(_) => {
                disabled += !self.en.sort as u32;
                cp.sort(o.est, None)
            }
            None => o.est,
        };
        let ie = match &inner_sort {
            Some(_) => {
                disabled += !self.en.sort as u32;
                cp.sort(i.est, None)
            }
            None => i.est,
        };
        let mc: Vec<&'a Expr> = mcs.iter().map(|m| &self.clauses[m.0]).collect();
        let others: Vec<&'a Expr> = (s.quals.iter())
            .filter(|q| !mcs.iter().any(|m| m.0 == **q))
            .map(|&q| &self.clauses[q])
            .chain(self.exprs(s.filter))
            .collect();
        // skip_mark_restore: stopping at the first match, all quals merge
        // clauses
        let skip_mark = s.factors.is_some() && others.is_empty();
        let no_rescan = skip_mark || s.jointype == JoinType::UniqueOuter;
        // cached_scansel of the first clause by the first outer pathkey
        let scansel = {
            let okeys = outer_sort.as_deref().unwrap_or(&o.pathkeys);
            let strategy = okeys.first().map_or((0, false, false), |pk| {
                (pk.opfamily, pk.reverse, pk.nulls_first)
            });
            let first = mcs.first();
            let key = (first.map_or(NO_CLAUSE, |m| m.0), strategy);
            // (cached by clause and order like stock's RestrictInfo
            // scansel_cache; the side and join type only pick from it)
            let cached = self.scansel_cache.borrow().get(&key).copied();
            let (ls, le, rs, re) = cached.unwrap_or_else(|| {
                let clause = first.map(|m| &self.clauses[m.0]);
                let v = (self.est).merge_scansel(clause, true, strategy, JoinType::Inner, LVL);
                self.scansel_cache.borrow_mut().insert(key, v);
                v
            });
            // matches Estimator::merge_scansel's orientation
            let mut sel = match first.is_none_or(|m| m.1) {
                true => (ls, le, rs, re),
                false => (rs, re, ls, le),
            };
            match s.jointype {
                JoinType::Full => sel = (0.0, 1.0, 0.0, 1.0),
                JoinType::Left | JoinType::Anti => (sel.0, sel.1) = (0.0, 1.0),
                JoinType::Right | JoinType::RightAnti => (sel.2, sel.3) = (0.0, 1.0),
                _ => {}
            }
            sel
        };
        // initial_cost_mergejoin and the precheck (the merge join's own
        // disabled bits are final_cost_mergejoin's)
        let init = cp.mergejoin_initial(oe, ie, scansel);
        if !self.pre(list, s, o.disabled + i.disabled + disabled, init, &pathkeys) {
            return;
        }
        let sel = self.clause_sels(mcs.iter().map(|m| m.0));
        let (bare, matest, mat_cheaper) = self
            .est
            .mergejoin_est(oe, ie, &mc, &others, s.rows, no_rescan, scansel, sel);
        // final_cost_mergejoin's choices (PGS_MERGEJOIN_PLAIN/_MATERIALIZE)
        let plain_ok = self.en.mergejoin && self.adv_allows(s, pgs::MERGEJOIN_PLAIN);
        let mat_ok =
            self.en.mergejoin && self.en.material && self.adv_allows(s, pgs::MERGEJOIN_MATERIALIZE);
        // (cheaper or needed; a presorted inner side that can't restore;
        // an inner sort that would spill)
        let mat = !skip_mark
            && ((mat_ok && (mat_cheaper || !plain_ok))
                || (inner_sort.is_none() && !self.supports_mark(i))
                || (mat_ok
                    && inner_sort.is_some()
                    && cost::relation_byte_size(i.est.rows, i.est.width) > cp.work_mem * 1024.0));
        // (the advice's own bit is advice_off's)
        disabled += if mat {
            !(self.en.mergejoin && self.en.material)
        } else {
            !self.en.mergejoin
        } as u32;
        // create_mergejoin_plan: each clause's sort order
        let okeys = outer_sort.as_deref().unwrap_or(&o.pathkeys);
        let strategies = mcs
            .iter()
            .map(|&(c, left)| {
                let (_, ov, _) = self.sides(c, left);
                okeys
                    .iter()
                    .find(|pk| pk.vars.contains(&ov))
                    .map_or((0, false, false), |pk| {
                        (pk.opfamily, pk.reverse, pk.nulls_first)
                    })
            })
            .collect();
        let commuted = mcs.iter().map(|&(c, left)| (c, !left)).collect();
        let method = Method::Merge {
            outer_sort,
            outer_presorted,
            inner_sort,
            mat,
            strategies,
        };
        let est = if mat { matest } else { bare };
        self.add_join(list, s, method, o, i, commuted, est, disabled, &pathkeys);
    }

    /// `sort_inner_and_outer` of outer path `o` and inner path `i` (the
    /// cheapest ones; for a partial join the cheapest partial outer and
    /// parallel-safe inner, `try_partial_mergejoin_path`).
    fn sort_inner_and_outer(
        &self,
        list: &mut Vec<Path>,
        s: &JoinSides,
        mcs: &[(usize, bool)],
        (o, i): (&Path, &Path),
    ) {
        if mcs.is_empty() {
            return;
        }
        let all = self.outer_pathkeys_for_merge(s, mcs);
        for (k, front) in all.iter().enumerate() {
            let mut outerkeys = all.clone();
            if k > 0 {
                outerkeys.remove(k);
                outerkeys.insert(0, front.clone());
            }
            let cur = self.mergeclauses_for(&outerkeys, mcs);
            let innerkeys = self.inner_pathkeys(s, &cur, &outerkeys);
            let pathkeys = self.join_pathkeys(s, &outerkeys);
            self.try_mergejoin(
                list,
                s,
                o,
                i,
                pathkeys,
                cur,
                Some(outerkeys),
                Some(innerkeys),
            );
        }
    }

    /// `generate_mergejoin_paths` for outer path `o`.
    fn generate_mergejoin_paths(
        &self,
        list: &mut Vec<Path>,
        s: &JoinSides,
        mcs: &[(usize, bool)],
        o: &Path,
        useall: bool,
        pathkeys: &[Pk],
    ) {
        let mergeclauses = self.mergeclauses_for(&o.pathkeys, mcs);
        if mergeclauses.is_empty() && s.jointype != JoinType::Full {
            return;
        }
        if useall && mergeclauses.len() != mcs.len() {
            return;
        }
        let ci = cheapest(s.inner);
        let innersortkeys = self.inner_pathkeys(s, &mergeclauses, &o.pathkeys);
        self.try_mergejoin(
            list,
            s,
            o,
            &ci,
            pathkeys.to_vec(),
            mergeclauses.clone(),
            None,
            Some(innersortkeys.clone()),
        );
        let (mut total_inner, mut startup_inner) = if contained_in(&innersortkeys, &ci.pathkeys) {
            (Some(ci.clone()), Some(ci.clone()))
        } else {
            (None, None)
        };
        let n = innersortkeys.len();
        let same =
            |a: &Path, b: &Option<Path>| b.as_ref().is_some_and(|b| Rc::ptr_eq(&a.shape, &b.shape));
        for cnt in (1..=n).rev() {
            let trial = &innersortkeys[..cnt];
            let clauses = || {
                if cnt < n {
                    self.trim_mergeclauses(&mergeclauses, trial)
                } else {
                    mergeclauses.clone()
                }
            };
            if let Some(ip) = cheapest_for_pathkeys(s.inner, trial, false)
                && total_inner
                    .as_ref()
                    .is_none_or(|t| cheaper(ip, t, false) == std::cmp::Ordering::Less)
            {
                self.try_mergejoin(list, s, o, ip, pathkeys.to_vec(), clauses(), None, None);
                total_inner = Some(ip.clone());
            }
            if let Some(ip) = cheapest_for_pathkeys(s.inner, trial, true)
                && startup_inner
                    .as_ref()
                    .is_none_or(|t| cheaper(ip, t, true) == std::cmp::Ordering::Less)
            {
                if !same(ip, &total_inner) {
                    self.try_mergejoin(list, s, o, ip, pathkeys.to_vec(), clauses(), None, None);
                }
                startup_inner = Some(ip.clone());
            }
            if useall {
                break;
            }
        }
    }

    /// The paths of one join direction (`add_paths_to_joinrel`).
    fn add_paths(&self, list: &mut Vec<Path>, s: &JoinSides) {
        let cp = self.est.cp;
        // LATERAL: an inner side reading the outer one is a plain nested
        // loop's inner side, rescanned per outer row with the parameters
        if !self.req(s.orels).is_disjoint(s.irels) {
            return;
        }
        if !self.req(s.irels).is_disjoint(s.orels) {
            if matches!(s.jointype, JoinType::Right | JoinType::Full) {
                return;
            }
            let (ci, rest) = self.push_into_lateral_join(s, cheapest(s.inner));
            let s = &JoinSides { quals: &rest, ..*s };
            let qc = self
                .est
                .qual_cost(self.exprs(s.quals).into_iter().chain(self.exprs(s.filter)));
            let pps = match s.jointype {
                JoinType::Inner
                | JoinType::Left
                | JoinType::UniqueOuter
                | JoinType::Semi
                | JoinType::Anti => self.param_paths(s),
                _ => Vec::new(),
            };
            let (keys, plan_keys) = self.lateral_keys(s);
            // (a LATERAL table's paths are parameterized by its references
            // with the join clauses movable into it: no plain one then)
            let lat = self.req(s.irels);
            let plain = !pps.iter().any(|(_, req, _)| *req == lat);
            // (a table's plain path stands for that parameterized one: its
            // Memoize would have the movable join clauses' keys too)
            let table = self.kid.is_some()
                || (s.irels.iter())
                    .all(|r| self.scanrels.contains_key(r) || self.inh_rels.contains_key(r));
            let movable = table
                && (s.quals.iter()).any(|&c| {
                    let v = varnos(&self.clauses[c]);
                    !v.is_disjoint(s.irels)
                        && v.iter().all(|x| s.irels.contains(x) || lat.contains(x))
                });
            for o in s.outer {
                let e = cp.nestloop_ex(
                    o.est,
                    ci.est,
                    self.rescan(&ci),
                    s.rows,
                    qc,
                    s.factors,
                    false,
                );
                let pathkeys = self.join_pathkeys(s, &o.pathkeys);
                let off = !self.en.nestloop as u32;
                if plain {
                    self.add_join(list, s, Method::Nest, o, &ci, Vec::new(), e, off, &pathkeys);
                }
                // (a unique inner side needs a parameterized path with
                // every join clause)
                if plain
                    && !movable
                    && (!s.unique || s.quals.is_empty() && s.filter.is_empty())
                    && let Some(mut mp) = self.memoize_path(s, o, &ci, keys.clone(), true)
                {
                    if let Shape::Memo(c, m) = &*mp.shape {
                        // (with the outer query level's Params memoize_path added)
                        let m = Memo {
                            keys: (plan_keys.iter())
                                .chain(&m.keys[plan_keys.len()..])
                                .cloned()
                                .collect(),
                            ..(**m).clone()
                        };
                        mp.shape = Rc::new(Shape::Memo(c.clone(), Rc::new(m)));
                    }
                    let e = cp.nestloop_ex(
                        o.est,
                        mp.est,
                        self.rescan(&mp),
                        s.rows,
                        qc,
                        s.factors,
                        false,
                    );
                    self.add_join(list, s, Method::Nest, o, &mp, Vec::new(), e, off, &pathkeys);
                }
                // (and its parameterized paths: a LATERAL relation's paths
                // are all parameterized, by its references at least)
                if !s.grouped_inner {
                    self.nest_params(list, s, o, &pps, &pathkeys, (&keys, &plan_keys));
                }
            }
            return;
        }
        // (no merge join or nested loop does RIGHT SEMI)
        let (mcs, merge_allowed) = if s.jointype == JoinType::RightSemi {
            (Vec::new(), false)
        } else if (self.en.mergejoin
            && (self.adv_allows(s, pgs::MERGEJOIN_PLAIN)
                || self.adv_allows(s, pgs::MERGEJOIN_MATERIALIZE)))
            || s.jointype == JoinType::Full
        {
            self.merge_clauses(s)
        } else {
            (Vec::new(), true)
        };
        let ci = cheapest(s.inner);
        if merge_allowed {
            let (o, i) = (cheapest(s.outer), cheapest(s.inner));
            self.sort_inner_and_outer(list, s, &mcs, (&o, &i));
            // match_unsorted_outer (no nested loop can do RIGHT or FULL)
            let nest_ok = !matches!(
                s.jointype,
                JoinType::Right | JoinType::Full | JoinType::RightAnti | JoinType::RightSemi
            );
            let all: Vec<&'a Expr> = self
                .exprs(s.quals)
                .into_iter()
                .chain(self.exprs(s.filter))
                .collect();
            let qc = self.est.qual_cost(all.iter().copied());
            let matpath = (nest_ok
                && self.en.nestloop
                && self.en.material
                && self.adv_allows(s, pgs::NESTLOOP_MATERIALIZE)
                && !self.materializes(&ci))
            .then(|| cp.material(ci.est));
            let pps = if !s.grouped_inner
                && matches!(
                    s.jointype,
                    JoinType::Inner
                        | JoinType::Left
                        | JoinType::UniqueOuter
                        | JoinType::Semi
                        | JoinType::Anti
                ) {
                self.param_paths(s)
            } else {
                Vec::new()
            };
            for o in s.outer {
                let pathkeys = self.join_pathkeys(s, &o.pathkeys);
                if nest_ok {
                    let e = cp.nestloop_ex(
                        o.est,
                        ci.est,
                        self.rescan(&ci),
                        s.rows,
                        qc,
                        s.factors,
                        false,
                    );
                    self.add_join(
                        list,
                        s,
                        Method::Nest,
                        o,
                        &ci,
                        Vec::new(),
                        e,
                        !self.en.nestloop as u32,
                        &pathkeys,
                    );
                    if let Some(m) = matpath {
                        let e = cp.nestloop_ex(
                            o.est,
                            m,
                            cp.rescan_of(Rescan::Materialized, m),
                            s.rows,
                            qc,
                            s.factors,
                            false,
                        );
                        self.add_join(
                            list,
                            s,
                            Method::NestMat,
                            o,
                            &ci,
                            Vec::new(),
                            e,
                            0,
                            &pathkeys,
                        );
                    }
                    // (a LATERAL inner side's references as cache keys too)
                    let lat = match self.req(s.irels).is_empty() {
                        true => Default::default(),
                        false => self.lateral_keys(s),
                    };
                    self.nest_params(list, s, o, &pps, &pathkeys, (&lat.0, &lat.1));
                }
                let useall = !nest_ok;
                self.generate_mergejoin_paths(list, s, &mcs, o, useall, &pathkeys);
            }
        }
        // hash_inner_and_outer
        if (self.en.hashjoin && self.adv_allows(s, pgs::HASHJOIN)) || s.jointype == JoinType::Full {
            let Some(h) = self.hash_parts(s) else {
                return;
            };
            let (so, to) = (cheapest_of(s.outer, true), cheapest_of(s.outer, false));
            let outers = if so == to { vec![so] } else { vec![so, to] };
            for k in outers {
                self.hash_path(list, s, &h, &s.outer[k], &ci, false);
            }
        }
    }

    /// A LATERAL inner side's Memoize cache keys: `innerrel->lateral_vars`
    /// (get_memoize_path: none for a join relation), and the same with
    /// the ones the outer side doesn't have as the parameters an upper
    /// nested loop sets.
    fn lateral_keys(&self, s: &JoinSides) -> (Vec<Expr>, Vec<Expr>) {
        let mut keys: Vec<Expr> = Vec::new();
        let mut plan_keys: Vec<Expr> = Vec::new();
        if let [r] = s.irels.iter().collect::<Vec<_>>().as_slice() {
            let params = self.lparams.get(r).map(Vec::as_slice).unwrap_or_default();
            // (a table's lateral PlaceHolderVars: extract_lateral_vars_from_PHVs;
            // an expression the outer side can't compute: its parameters)
            let mut cands: Vec<(Option<usize>, &Expr)> = Vec::new();
            match self.lkeys.get(r) {
                Some(k) => {
                    for e in k {
                        let id = params.iter().find(|p| p.1 == *e).map(|p| p.0);
                        if id.is_some() || phv_varnos(e, self.phvs).is_subset(s.orels) {
                            cands.push((id, e));
                        } else {
                            let vars = e.vars();
                            cands.extend(
                                (params.iter())
                                    .filter(|p| matches!(&p.1, Expr::Var(v) if vars.contains(&v)))
                                    .map(|p| (Some(p.0), &p.1)),
                            );
                        }
                    }
                }
                None => cands.extend(params.iter().map(|p| (Some(p.0), &p.1))),
            }
            for (id, e) in cands {
                if !keys.contains(e) {
                    keys.push(e.clone());
                    plan_keys.push(match (id, phv_varnos(e, self.phvs).is_subset(s.orels)) {
                        (Some(id), false) => Expr::Param(Param {
                            paramkind: ParamKind::Exec,
                            paramid: id,
                            paramtype: e.typ(),
                            paramtypmod: e.typmod(),
                            paramcollid: e.collation(),
                            location: Loc(-1),
                        }),
                        _ => e.clone(),
                    });
                }
            }
        }
        (keys, plan_keys)
    }

    /// Nested loops of outer path `o` over the parameterized inner paths
    /// `pps` (and Memoizes over them, with `lat_keys` as more cache keys).
    fn nest_params(
        &self,
        list: &mut Vec<Path>,
        s: &JoinSides,
        o: &Path,
        pps: &[(usize, Relids, Rc<ParamPath>)],
        pathkeys: &[Pk],
        (lat_keys, lat_plan): (&[Expr], &[Expr]),
    ) {
        let cp = self.est.cp;
        for (r, _, pp) in pps {
            let ip = Path {
                par_unsafe: false,
                disabled: pp.disabled,
                est: pp.est,
                shape: Rc::new(Shape::Param(*r, pp.clone())),
                pathkeys: Vec::new(),
            };
            // create_nestloop_path: the clauses the scan
            // enforces leave the join (by rinfo_serial: one
            // class-made clause per member pair)
            let rest: Vec<usize> = (s.quals.iter().copied())
                .filter(|c| !pp.clauses.contains(c))
                .collect();
            let s2 = JoinSides { quals: &rest, ..*s };
            let qc = self
                .est
                .qual_cost(self.exprs(&rest).into_iter().chain(self.exprs(s.filter)));
            // has_indexed_join_quals
            let indexed = rest.is_empty()
                && s.filter.is_empty()
                && super::indxpath::is_simple_index_scan(&pp.plan);
            let e = cp.nestloop_ex(
                o.est,
                ip.est,
                self.rescan(&ip),
                s.rows,
                qc,
                s.factors,
                indexed,
            );
            self.add_join(
                list,
                &s2,
                Method::NestParam { rows: s.rows },
                o,
                &ip,
                Vec::new(),
                e,
                !self.en.nestloop as u32,
                pathkeys,
            );
            // get_memoize_path: with a unique inner side, every
            // qual of the join must be the scan's
            let blocked = (!rest.is_empty() || !s.filter.is_empty()) && s.unique;
            let ck = match pp.clauses.is_empty() {
                true => Some((Vec::new(), false)),
                false => self.clause_keys(&pp.clauses, s),
            };
            // (memoize_add_cache_key: lateral keys are compared bytewise)
            let Some((mut keys, binary)) = ck.filter(|_| !blocked) else {
                continue;
            };
            let n = keys.len();
            let lat: Vec<usize> = (0..lat_keys.len())
                .filter(|&i| !keys.contains(&lat_keys[i]))
                .collect();
            keys.extend(lat.iter().map(|&i| lat_keys[i].clone()));
            if let Some(mut mp) = self.memoize_path(s, o, &ip, keys, binary || !lat_keys.is_empty())
            {
                // (the lateral keys the outer side lacks: the parameters)
                if let Shape::Memo(c, m) = &*mp.shape
                    && !lat.is_empty()
                {
                    let mut m = (**m).clone();
                    for (k, &i) in lat.iter().enumerate() {
                        m.keys[n + k] = lat_plan[i].clone();
                    }
                    mp.shape = Rc::new(Shape::Memo(c.clone(), Rc::new(m)));
                }
                let e = cp.nestloop_ex(
                    o.est,
                    mp.est,
                    self.rescan(&mp),
                    s.rows,
                    qc,
                    s.factors,
                    false,
                );
                self.add_join(
                    list,
                    &s2,
                    Method::NestParam { rows: s.rows },
                    o,
                    &mp,
                    Vec::new(),
                    e,
                    !self.en.nestloop as u32,
                    pathkeys,
                );
            }
        }
    }

    /// A hash join's clauses (each with whether to commute it), their
    /// inner keys, the join's other quals and `SemiCost`.
    fn hash_parts(&self, s: &JoinSides) -> Option<HashParts<'a>> {
        let hash = self.hash_clauses(s.quals, s.orels, s.irels);
        if hash.is_empty() {
            return None;
        }
        let keys: Vec<&'a Expr> = hash
            .iter()
            .map(|&(c, swap)| match &self.clauses[c] {
                Expr::Op(op) => &op.args[if swap { 0 } else { 1 }],
                e => e,
            })
            .collect();
        let others: Vec<&'a Expr> = (s.quals.iter())
            .filter(|q| !hash.iter().any(|h| h.0 == **q))
            .map(|&q| &self.clauses[q])
            .chain(self.exprs(s.filter))
            .collect();
        let sc = cost::SemiCost {
            factors: s.factors,
            anti: s.jointype == JoinType::Anti,
            unique_inner_rel: matches!(
                s.jointype,
                JoinType::UniqueInner | JoinType::UniqueInnerPartial
            ),
            parallel: None,
        };
        Some((hash, keys, others, sc))
    }

    /// A hash join path of `o` and `i` (`parallel`: a Parallel Hash Join
    /// of partial sides) into `list`; with a partial outer side, a partial
    /// path.
    fn hash_path(
        &self,
        list: &mut Vec<Path>,
        s: &JoinSides,
        h: &HashParts<'a>,
        o: &Path,
        i: &Path,
        parallel: bool,
    ) {
        let (hash, keys, others, sc) = h;
        let hc: Vec<&'a Expr> = hash.iter().map(|h| &self.clauses[h.0]).collect();
        let cp = self.est.cp;
        let ow = self.workers(&o.shape);
        let mut sc = *sc;
        let mut size = (i.est.rows, i.est.width, 0);
        if parallel {
            let iw = self.workers(&i.shape);
            size = (i.est.rows * cp.parallel_divisor(iw), i.est.width, ow);
            sc.parallel = Some((size.0, ow));
        }
        let rows = self.partial_rows(s.rows, ow);
        // initial_cost_hashjoin and the precheck
        let (startup, run, _, nbatch) = cp.hashjoin_initial(o.est, i.est, hash.len(), sc.parallel);
        let method = Method::Hash {
            batches: nbatch,
            parallel,
            size,
        };
        let disabled = !self.en.hashjoin as u32;
        let off = o.disabled + i.disabled + disabled + self.advice_off(s, &method, o, i);
        if !self.pre(list, s, off, (startup, startup + run), &[]) {
            return;
        }
        let sel = self.clause_sels(hash.iter().map(|h| h.0));
        let bucket = |k: usize, nb: f64| self.bucket_stats(hash[k], keys[k], nb);
        let (e, batches) = (self.est).hashjoin_est(
            o.est,
            i.est,
            &hc,
            others,
            keys,
            rows,
            sc,
            sel,
            LVL,
            Some(&bucket),
        );
        debug_assert_eq!(batches, nbatch);
        self.add_join(list, s, method, o, i, hash.clone(), e, disabled, &[]);
    }

    /// [`Solver::bucket_cache`]: hash clause `h`'s inner key `key`'s
    /// bucket stats (first computed with `nbuckets`).
    fn bucket_stats(&self, h: (usize, bool), key: &Expr, nbuckets: f64) -> (f64, f64) {
        if let Some(v) = self.bucket_cache.borrow().get(&h) {
            return *v;
        }
        let v = self.est.bucketsize(key, nbuckets, LVL);
        self.bucket_cache.borrow_mut().insert(h, v);
        v
    }

    /// A join's rows per worker of a partial path with `workers`.
    fn partial_rows(&self, rows: f64, workers: u32) -> f64 {
        if workers == 0 {
            rows
        } else {
            clamp_row_est(rows / self.est.cp.parallel_divisor(workers))
        }
    }

    /// A path's `parallel_workers` (a partial path's).
    fn workers(&self, s: &Shape) -> u32 {
        match s {
            Shape::Rel(r, k) => crate::explain::partial_workers(self.plan_of(*r, *k)),
            Shape::Join { outer, .. } => self.workers(outer),
            Shape::PartialAgg { child, .. }
            | Shape::Gate(child, _)
            | Shape::Unique { child, .. } => self.workers(child),
            _ => 0,
        }
    }

    /// A path's `parallel_safe`.
    fn safe(&self, s: &Shape) -> bool {
        let cat = self.est.cat;
        match s {
            Shape::Rel(r, k) => self.cached_safe((*r, *k), || {
                super::parallel::plan_safe(cat, self.plan_of(*r, *k))
            }),
            // (the nested loop's parameters are the worker's own)
            Shape::Param(r, _) => self.rel_safe(*r),
            Shape::Memo(c, m) => self.safe(c) && super::parallel::safe(cat, &m.keys),
            Shape::Join {
                outer,
                inner,
                conds,
                joinqual,
                qual,
                ..
            } => {
                self.safe(outer)
                    && self.safe(inner)
                    && (conds.iter().map(|c| c.0).chain(joinqual.iter().copied()))
                        .chain(qual.iter().copied())
                        .all(|c| self.clause_safe(c))
            }
            Shape::Gather { .. } | Shape::Foreign(..) => false,
            Shape::Dummy(..) => true,
            Shape::PwAppend(..) => false,
            Shape::Unique { child, .. } => self.safe(child),
            Shape::Gate(child, qs) => self.safe(child) && qs.iter().all(|&c| self.clause_safe(c)),
            Shape::PartialAgg { child, aggs, .. } => {
                self.safe(child)
                    && (aggs.iter())
                        .all(|a| super::parallel::safe(cat, [&Expr::Aggref(Box::new(a.clone()))]))
            }
        }
    }

    /// A base relation's `consider_parallel`.
    fn rel_safe(&self, r: usize) -> bool {
        self.cached_safe((r, usize::MAX), || {
            (self.plans.get(&r).into_iter().flatten())
                .any(|p| super::parallel::plan_safe(self.est.cat, &p.0))
        })
    }

    /// [`Solver::safe_cache`].
    fn cached_safe(&self, key: (usize, usize), f: impl FnOnce() -> bool) -> bool {
        if let Some(&v) = self.safe_cache.borrow().get(&key) {
            return v;
        }
        let v = f();
        self.safe_cache.borrow_mut().insert(key, v);
        v
    }

    /// Clause `c`'s parallel safety ([`Solver::clause_safe`]).
    fn clause_safe(&self, c: usize) -> bool {
        if let Some(&v) = self.clause_safe.borrow().get(&c) {
            return v;
        }
        let v = super::parallel::safe(self.est.cat, [&self.clauses[c]]);
        self.clause_safe.borrow_mut().insert(c, v);
        v
    }

    /// The partial paths of a join (`consider_parallel_nestloop`,
    /// `consider_parallel_mergejoin`, `hash_inner_and_outer`'s partial
    /// hash joins; the join relation is parallel safe).
    fn add_partial(
        &self,
        plist: &mut Vec<Path>,
        s: &JoinSides,
        opartial: &[Path],
        ipartial: &[Path],
        complete: &[Path],
    ) {
        let s = &JoinSides {
            complete: Some(complete),
            ..*s
        };
        let Some(co) = opartial.first() else {
            return;
        };
        // (partial paths can't be parameterized)
        if !self.req(s.jrels).is_empty() || self.gate_unsafe(s.jrels) {
            return;
        }
        let cp = self.est.cp;
        let ci = cheapest(s.inner);
        // (each inner path's parallel safety, worked out once)
        let safe_of: Vec<bool> = s.inner.iter().map(|p| self.safe(&p.shape)).collect();
        let mut by_total: Vec<usize> = (0..s.inner.len()).collect();
        by_total.sort_by(|&a, &b| cheaper(&s.inner[a], &s.inner[b], false));
        // get_cheapest_parallel_safe_total_inner
        let safe_inner = by_total.iter().find(|&&k| safe_of[k]).map(|&k| &s.inner[k]);
        let nest_ok = !matches!(
            s.jointype,
            JoinType::Right | JoinType::Full | JoinType::RightAnti | JoinType::RightSemi
        );
        if nest_ok {
            let qc = self
                .est
                .qual_cost(self.exprs(s.quals).into_iter().chain(self.exprs(s.filter)));
            let ci_safe = safe_of[cheapest_of(s.inner, false)];
            let matpath = (self.en.material
                && self.adv_allows(s, pgs::NESTLOOP_MATERIALIZE)
                && ci_safe
                && !self.materializes(&ci))
            .then(|| cp.material(ci.est));
            let pps = if s.irels.iter().all(|&r| self.rel_safe(r))
                && matches!(
                    s.jointype,
                    JoinType::Inner
                        | JoinType::Left
                        | JoinType::UniqueOuter
                        | JoinType::Semi
                        | JoinType::Anti
                ) {
                self.param_paths(s)
            } else {
                Vec::new()
            };
            for o in opartial {
                let ow = self.workers(&o.shape);
                let rows = self.partial_rows(s.rows, ow);
                let pathkeys = self.join_pathkeys(s, &o.pathkeys);
                let off = !self.en.nestloop as u32;
                if ci_safe {
                    let e =
                        cp.nestloop_ex(o.est, ci.est, self.rescan(&ci), rows, qc, s.factors, false);
                    self.add_join(
                        plist,
                        s,
                        Method::Nest,
                        o,
                        &ci,
                        Vec::new(),
                        e,
                        off,
                        &pathkeys,
                    );
                }
                for (r, _, pp) in &pps {
                    let ip = Path {
                        par_unsafe: false,
                        disabled: pp.disabled,
                        est: pp.est,
                        shape: Rc::new(Shape::Param(*r, pp.clone())),
                        pathkeys: Vec::new(),
                    };
                    let rest: Vec<usize> = (s.quals.iter().copied())
                        .filter(|c| !pp.clauses.contains(c))
                        .collect();
                    let s2 = JoinSides { quals: &rest, ..*s };
                    let qc = self
                        .est
                        .qual_cost(self.exprs(&rest).into_iter().chain(self.exprs(s.filter)));
                    let indexed = rest.is_empty()
                        && s.filter.is_empty()
                        && super::indxpath::is_simple_index_scan(&pp.plan);
                    let e = cp.nestloop_ex(
                        o.est,
                        ip.est,
                        self.rescan(&ip),
                        rows,
                        qc,
                        s.factors,
                        indexed,
                    );
                    self.add_join(
                        plist,
                        &s2,
                        // (the relation's rows: EXPLAIN divides them)
                        Method::NestParam { rows: s.rows },
                        o,
                        &ip,
                        Vec::new(),
                        e,
                        off,
                        &pathkeys,
                    );
                    // consider_parallel_nestloop: and a Memoize over it
                    // (get_memoize_path, as add_paths)
                    let blocked = (!rest.is_empty() || !s.filter.is_empty()) && s.unique;
                    if !blocked
                        && let Some((keys, binary)) = self.clause_keys(&pp.clauses, s)
                        && let Some(mp) = self.memoize_path(s, o, &ip, keys, binary)
                    {
                        let e = cp.nestloop_ex(
                            o.est,
                            mp.est,
                            self.rescan(&mp),
                            rows,
                            qc,
                            s.factors,
                            false,
                        );
                        self.add_join(
                            plist,
                            &s2,
                            Method::NestParam { rows: s.rows },
                            o,
                            &mp,
                            Vec::new(),
                            e,
                            off,
                            &pathkeys,
                        );
                    }
                }
                if let Some(m) = matpath {
                    let e = cp.nestloop_ex(
                        o.est,
                        m,
                        cp.rescan_of(Rescan::Materialized, m),
                        rows,
                        qc,
                        s.factors,
                        false,
                    );
                    self.add_join(
                        plist,
                        s,
                        Method::NestMat,
                        o,
                        &ci,
                        Vec::new(),
                        e,
                        0,
                        &pathkeys,
                    );
                }
            }
        }
        // consider_parallel_mergejoin: each partial outer path merged with
        // the parallel-safe inner paths
        let (mcs, merge_allowed) = if s.jointype == JoinType::RightSemi {
            (Vec::new(), false)
        } else if (self.en.mergejoin
            && (self.adv_allows(s, pgs::MERGEJOIN_PLAIN)
                || self.adv_allows(s, pgs::MERGEJOIN_MATERIALIZE)))
            || s.jointype == JoinType::Full
        {
            self.merge_clauses(s)
        } else {
            (Vec::new(), true)
        };
        if merge_allowed
            && !mcs.is_empty()
            && safe_inner.is_some()
            && !matches!(
                s.jointype,
                JoinType::Full | JoinType::Right | JoinType::RightAnti
            )
        {
            let safe: std::borrow::Cow<[Path]> = match safe_of.iter().all(|&x| x) {
                true => s.inner.into(),
                false => (s.inner.iter().zip(&safe_of))
                    .filter(|(_, x)| **x)
                    .map(|(p, _)| p.clone())
                    .collect(),
            };
            // sort_inner_and_outer's partial paths: the cheapest partial
            // outer and parallel-safe inner paths, both sorted
            if let Some(si) = safe_inner {
                let rows = self.partial_rows(s.rows, self.workers(&co.shape));
                let s2 = JoinSides { rows, ..*s };
                self.sort_inner_and_outer(plist, &s2, &mcs, (co, si));
            }
            for o in opartial {
                let rows = self.partial_rows(s.rows, self.workers(&o.shape));
                let s2 = JoinSides {
                    inner: &safe,
                    rows,
                    ..*s
                };
                let pathkeys = self.join_pathkeys(s, &o.pathkeys);
                self.generate_mergejoin_paths(plist, &s2, &mcs, o, false, &pathkeys);
            }
        }
        if ((self.en.hashjoin && self.adv_allows(s, pgs::HASHJOIN)) || s.jointype == JoinType::Full)
            && s.jointype != JoinType::RightSemi
            && let Some(h) = self.hash_parts(s)
        {
            if let Some(pi) = ipartial.first()
                && self.env.par.hash
            {
                self.hash_path(plist, s, &h, co, pi, true);
            }
            if !matches!(
                s.jointype,
                JoinType::Full | JoinType::Right | JoinType::RightAnti
            ) && let Some(si) = safe_inner
            {
                self.hash_path(plist, s, &h, co, si, false);
            }
        }
    }

    /// `generate_useful_gather_paths` of a join relation: a Gather over
    /// its cheapest partial path, with the relation's rows, Gather Merges
    /// over its sorted partial paths and over the cheapest one sorted on
    /// the query's pathkeys (the leading ones the relation can compute,
    /// parallel safe: `get_useful_pathkeys_for_relation`), and over the
    /// partial paths presorted on some of them, incrementally sorted.
    /// `override_rows`: each Gather's rows are its input's
    /// (`compute_gather_rows`), not the relation's.
    fn gather_paths(&self, rel: &mut JoinRel, override_rows: bool) {
        let Some(cheapest) = rel.partial.first().cloned() else {
            return;
        };
        let cp = self.est.cp;
        let rows = (!override_rows).then_some(rel.rows);
        let deny = self.rel_advice(&rel.relids).0;
        let gather = |p: &Path, merge: Option<(Vec<Pk>, Option<usize>)>| {
            let w = self.workers(&p.shape);
            let gm_off = (merge.is_some() && !self.en.gathermerge) as u64;
            let off = gm_off
                | deny
                    & match merge {
                        None => pgs::GATHER,
                        Some(_) => pgs::GATHER_MERGE,
                    };
            let (est, disabled, keys) = match &merge {
                None => (cp.gather(p.est, w, rows), p.disabled, Vec::new()),
                Some((k, None)) => (cp.gather_merge(p.est, w, rows), p.disabled, k.clone()),
                Some((k, Some(n))) => {
                    let sorted = match *n {
                        0 => cp.sort(p.est, None),
                        n => {
                            // (each class's first member: cost_incremental_sort)
                            let owned: Vec<Expr> =
                                k[..n].iter().map(|pk| self.first_member(pk)).collect();
                            let exprs: Vec<&Expr> = owned.iter().collect();
                            let (groups, _) = self.est.num_groups(&exprs, p.est.rows.max(2.0), LVL);
                            cp.incremental_sort(p.est, Some(groups), None)
                        }
                    };
                    // (create_ordered_paths' Gather Merge only for the final
                    // ORDER BY: a grouping's input is
                    // generate_useful_gather_paths', the relation's rows)
                    let rows = match self.unordered.is_empty() {
                        true => rows.map(|r| cp.sorted_gather_rows(p.est.rows, w, r)),
                        false => rows,
                    };
                    (
                        cp.gather_merge(sorted, w, rows),
                        p.disabled + (*n == 0 && !self.en.sort) as u32,
                        k.clone(),
                    )
                }
            };
            Path {
                par_unsafe: true,
                disabled: disabled + (off != 0) as u32,
                est,
                shape: Rc::new(Shape::Gather {
                    child: p.shape.clone(),
                    workers: w,
                    merge,
                    rows: Some(est.rows),
                }),
                pathkeys: keys,
            }
        };
        let mut new = vec![gather(&cheapest, None)];
        for p in rel.partial.iter().filter(|p| !p.pathkeys.is_empty()) {
            new.push(gather(p, Some((p.pathkeys.clone(), None))));
        }
        let ms = &self.members.0;
        let n = (self.qp.iter())
            .take_while(|pk| {
                pk.vars.iter().any(|&v| {
                    ms[v].relids.is_subset(&rel.relids)
                        && super::parallel::sortable_early(self.est.cat, &ms[v].expr)
                })
            })
            .count();
        let keys = &self.qp[..n];
        // matches allpaths.c generate_useful_gather_paths: the cheapest
        // partial path sorted, the presorted ones incrementally
        for (k, p) in rel.partial.iter().enumerate().filter(|_| !keys.is_empty()) {
            let pre = (keys.iter().zip(&p.pathkeys))
                .take_while(|(a, b)| same_ec(a, b))
                .count();
            let incremental = pre > 0 && self.en.incremental_sort;
            if pre == keys.len() || k > 0 && !incremental {
                continue;
            }
            new.push(gather(
                p,
                Some((keys.to_vec(), Some(if incremental { pre } else { 0 }))),
            ));
        }
        for g in new {
            self.add_path(&mut rel.paths, g);
        }
    }

    /// An item's paths and partial paths (a table's partial scans).
    fn item(&self, it: &Item) -> Result<(Vec<Path>, Vec<Path>, Relids)> {
        let mut rels = Relids::new();
        item_rels(it, &mut rels);
        let (paths, mut plist): (Vec<Path>, Vec<Path>) = match it {
            Item::Rel(r) => (
                (self.plans[r].iter().enumerate())
                    .map(|(k, (plan, keys, disabled))| {
                        let pks = keys
                            .iter()
                            .map_while(|pk| {
                                Some(Pk {
                                    vars: [self.members.find(&pk.expr)?].into(),
                                    opfamily: pk.opfamily,
                                    coll: pk.collation,
                                    reverse: pk.reverse,
                                    nulls_first: pk.nulls_first,
                                })
                            })
                            .collect();
                        Path {
                            par_unsafe: matches!(plan, Plan::Gather { .. }) || !self.rel_safe(*r),
                            disabled: *disabled,
                            est: self.est.est(plan, LVL),
                            shape: Rc::new(Shape::Rel(*r, k)),
                            // (a subquery scan keeps all its converted
                            // pathkeys: set_subquery_pathlist doesn't
                            // truncate_useless_pathkeys)
                            pathkeys: match plan {
                                Plan::SubqueryScan { .. } => pks,
                                _ => self.useful(&rels, pks),
                            },
                        }
                    })
                    .collect::<Vec<_>>(),
                Vec::new(),
            ),
            Item::Outer(o) => self.outer_join(o)?,
            Item::Semi(sj) => (self.solve(&sj.right)?, self.top_partial.take()),
            Item::Sub(sp) => (self.solve(sp)?, self.top_partial.take()),
        };
        // a foreign table's sorted paths went through add_path
        // (postgres_fdw.c add_paths_with_pathkeys_for_rel): one with a
        // useful order at no extra cost replaces the unsorted one
        let paths = match it {
            Item::Rel(r)
                if matches!(
                    self.plans[r].first(),
                    Some((Plan::SeqScan { fdw: Some(_), .. }, ..))
                ) =>
            {
                let mut list = Vec::new();
                for p in paths {
                    self.add_path(&mut list, p);
                }
                list
            }
            _ => paths,
        };
        let (partial, paths): (Vec<Path>, Vec<Path>) =
            paths.into_iter().partition(|p| self.workers(&p.shape) > 0);
        for p in partial {
            self.add_partial_path(&mut plist, p);
        }
        if self.gate_unsafe(&rels) {
            plist.clear();
        }
        Ok((paths, plist, rels))
    }

    /// A merge-joinable clause between these sides (stock's
    /// `select_mergejoin_clauses`, any operands).
    fn mergeable(&self, c: usize, a: &Relids, b: &Relids) -> bool {
        let Expr::Op(o) = &self.clauses[c] else {
            return false;
        };
        let (l, r) = (varnos(&o.args[0]), varnos(&o.args[1]));
        o.kind == OpKind::Op
            && o.args.len() == 2
            && self.est.cat.oper(o.opno).is_some_and(|op| op.oprcanmerge)
            && !l.is_empty()
            && !r.is_empty()
            && (l.is_subset(a) && r.is_subset(b) || l.is_subset(b) && r.is_subset(a))
    }

    /// The paths of an outer join item; its partitioning (if
    /// partitionwise) goes to `top_pw`.
    fn outer_join(&self, oj: &OuterJoin) -> Result<(Vec<Path>, Vec<Path>)> {
        let l = self.side(&oj.left)?;
        let lpw = self.top_pw.take();
        let lfdw = self.top_fdw.take();
        let r = self.side(&oj.right)?;
        let rpw = self.top_pw.take();
        let rfdw = self.top_fdw.take();
        let sides = ((lpw, l.2.clone()), (rpw, r.2.clone()));
        let width = |p: &[Path]| {
            if p.is_empty() {
                0
            } else {
                cheapest(p).est.width
            }
        };
        let widths = (width(&l.0), width(&r.0));
        let (mut list, plist) = self.outer_join_paths(oj, l, r)?;
        // GetForeignJoinPaths (a RIGHT join is a LEFT one the other way)
        let fdw = match (lfdw, rfdw) {
            (Some(lf), Some(rf)) if !list.is_empty() => {
                let (o, i, jt) = match oj.jointype {
                    JoinType::Right => (rf, lf, JoinType::Left),
                    jt => (lf, rf, jt),
                };
                let jrels = &sides.0.1 | &sides.1.1;
                let restrict = (oj.on.iter().map(|&c| (c, false)))
                    .chain(oj.filter.iter().map(|&c| (c, true)))
                    .collect();
                let rows = cheapest(&list).est.rows;
                let made = self.fdw_join_rel(
                    &list,
                    (&o, &i),
                    (&sides.0.1, &sides.1.1),
                    &jrels,
                    jt,
                    restrict,
                    (rows, widths.0 + widths.1),
                    // (this join relation isn't among `pairs`)
                    self.nrtable + self.pairs.borrow().len() + 1,
                );
                made.map(|(fr, paths)| {
                    for path in paths {
                        self.add_path(&mut list, path);
                    }
                    fr
                })
            }
            _ => None,
        };
        if self.pw.is_some() && !self.covers_scope(&(&sides.0.1 | &sides.1.1)) {
            let pw = self.outer_partitionwise(oj, sides, &mut list)?;
            *self.top_pw.borrow_mut() = pw;
        }
        *self.top_fdw.borrow_mut() = fdw;
        Ok((list, plist))
    }

    /// [`Self::outer_join`] of these sides (paths, partial paths, relations).
    #[allow(clippy::type_complexity)]
    fn outer_join_paths(
        &self,
        oj: &OuterJoin,
        (l, lp, lrels): (Vec<Path>, Vec<Path>, Relids),
        (r, rp, rrels): (Vec<Path>, Vec<Path>, Relids),
    ) -> Result<(Vec<Path>, Vec<Path>)> {
        // a RIGHT join is a LEFT join the other way around
        let ((a, ap, arels), (mut b, bp, brels), jt) = match oj.jointype {
            JoinType::Right => ((r, rp, rrels), (l, lp, lrels), JoinType::Left),
            jt => ((l, lp, lrels), (r, rp, rrels), jt),
        };
        // populate_joinrel_with_paths: an empty outer side, or both sides
        // of a FULL join, empty the join; a constant FALSE join clause
        // empties a LEFT join's nullable side
        let jrels: Relids = &arels | &brels;
        if jt == JoinType::Left {
            if self.is_dummy(&a) || self.const_false(&oj.filter) {
                return Ok((dummy_join(&a, &b, jt, &jrels), Vec::new()));
            }
            if self.const_false(&oj.on) && !self.is_dummy(&b) {
                b = self.dummy_rel(&b, &brels);
            }
        } else if self.is_dummy(&a) && self.is_dummy(&b) || self.const_false(&oj.filter) {
            return Ok((dummy_join(&a, &b, jt, &jrels), Vec::new()));
        }
        let (ca, cb) = (cheapest(&a), cheapest(&b));
        let rows = self.est.join_rows(
            jt,
            ca.est.rows,
            cb.est.rows,
            &self.exprs(&oj.on),
            &self.exprs(&oj.filter),
            &Default::default(),
            0.0,
            LVL,
        );
        let mut list = Vec::new();
        let mut plist = Vec::new();
        if jt == JoinType::Left {
            self.left_paths(
                (&mut list, &mut plist),
                (&a, &arels, &ap),
                (&b, &brels, &bp),
                &jrels,
                &oj.on,
                &oj.filter,
                rows,
                None,
            );
        } else {
            let safe = jrels.iter().all(|&r| self.rel_safe(r))
                && super::parallel::safe(
                    self.est.cat,
                    self.exprs(&oj.on).into_iter().chain(self.exprs(&oj.filter)),
                );
            for (outer, orels, inner, irels, op, ip) in [
                (&a, &arels, &b, &brels, &ap, &bp),
                (&b, &brels, &a, &arels, &bp, &ap),
            ] {
                let s = JoinSides {
                    jointype: jt,
                    outer,
                    orels,
                    inner,
                    irels,
                    jrels: &jrels,
                    quals: &oj.on,
                    filter: &oj.filter,
                    rows,
                    rel_rows: rows,
                    factors: None,
                    unique: false,
                    safe,
                    grouped_inner: false,
                    complete: None,
                };
                let s = self.with_unique(s, &brels, cb.est.rows);
                self.add_paths(&mut list, &s);
                if safe {
                    self.add_partial(&mut plist, &s, op, ip, &list);
                }
            }
        }
        if list.is_empty() {
            let merge = oj.on.iter().all(|&c| {
                matches!(self.clauses[c], Expr::Const(_)) || self.mergeable(c, &arels, &brels)
            });
            if !merge {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "FULL JOIN is only supported with merge-joinable or hash-joinable join conditions"
                ));
            }
            // ponytail: a FULL join stock merges on expressions (we sort
            // on columns only) runs as a nested loop.
            let qc = self
                .est
                .qual_cost(self.exprs(&oj.on).into_iter().chain(self.exprs(&oj.filter)));
            let e = self
                .est
                .cp
                .nestloop(ca.est, cb.est, self.rescan(&cb), rows, qc);
            list.push(Path {
                par_unsafe: true,
                disabled: ca.disabled + cb.disabled,
                est: e,
                pathkeys: Vec::new(),
                shape: Rc::new(Shape::Join {
                    method: Method::Nest,
                    jointype: jt,
                    outer: ca.shape.clone(),
                    inner: cb.shape.clone(),
                    conds: Vec::new(),
                    joinqual: oj.on.clone(),
                    qual: oj.filter.clone(),
                    unique: None,
                    req: Relids::new(),
                    size: Some((rows, e.width)),
                }),
            });
        }
        Ok((list, plist))
    }

    /// The paths of LEFT join `a` ⟕ `b` (and `b` RIGHT JOIN `a`).
    #[allow(clippy::too_many_arguments)]
    fn left_paths(
        &self,
        (list, plist): (&mut Vec<Path>, &mut Vec<Path>),
        (a, arels, ap): (&[Path], &Relids, &[Path]),
        (b, brels, bp): (&[Path], &Relids, &[Path]),
        jrels: &Relids,
        on: &[usize],
        filter: &[usize],
        rows: f64,
        mut param: Option<LeftParam>,
    ) {
        let cb = cheapest(b);
        let safe = jrels.iter().all(|&r| self.rel_safe(r))
            && super::parallel::safe(
                self.est.cat,
                self.exprs(on).into_iter().chain(self.exprs(filter)),
            );
        for (jointype, outer, orels, inner, irels) in [
            (JoinType::Left, a, arels, b, brels),
            (JoinType::Right, b, brels, a, arels),
        ] {
            let s = JoinSides {
                jointype,
                outer,
                orels,
                inner,
                irels,
                jrels,
                quals: on,
                filter,
                rows,
                rel_rows: rows,
                factors: None,
                unique: false,
                safe,
                grouped_inner: false,
                complete: None,
            };
            let s = self.with_unique(s, brels, cb.est.rows);
            self.add_paths(list, &s);
            if let Some((pr, app, bpp, src, sjs)) = &mut param {
                let (op, ip) = match jointype {
                    JoinType::Left => (*app, *bpp),
                    _ => (*bpp, *app),
                };
                self.param_join_paths(pr, list, &s, op, ip, src, sjs);
            }
            if safe {
                let (op, ip) = if jointype == JoinType::Left {
                    (ap, bp)
                } else {
                    (bp, ap)
                };
                self.add_partial(plist, &s, op, ip, list);
            }
        }
    }

    /// A sub-problem's paths, partial paths and relations.
    fn side(&self, p: &Problem) -> Result<(Vec<Path>, Vec<Path>, Relids)> {
        let mut rels = Relids::new();
        problem_rels(p, &mut rels);
        let paths = self.solve(p)?;
        Ok((paths, self.top_partial.take(), rels))
    }

    /// The cheapest of the final relation's paths in ORDER BY order
    /// (`create_ordered_paths` + `set_cheapest`), and how many ORDER BY
    /// keys it is sorted on already (all: no sort; some: an incremental
    /// sort); the final width is `width`.
    fn ordered(&self, paths: &[Path], width: i32) -> (Path, usize) {
        let ci = cheapest_of(paths, false);
        if self.query.is_empty() && self.limit.is_none() {
            return (paths[ci].clone(), 0);
        }
        // a LIMIT bounds the sort (`limit_tuples`)
        let limit_tuples = match self.limit {
            Some((off, Some(Some(n)))) if n >= 1.0 && !matches!(off, Some(None)) => {
                Some(n + off.flatten().unwrap_or(0.0))
            }
            _ => None,
        };
        let mut fl: Vec<Path> = Vec::new();
        let mut sorted: Vec<(*const Shape, usize)> = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            // pathkeys_count_contained_in
            let n = (self.query.iter().zip(&p.pathkeys))
                .take_while(|(q, k)| same_ec(k, q))
                .count();
            let is_sorted = n == self.query.len();
            // (the cheapest sorted, any with presorted keys incrementally)
            let incremental = n > 0 && self.en.incremental_sort;
            if !is_sorted && i != ci && !incremental {
                continue;
            }
            let mut cand = p.clone();
            if !is_sorted && incremental {
                // (each class's first member: cost_incremental_sort)
                let owned: Vec<Expr> = (self.query[..n].iter())
                    .map(|pk| self.first_member(pk))
                    .collect();
                let exprs: Vec<&Expr> = owned.iter().collect();
                let (groups, _) = self.est.num_groups(&exprs, p.est.rows.max(2.0), LVL);
                let input = Est { width, ..p.est };
                cand.est = self
                    .est
                    .cp
                    .incremental_sort(input, Some(groups), limit_tuples);
            } else if !is_sorted {
                cand.est = self.est.cp.sort(Est { width, ..p.est }, limit_tuples);
                cand.disabled += !self.en.sort as u32;
            }
            cand.pathkeys = self.query.clone();
            // the final relation's LIMIT paths (get_cheapest_fractional_path)
            if let Some((off, cnt)) = self.limit {
                cand.est = self.est.cp.limit(cand.est, off, cnt);
            }
            sorted.push((Rc::as_ptr(&p.shape), n));
            add_path(&mut fl, cand, self.limit.is_some());
        }
        let best = cheapest(&fl);
        let n = (sorted.iter())
            .find(|&&(s, _)| s == Rc::as_ptr(&best.shape))
            .map_or(0, |&(_, n)| n);
        // the chosen path itself, not its LIMIT
        let best = (paths.iter())
            .find(|p| Rc::ptr_eq(&p.shape, &best.shape))
            .cloned()
            .unwrap_or(best);
        (best, n)
    }

    /// The paths of a join problem's result (`standard_join_search`).
    fn solve(&self, p: &Problem) -> Result<Vec<Path>> {
        self.solve_in(p, false)
    }

    /// The paths of problem `p`; `top`: the query level's problem (it
    /// alone gets grouped relations, eager aggregation). At
    /// `geqo_threshold` items or more the search keeps [`BEAM`] join
    /// relations per level (stock's GEQO stand-in); if they lead nowhere,
    /// the exhaustive search.
    fn solve_in(&self, p: &Problem, top: bool) -> Result<Vec<Path>> {
        let geqo = self.en.geqo_threshold;
        if geqo > 0
            && p.items.len() >= geqo
            && let Ok(paths) = self.search(p, top, Some(BEAM))
        {
            return Ok(paths);
        }
        self.search(p, top, None)
    }

    /// [`Self::solve_in`]'s search (`standard_join_search`), keeping the
    /// `beam` cheapest join relations of each level.
    fn search(&self, p: &Problem, top: bool, beam: Option<usize>) -> Result<Vec<Path>> {
        let eager = self.eager.filter(|_| top);
        let mut grouped: HashMap<Mask, eager::Grouped> = HashMap::default();
        // (an outer join item's partitioning comes with its paths)
        // (a semi join's RHS may be parameterized by the relations outside
        // it: stock's RHS joins are in the same search)
        let outer = self.outer_prels.borrow().clone();
        let semi_on = self.semi_on.borrow().clone();
        let mut all = outer.clone();
        problem_rels(p, &mut all);
        let mut semi_param: Vec<Vec<PPath>> = Vec::new();
        let base: Vec<_> = (p.items.iter())
            .map(|it| {
                if let Item::Semi(sj) = it {
                    let mut own = Relids::new();
                    item_rels(it, &mut own);
                    *self.outer_prels.borrow_mut() = &all - &own;
                    *self.semi_on.borrow_mut() = semi_on.iter().chain(&sj.on).copied().collect();
                }
                let r = self.item(it);
                self.outer_prels.take();
                *self.semi_on.borrow_mut() = semi_on.clone();
                semi_param.push(self.top_param.take());
                Ok((r?, self.top_pw.take(), self.top_fdw.take()))
            })
            .collect::<Result<_>>()?;
        *self.outer_prels.borrow_mut() = outer.clone();
        // (after the items' own searches)
        *self.restricted.borrow_mut() = match self.consts_parallel_ok(p) {
            true => Relids::new(),
            false => &all - &outer,
        };
        let mut rels: Vec<JoinRel> = Vec::new();
        let mut by_mask: HashMap<Mask, usize> = HashMap::default();
        let mut levels: Vec<Vec<usize>> = vec![Vec::new(), Vec::new()];
        // (a semi join's RHS of more items joins in at its level, made
        // there as the level's relations with smaller relids are)
        let item_levels: Vec<usize> = p.items.iter().map(item_level).collect();
        let nlev: usize = item_levels.iter().sum();
        let mut pending: Vec<Vec<usize>> = vec![Vec::new(); nlev + 1];
        for (k, ((paths, partial, relids), opw, fdw)) in base.into_iter().enumerate() {
            by_mask.insert(1 << k, rels.len());
            match item_levels[k] {
                1 => levels[1].push(rels.len()),
                l => pending[l].push(rels.len()),
            }
            // (a semi join's RHS with partial paths is parallel safe, as
            // is one of parallel-safe tables too small for partial paths:
            // set_rel_consider_parallel, not their size)
            let safe = match &p.items[k] {
                Item::Rel(r) => self.rel_safe(*r),
                Item::Semi(sj) => {
                    !partial.is_empty()
                        || (sj.right.items.iter())
                            .all(|i| matches!(i, Item::Rel(r) if self.rel_safe(*r)))
                            && super::parallel::safe(self.est.cat, self.exprs(&sj.right.clauses))
                }
                _ => false,
            };
            let pw = match (&p.items[k], opw) {
                (Item::Outer(_), Some(mut pw)) => {
                    for c in pw.kids.iter_mut().flatten() {
                        c.mask = 1 << k;
                    }
                    Some(pw)
                }
                (Item::Outer(_), None) => None,
                // (a semi join's RHS of more than one table: its join's)
                (it, opw) => match (self.base_pw(it, 1 << k)?, it, opw) {
                    (None, Item::Semi(_) | Item::Sub(_), Some(mut pw)) => {
                        for c in pw.kids.iter_mut().flatten() {
                            c.mask = 1 << k;
                        }
                        Some(pw)
                    }
                    (pw, ..) => pw,
                },
            };
            let rows = cheapest(&paths).est.rows;
            let fdw = match &p.items[k] {
                Item::Rel(r) => self.base_fdw(*r, rows),
                _ => fdw,
            };
            rels.push(JoinRel {
                fdw,
                fdw_tried: true,
                mask: 1 << k,
                rows,
                relids,
                paths,
                partial,
                safe,
                pw,
                grouped: None,
                param: ParamRel::default(),
            });
        }
        for (k, pp) in semi_param.into_iter().enumerate() {
            if matches!(p.items[k], Item::Semi(_)) {
                rels[k].param.paths = pp;
            }
        }
        // adjust_rowcount_for_semijoins (get_loop_count of the tables'
        // parameterized paths, made next): a semi join's RHS counts as its
        // unique-ified rows, as one row if it can't be unique-ified (no
        // semi_rhs_exprs: estimate_num_groups of none)
        for (k, it) in p.items.iter().enumerate() {
            if let Item::Semi(sj) = it
                && sj.jointype == JoinType::Semi
                && self.unique_paths(&rels[k], sj).is_none()
            {
                (self.semi_unique.borrow_mut()).push((rels[k].relids.clone(), 1.0));
            }
        }
        // the base relations' parameterized paths
        let prels: Relids = (p.items.iter().zip(&rels))
            .filter(|(it, _)| !matches!(it, Item::Semi(_)))
            .flat_map(|(_, r)| r.relids.iter().copied())
            .chain(outer.iter().copied())
            .collect();
        *self.joininfo.borrow_mut() = self.kid.is_none().then(|| {
            (p.clauses.iter().map(|&c| (c, None)))
                .chain(
                    (p.ojs.iter().enumerate())
                        .flat_map(|(k, sj)| sj.on.iter().map(move |&c| (c, Some(k)))),
                )
                .collect()
        });
        if self.joininfo.borrow().is_some() {
            for (k, it) in p.items.iter().enumerate() {
                if let Item::Rel(r) = it
                    && (self.scanrels.contains_key(r) || self.inh_rels.contains_key(r))
                    && !self.is_dummy(&rels[k].paths)
                {
                    rels[k].param.paths = self.base_ppaths(*r, &prels, &p.ojs, &rels[k].paths);
                }
            }
            // (and the partitions' in their child joins' solvers)
            self.set_kid_params(&prels, &p.ojs);
            for (k, it) in p.items.iter().enumerate() {
                if let Item::Rel(_) = it {
                    self.set_kids_param(&mut rels[k]);
                }
            }
        }
        // the items each clause reads
        let item_mask = |r: &Relids| {
            (0..rels.len())
                .filter(|&k| !rels[k].relids.is_disjoint(r))
                .fold(0, |m, k| m | 1 << k)
        };
        let masks: Vec<(usize, Mask)> = p
            .clauses
            .iter()
            .map(|&c| (c, item_mask(&self.req_rels(c))))
            .collect();
        let ojs: Vec<SjMask> = (p.ojs.iter())
            .map(|sj| SjMask {
                min_l: item_mask(&sj.min_l),
                min_r: item_mask(&sj.min_r),
                lhs_strict: sj.lhs_strict,
            })
            .collect();
        // the semi and anti joins: item, join, items of min_lefthand; their
        // quals count as join clauses for choosing pairs to join
        let semis: Vec<(usize, &SemiJoin, Mask)> = (p.items.iter().enumerate())
            .filter_map(|(k, it)| match it {
                Item::Semi(sj) => Some((k, &**sj, item_mask(&sj.lhs))),
                _ => None,
            })
            .collect();
        // the grouped base relations (and their partitions')
        let mut kid_grouped = Vec::new();
        if let Some(st) = eager {
            for (k, it) in p.items.iter().enumerate() {
                if let Item::Rel(r) = it
                    && let Some(g) = self.grouped_base(
                        st,
                        *r,
                        (&rels[k].paths, &rels[k].partial),
                        &p.ojs,
                        &semis,
                    )
                {
                    grouped.insert(1 << k, g);
                    kid_grouped.push(k);
                }
            }
        }
        let mut pairing = masks.clone();
        for &(k, sj, lhs) in &semis {
            for &c in &sj.on {
                pairing.push((c, item_mask(&self.req_rels(c)) | 1 << k));
            }
            // one without join clauses (they all went to its LHS, none to
            // classes) still relates its min_lefthand and RHS:
            // has_join_restriction and have_join_order_restriction of its
            // SpecialJoinInfo (an RHS of more items is only joined bushy)
            // matches src/backend/optimizer/path/joinrels.c have_join_order_restriction
            if sj.uniq.is_empty() {
                pairing.push((NO_CLAUSE, lhs | 1 << k));
            }
        }
        // an outer join's ON conjuncts need its min_lefthand and
        // min_righthand (they go to its join only)
        for (sj, m) in p.ojs.iter().zip(&ojs) {
            if sj.pairs {
                pairing.push((NO_CLAUSE, m.min_l | m.min_r));
            }
        }
        // the equivalence classes join the items holding their members
        // (have_relevant_eclass_joinclause)
        for keys in &self.ec.keys {
            let m = (keys.iter()).fold(0, |m, &k| m | item_mask(self.member_rels(k)));
            pairing.push((NO_CLAUSE, m));
        }
        for rs in self.const_ecs {
            pairing.push((NO_CLAUSE, item_mask(rs)));
        }
        // (likewise one whose clauses relate neither: `x = ANY (SELECT
        // NULL ...)` folds to a constant)
        // matches src/backend/optimizer/path/joinrels.c have_join_order_restriction
        for &(k, _, lhs) in &semis {
            if !(pairing.iter()).any(|&(_, m)| m & 1 << k != 0 && m & lhs != 0) {
                pairing.push((NO_CLAUSE, lhs | 1 << k));
            }
        }
        // the items of each direct LATERAL reference: they may be joined
        // whatever else (have_join_order_restriction)
        let mut lat_pairs = Vec::new();
        for (&r, refs) in self.direct {
            for &x in refs {
                let m = item_mask(&Relids::from([r, x]));
                if m.count_ones() > 1 {
                    lat_pairs.push(m);
                }
            }
        }
        let n = rels.len();
        let item_rels: Vec<Relids> = rels.iter().map(|r| r.relids.clone()).collect();
        let items: Vec<&Relids> = item_rels.iter().collect();
        let mask_rels = |m: Mask| -> Relids {
            (0..n)
                .filter(|&k| m & 1 << k != 0)
                .flat_map(|k| item_rels[k].iter().copied())
                .collect()
        };
        // has_join_restriction's LATERAL test: a base relation reading or
        // read by another, a join still needing one (lateral_relids)
        let lat_restricted = |m: Mask| match p.items[m.trailing_zeros() as usize] {
            _ if self.lateral.is_empty() => false,
            Item::Rel(r) if m.count_ones() == 1 => {
                self.lateral.contains_key(&r) || self.lateral.values().any(|v| v.contains(&r))
            }
            _ => !self.req(&mask_rels(m)).is_empty(),
        };
        // a join PlaceHolderVar's relations: has_join_restriction (part
        // of its ph_eval_at) and have_join_order_restriction (both in it)
        let phv_restricted = |m: Mask| {
            let rs = mask_rels(m);
            (self.phvs.iter()).any(|p| rs.is_subset(&p.3) && rs != p.3)
        };
        let phv_pair = |a: Mask, b: Mask| {
            let rs = mask_rels(a | b);
            (self.phvs.iter()).any(|p| rs.is_subset(&p.3))
        };
        let joinclause = |a: Mask, b: Mask| {
            pairing
                .iter()
                .any(|&(_, cm)| cm & a != 0 && cm & !a != 0 && cm & b != 0)
        };
        // has_legal_joinclause
        let legal_joinclause = |m: Mask| {
            (0..n).any(|k| {
                m & 1 << k == 0
                    && joinclause(m, 1 << k)
                    && join_is_legal(&ojs, m, 1 << k).is_ok()
                    && (self.lateral_legal(
                        &mask_rels(m),
                        items[k],
                        m | 1 << k,
                        &items,
                        &ojs,
                        &semis,
                    ))
                    .is_some()
            })
        };
        let has_joininfo = |m: Mask| {
            pairing.iter().any(|&(_, cm)| cm & m != 0 && cm & !m != 0)
                || has_join_restriction(&ojs, m)
                || lat_restricted(m)
                || phv_restricted(m)
        };
        // (a join computing a PlaceHolderVar has its LATERAL references
        // as direct ones: add_placeholders_to_joinrel)
        let phv_lat = |a: Mask, b: Mask| {
            let (ra, rb) = (mask_rels(a), mask_rels(b));
            (self.phvs.iter())
                .any(|p| p.3.len() > 1 && p.3.is_subset(&ra) && !varnos(&p.2).is_disjoint(&rb))
        };
        let relevant = |a: Mask, b: Mask| {
            joinclause(a, b)
                || lat_pairs.iter().any(|&pm| pm & a != 0 && pm & b != 0)
                || phv_lat(a, b)
                || phv_lat(b, a)
                || phv_pair(a, b)
                || have_join_order_restriction(&ojs, a, b)
                    && !legal_joinclause(a)
                    && !legal_joinclause(b)
        };
        for k in kid_grouped {
            self.set_kids_grouped(&mut rels[k], &p.ojs, &semis);
        }
        for l in &mut pending {
            l.sort_by_key(|&j| rels[j].relids.first().copied());
        }
        for level in 2..=nlev {
            levels.push(Vec::new());
            let mut pairs: Vec<(usize, usize)> = Vec::new();
            // join_search_one_level
            for (pos, &old) in levels[level - 1].iter().enumerate() {
                let m = rels[old].mask;
                if has_joininfo(m) {
                    let others = if level == 2 {
                        &levels[1][pos + 1..]
                    } else {
                        &levels[1][..]
                    };
                    for &o in others {
                        let om = rels[o].mask;
                        if m & om == 0 && relevant(m, om) {
                            pairs.push((old, o));
                        }
                    }
                } else {
                    for &o in &levels[1] {
                        if m & rels[o].mask == 0 {
                            pairs.push((old, o));
                        }
                    }
                }
            }
            let nlinear = pairs.len();
            for k in 2..=level / 2 {
                let other = level - k;
                for (pos, &old) in levels[k].iter().enumerate() {
                    let m = rels[old].mask;
                    if !has_joininfo(m) {
                        continue;
                    }
                    let others = if k == other {
                        &levels[other][pos + 1..]
                    } else {
                        &levels[other][..]
                    };
                    for &o in others {
                        let om = rels[o].mask;
                        if m & om == 0 && relevant(m, om) {
                            pairs.push((old, o));
                        }
                    }
                }
            }
            for (i, (r1, r2)) in pairs.into_iter().enumerate() {
                while let Some(&it) = pending[level].first()
                    && (i >= nlinear || rels[it].relids.first() < rels[r1].relids.first())
                {
                    levels[level].push(it);
                    pending[level].remove(0);
                }
                let made = self.make_join_rel(
                    &mut rels,
                    &mut by_mask,
                    &mut levels[level],
                    &pairing,
                    &semis,
                    (&p.ojs, &ojs),
                    r1,
                    r2,
                );
                if let (Some(st), Some((j, restrict, kind))) = (eager, made) {
                    self.grouped_join(
                        st,
                        &mut grouped,
                        &rels,
                        (j, r1, r2),
                        &restrict,
                        &kind,
                        &p.ojs,
                        &semis,
                    );
                }
            }
            levels[level].append(&mut pending[level]);
            // generate_partitionwise_join_paths and
            // generate_useful_gather_paths of the level's join relations
            // (stock does the top one's in apply_scanjoin_target_to_paths)
            for &j in &levels[level] {
                if j < p.items.len() {
                    continue;
                }
                let mut rel = std::mem::replace(
                    &mut rels[j],
                    JoinRel {
                        fdw: None,
                        fdw_tried: false,
                        mask: 0,
                        relids: Relids::new(),
                        rows: 0.0,
                        paths: Vec::new(),
                        partial: Vec::new(),
                        safe: false,
                        pw: None,
                        grouped: None,
                        param: ParamRel::default(),
                    },
                );
                self.partitionwise_paths(&mut rel);
                self.gather_paths(&mut rel, false);
                // (add_path: an unparameterized path may beat a
                // parameterized one; an empty relation has none)
                let pp = std::mem::take(&mut rel.param.paths);
                if !self.is_dummy(&rel.paths) {
                    for p in pp {
                        add_ppath(&mut rel.param.paths, p, &rel.paths);
                    }
                }
                if let Some(st) = eager {
                    self.grouped_level(st, grouped.get_mut(&rel.mask), &rel, level == nlev);
                    self.grouped_kids_level(&mut rel, level == nlev);
                }
                rels[j] = rel;
            }
            // nothing legal: clauseless joins of the last level and
            // single items
            // ponytail: no have_join_order_restriction, so a needed
            // clauseless join is found only when the level is empty
            if levels[level].is_empty() {
                for i in 0..levels[level - 1].len() {
                    for o in 0..levels[1].len() {
                        let (old, o) = (levels[level - 1][i], levels[1][o]);
                        if rels[old].mask & rels[o].mask == 0 {
                            let made = self.make_join_rel(
                                &mut rels,
                                &mut by_mask,
                                &mut levels[level],
                                &pairing,
                                &semis,
                                (&p.ojs, &ojs),
                                old,
                                o,
                            );
                            if let (Some(st), Some((j, restrict, kind))) = (eager, made) {
                                self.grouped_join(
                                    st,
                                    &mut grouped,
                                    &rels,
                                    (j, old, o),
                                    &restrict,
                                    &kind,
                                    &p.ojs,
                                    &semis,
                                );
                            }
                        }
                    }
                }
            }
            // ponytail: GEQO's stand-in, a beam search: the level's
            // cheapest join relations go on (stock's GEQO is a seeded
            // genetic search over join orders; plans may differ, see
            // DEVIATIONS.md)
            if let Some(b) = beam.filter(|&b| level < nlev && levels[level].len() > b) {
                let cost = |j: &usize| match rels[*j].paths.is_empty() {
                    true => (u32::MAX, f64::INFINITY),
                    false => {
                        let c = cheapest(&rels[*j].paths);
                        (c.disabled, c.est.total)
                    }
                };
                // (a semi join's RHS item stays)
                let (mut keep, mut joins): (Vec<usize>, Vec<usize>) =
                    levels[level].iter().partition(|&&j| j < p.items.len());
                joins.sort_by(|a, b| {
                    let (a, b) = (cost(a), cost(b));
                    a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
                });
                joins.truncate(b);
                keep.append(&mut joins);
                levels[level] = keep;
            }
        }
        let Some(&top) = by_mask.get(&(((1 as Mask) << n) - 1)) else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "failed to build any %d-way joins", nlev as i32
            ));
        };
        // (variable-free conjuncts aren't in the child joins)
        let no_consts = p.consts.is_empty() && p.scoped.is_empty();
        *self.top_pw.borrow_mut() = rels[top].pw.take().filter(|_| no_consts);
        *self.top_fdw.borrow_mut() = rels[top].fdw.clone().filter(|_| no_consts);
        let top = &rels[top];
        // the partial paths check the variable-free conjuncts too, under
        // the Gather (a parallel-restricted one left none: restricted)
        *self.top_partial.borrow_mut() = if p.consts.is_empty() {
            top.partial.clone()
        } else if self.consts_parallel_ok(p) {
            (top.partial.iter())
                .map(|pp| Path {
                    shape: Rc::new(Shape::Gate(pp.shape.clone(), p.consts.clone())),
                    ..pp.clone()
                })
                .collect()
        } else {
            Vec::new()
        };
        if !outer.is_empty() && no_consts {
            *self.top_param.borrow_mut() = top.param.paths.clone();
        }
        if eager.is_some()
            && no_consts
            && let Some(mut g) = grouped.remove(&top.mask)
        {
            for p in self.grouped_gather(&g) {
                self.add_path(&mut g.paths, p);
            }
            *self.top_grouped.borrow_mut() = g.paths;
        }
        let mut paths = top.paths.clone();
        if !p.consts.is_empty() {
            let mut relids = Relids::new();
            problem_rels(p, &mut relids);
            if p.consts.iter().any(|&c| is_const_false(&self.clauses[c])) {
                let best = cheapest(&paths);
                return Ok(vec![Path {
                    par_unsafe: best.par_unsafe,
                    disabled: best.disabled,
                    est: Est {
                        width: best.est.width,
                        ..Est::default()
                    },
                    pathkeys: Vec::new(),
                    shape: Rc::new(Shape::Dummy(best.shape.clone(), relids)),
                }]);
            }
            // matches initsplan.c distribute_qual_to_rels: a non-volatile
            // one is a pseudoconstant, checked by a gating Result
            // (create_gating_plan); a volatile one is a qual of the join
            let (vol, gate): (Vec<usize>, Vec<usize>) = (p.consts.iter())
                .partition(|&&c| func_volatility(self.est.cat, &self.clauses[c], b'v'));
            for best in &mut paths {
                if !vol.is_empty()
                    && let Shape::Join {
                        method,
                        jointype,
                        outer,
                        inner,
                        conds,
                        joinqual,
                        qual,
                        unique,
                        req,
                        ..
                    } = &*best.shape
                {
                    // (an outer join's result is filtered, not its ON)
                    let on = !matches!(
                        jointype,
                        JoinType::Left
                            | JoinType::Right
                            | JoinType::Full
                            | JoinType::Anti
                            | JoinType::RightAnti
                    );
                    let add = |l: &Vec<usize>, here: bool| -> Vec<usize> {
                        let extra = if here { &vol[..] } else { &[] };
                        l.iter().chain(extra).copied().collect()
                    };
                    best.shape = Rc::new(Shape::Join {
                        method: method.clone(),
                        jointype: *jointype,
                        outer: outer.clone(),
                        inner: inner.clone(),
                        conds: conds.clone(),
                        joinqual: add(joinqual, on),
                        qual: add(qual, !on),
                        unique: *unique,
                        req: req.clone(),
                        size: None,
                    });
                }
                // (a single item: its volatile ones too, as it has no join
                // quals to take them)
                let mut g = gate.clone();
                if !matches!(&*best.shape, Shape::Join { .. }) {
                    g.extend(&vol);
                }
                if !g.is_empty() {
                    best.shape = Rc::new(Shape::Gate(best.shape.clone(), g));
                }
            }
        }
        Ok(paths)
    }

    /// `relids` hold the relations of a pseudoconstant checked below its
    /// problem's top ([`Builder::gate`] checks it where they are first
    /// joined, which a partitionwise or foreign join doesn't show).
    // ponytail: no partitionwise or foreign join of them then
    fn covers_scope(&self, relids: &Relids) -> bool {
        self.scoped.iter().any(|(_, s)| s.is_subset(relids))
    }

    /// `p`'s variable-free conjuncts can be checked under a Gather: a
    /// parallel-restricted one (an outer level's Param) makes the join
    /// relation not `consider_parallel` (build_join_rel's
    /// is_parallel_safe of its restrictlist); a volatile one is a join
    /// qual ([`Self::search`]'s end), kept out of partial paths.
    // matches src/backend/optimizer/util/relnode.c build_join_rel
    fn consts_parallel_ok(&self, p: &Problem) -> bool {
        let cat = self.est.cat;
        (p.consts.iter()).all(|&c| {
            let e = &self.clauses[c];
            super::parallel::safe(cat, [e]) && !func_volatility(cat, e, b'v')
        })
    }

    /// `relids`' paths check a parallel-restricted pseudoconstant
    /// ([`Builder::gate`]): the relation isn't `consider_parallel`.
    fn gate_unsafe(&self, relids: &Relids) -> bool {
        *self.restricted.borrow() == *relids
            || (self.scoped.iter()).any(|(c, s)| s.is_subset(relids) && !self.clause_safe(*c))
    }

    /// `join_is_legal`'s LATERAL checks of joining `a` and `b` (`m`: their
    /// items; `items`: the relations of each item): references one way
    /// only, made by a nested loop with the referencer inside; whether
    /// `b` reads `a` and `a` reads `b`.
    fn lateral_legal(
        &self,
        a: &Relids,
        b: &Relids,
        m: Mask,
        items: &[&Relids],
        ojs: &[SjMask],
        semis: &[(usize, &SemiJoin, Mask)],
    ) -> Option<(bool, bool)> {
        if self.lateral.is_empty() {
            return Some((false, false));
        }
        let fwd = !self.req(b).is_disjoint(a);
        let rev = !self.req(a).is_disjoint(b);
        if fwd && rev {
            return None;
        }
        // (an indirect reference only: join what it goes through first)
        // (a join PlaceHolderVar's references are direct once `y` has all
        // its relations: add_placeholders_to_joinrel)
        let direct = |x: &Relids, y: &Relids| {
            (y.iter())
                .filter_map(|r| self.direct.get(r))
                .any(|d| !d.is_disjoint(x))
                || (self.phvs.iter())
                    .filter(|p| p.3.len() > 1 && p.3.is_subset(y))
                    .any(|p| !varnos(&p.2).is_disjoint(x))
        };
        if fwd && !direct(a, b) || rev && !direct(b, a) {
            return None;
        }
        // a LATERAL reference the join leaves open must be supplyable by
        // a relation that can join it later: not on the inner side of an
        // outer join with it, nor reading it (min_join_parameterization)
        let jrels: Relids = a | b;
        let open = self.req(&jrels);
        if open.is_empty() {
            return Some((fwd, rev));
        }
        let rels_of = |mask: Mask| -> Relids {
            (items.iter().enumerate())
                .filter(|&(k, _)| mask & 1 << k != 0)
                .flat_map(|(_, r)| r.iter().copied())
                .collect()
        };
        let mut plus = m;
        loop {
            let before = plus;
            for sj in ojs {
                if sj.min_l & plus != 0 {
                    plus |= sj.min_r;
                }
            }
            for &(k, _, lhs) in semis {
                if lhs & plus != 0 {
                    plus |= 1 << k;
                }
            }
            let have = rels_of(plus);
            for (k, it) in items.iter().enumerate() {
                if !self.req(it).is_disjoint(&have) {
                    plus |= 1 << k;
                }
            }
            if plus == before {
                break;
            }
        }
        if !rels_of(plus).is_disjoint(&open) {
            return None;
        }
        Some((fwd, rev))
    }

    /// `GetForeignRelSize`'s `fdw_private` of base relation `r` if it is
    /// a foreign table scan (`set_foreign_rel_properties`).
    pub(super) fn base_fdw(&self, r: usize, rows: f64) -> Option<FdwRel> {
        let plan = &self.plans.get(&r)?.first()?.0;
        let Plan::SeqScan {
            relid,
            cols,
            qual,
            fdw: Some(f),
            ..
        } = plan
        else {
            return None;
        };
        let cat = self.est.cat;
        if f.operation.is_some() || !self.req(&Relids::from([r])).is_empty() {
            return None;
        }
        let routine = crate::fdw::routine_by_relid(cat, *relid).ok()?;
        let restrict =
            (self.est.cp).qual_cost(cat, qual.iter().chain(&f.remote), &|_| Default::default());
        let planner = crate::fdw::api::HostPlanner::of(self.est, LVL);
        let base = crate::fdw::BaseRel {
            rel: crate::fdw::ForeignRel {
                cat,
                relid: *relid,
                rti: r,
                cols,
                width: self.est.est(plan, LVL).width,
                lock: f.lock,
                user: f.user,
            },
            remote: &f.remote,
            local: qual,
            rows,
            restrict,
        };
        let private = routine.base_private(&base, &planner)?;
        Some(FdwRel {
            relid: *relid,
            server: cat.foreign_table(*relid)?.ftserver,
            user: f.user,
            private,
            est: None,
            sorted: false,
            epq: None,
            epq_sort: None,
            remote_est: crate::fdw::param_paths(cat, *relid),
            as_local: false,
        })
    }

    /// `GetForeignJoinPaths`, once per join relation (its first pair of
    /// input relations, `outer` first): the wrapper's path of the join.
    fn foreign_join(
        &self,
        rels: &mut [JoinRel],
        j: usize,
        (a, b): (usize, usize),
        jointype: JoinType,
        restrict: Vec<(usize, bool)>,
        list: &mut Vec<Path>,
    ) {
        if std::mem::replace(&mut rels[j].fdw_tried, true) {
            return;
        }
        let (Some(o), Some(i)) = (&rels[a].fdw, &rels[b].fdw) else {
            return;
        };
        let width = cheapest(&rels[a].paths).est.width + cheapest(&rels[b].paths).est.width;
        let Some((fr, paths)) = self.fdw_join_rel(
            &list[..],
            (o, i),
            (&rels[a].relids, &rels[b].relids),
            &rels[j].relids,
            jointype,
            restrict,
            (rels[j].rows, width),
            self.nrtable + self.pairs.borrow().len(),
        ) else {
            return;
        };
        rels[j].fdw = Some(fr);
        for path in paths {
            self.add_path(list, path);
        }
    }

    /// The columns of `s`'s base relations needed above their join: a
    /// foreign join's remote EXPLAIN's (`build_tlist_to_deparse`).
    /// ponytail: by relation, not in the join's column order (the
    /// estimate doesn't depend on it).
    fn fdw_target(&self, s: &Relids) -> Vec<Expr> {
        let mut out = Vec::new();
        for &r in s {
            let scan = self.plans.get(&r).and_then(|ps| ps.first()).map(|p| &p.0);
            let Some(Plan::SeqScan { relid, cols, .. }) = scan else {
                continue;
            };
            for &a in cols {
                let c = (r, a);
                if !needed_above(self.attr_needed, self.scan_only, self.kid, &c, s) {
                    continue;
                }
                if a == 0 {
                    let t = self.est.cat.rel(*relid).map_or(0, |r| r.reltype);
                    out.push(crate::analyze::var(r, 0, t, -1, 0));
                    continue;
                }
                out.push(match self.phvs.iter().find(|p| (p.0, p.1) == c) {
                    Some(p) => crate::analyze::var(r, a, p.2.typ(), p.2.typmod(), p.2.collation()),
                    None => match self.est.cat.attribute(*relid, a) {
                        Some(at) => {
                            crate::analyze::var(r, a, at.atttypid, at.atttypmod, at.attcollation)
                        }
                        None => crate::analyze::var(r, a, 0, -1, 0),
                    },
                });
            }
        }
        out
    }

    /// [`Self::foreign_join`] of `outer` and `inner` into `jrels` (`rows`
    /// and `width` its estimates; `j`: its position, for its alias).
    #[allow(clippy::too_many_arguments)]
    fn fdw_join_rel(
        &self,
        local: &[Path],
        (o, i): (&FdwRel, &FdwRel),
        (o_rels, i_rels): (&Relids, &Relids),
        jrels: &Relids,
        jointype: JoinType,
        restrict: Vec<(usize, bool)>,
        (rows, width): (f64, i32),
        // stock: list_length(rtable) + list_length(join_rel_list)
        index: usize,
    ) -> Option<(FdwRel, Vec<Path>)> {
        // (a unique-ified side's join: stock passes JOIN_UNIQUE_INNER /
        // OUTER, which postgres_fdw's foreign_join_ok refuses)
        let plain = !matches!(
            jointype,
            JoinType::UniqueInner | JoinType::UniqueOuter | JoinType::UniqueInnerPartial
        );
        if !plain || o.server != i.server || !self.req(jrels).is_empty() || self.covers_scope(jrels)
        {
            return None;
        }
        // set_foreign_rel_properties: both sides read as the same user (a
        // view owner's or the current user's)
        let user = match (o.user, i.user) {
            (a, b) if a == b => a,
            (a, 0) if a == self.env.role => a,
            (0, b) if b == self.env.role => b,
            _ => return None,
        };
        // postgres_fdw's GetExistingLocalJoinPath: the cheapest local join
        // path, its foreign join inputs replaced by their own local paths
        let epq = match self.epq {
            false => None,
            true => {
                let p = (local.iter())
                    .filter(|p| matches!(&*p.shape, Shape::Join { req, .. } if req.is_empty()))
                    .min_by(|a, b| {
                        (a.disabled, a.est.total)
                            .partial_cmp(&(b.disabled, b.est.total))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })?;
                Some((epq_shape(&p.shape), Rc::new(p.pathkeys.clone())))
            }
        };
        let cat = self.est.cat;
        let routine = crate::fdw::routine_by_relid(cat, o.relid).ok()?;
        // (a class-made clause as whichever made it first built it, as
        // Builder::joined orients it)
        let first = |s: &Relids| s.first().copied();
        let lower = if first(o_rels) < first(i_rels) {
            o_rels
        } else {
            i_rels
        };
        let oriented: Vec<Expr> = (restrict.iter())
            .map(|&(c, _)| {
                let e = &self.clauses[c];
                let (Some(_), Expr::Op(op)) = (self.ec.of.get(&c), e) else {
                    return e.clone();
                };
                let left = match self.ec_made.borrow().index.get(&c) {
                    Some(&l) => l,
                    None => varnos(&op.args[0]).is_subset(lower),
                };
                if left { e.clone() } else { commute(cat, e) }
            })
            .collect();
        let jin = crate::fdw::JoinRel {
            cat,
            est: self.est,
            cp: &self.est.cp,
            jointype,
            outer: &o.private,
            inner: &i.private,
            restrict: (restrict.iter().zip(&oriented))
                .map(|(&(_, pushed), e)| (e, pushed))
                .collect(),
            rows,
            width,
            phv_inside: (self.phvs.iter()).any(|p| p.3.is_subset(jrels) && p.3 != *jrels),
            index,
            lvl: LVL,
            target: &|s| self.fdw_target(&s.iter().collect()),
        };
        let path_of =
            |private: crate::fdw::RelPrivate, fp: crate::fdw::ForeignPath, keys: Vec<Pk>| {
                // (the wrapper's rows: the remote server's estimate)
                let (rows, width) = fp.rows.unwrap_or((rows, width));
                let est = Est {
                    startup: fp.startup,
                    total: fp.total,
                    rows,
                    width,
                };
                let fr = FdwRel {
                    relid: o.relid,
                    server: o.server,
                    user,
                    private,
                    est: Some(est),
                    sorted: !keys.is_empty(),
                    remote_est: o.remote_est || i.remote_est,
                    as_local: false,
                    epq_sort: epq
                        .as_ref()
                        .filter(|_| !keys.is_empty())
                        .and_then(|(_, pks)| {
                            let contained = keys.len() <= pks.len()
                                && keys.iter().zip(pks.iter()).all(|(a, b)| same_ec(a, b));
                            (!contained).then(|| Rc::new(keys.clone()))
                        }),
                    epq: epq.clone(),
                };
                let shape = Shape::Foreign(Rc::new(fr.clone()), jrels.clone(), est);
                let path = Path {
                    par_unsafe: true,
                    disabled: 0,
                    est,
                    shape: Rc::new(shape),
                    pathkeys: keys,
                };
                (fr, path)
            };
        // add_paths_with_pathkeys_for_rel (get_useful_pathkeys_for_rel):
        // sorted on the query pathkeys, if all are the join's; with
        // remote estimates on each class joining it to another relation
        // (a nulled column's scope counts its relations only, not the
        // pulled-up subqueries' entries: em_relids are relations and outer
        // joins)
        let inside = |v: &VarKey| {
            let mut r = self
                .member_rels(*v)
                .iter()
                .filter(|r| self.plans.contains_key(r));
            let mut any = false;
            r.all(|r| {
                any = true;
                jrels.contains(r)
            }) && any
        };
        let own = |pk: &Pk| Pk {
            vars: pk.vars.iter().copied().filter(inside).collect(),
            ..pk.clone()
        };
        let mut lists: Vec<Vec<Pk>> = Vec::new();
        if !self.query.is_empty() && self.query.iter().all(|pk| pk.vars.iter().any(inside)) {
            lists.push(self.query.iter().map(own).collect());
        }
        if o.remote_est || i.remote_est {
            for (k, keys) in self.ec.keys.iter().enumerate() {
                let ec = &self.ec.ecs[k];
                let outside = keys.iter().any(|v| {
                    let r = self.member_rels(*v);
                    !r.is_empty() && r.is_disjoint(jrels)
                });
                let vars: Vec<VarKey> = keys.iter().copied().filter(inside).collect();
                if vars.is_empty() || !outside {
                    continue;
                }
                let pk = Pk {
                    vars: vars.into(),
                    opfamily: ec.family(),
                    coll: ec.coll,
                    reverse: false,
                    nulls_first: false,
                };
                if !lists.iter().any(|l| l.len() == 1 && same_ec(&l[0], &pk)) {
                    lists.push(vec![pk]);
                }
            }
            // (and its merge-joinable join clauses' sides: joininfo)
            for m in self.mclause.iter().flatten() {
                let (l, r) = (self.member_rels(m.l), self.member_rels(m.r));
                let side = match () {
                    _ if inside(&m.l) && !r.is_empty() && r.is_disjoint(jrels) => m.l,
                    _ if inside(&m.r) && !l.is_empty() && l.is_disjoint(jrels) => m.r,
                    _ => continue,
                };
                let pk = Pk {
                    vars: self.closure(&[side], Some(jrels), m.family, m.coll).into(),
                    opfamily: m.family,
                    coll: m.coll,
                    reverse: false,
                    nulls_first: false,
                };
                if !pk.vars.is_empty() && !lists.iter().any(|l| l.len() == 1 && same_ec(&l[0], &pk))
                {
                    lists.push(vec![pk]);
                }
            }
        }
        // (each key's members: the wrapper picks one, find_em_for_rel)
        let (mut kept, mut specs) = (Vec::new(), Vec::new());
        'lists: for keys in lists {
            let mut spec = Vec::new();
            for pk in &keys {
                let ems: Vec<&Expr> = pk.vars.iter().map(|&v| &self.members.0[v].expr).collect();
                let t = family_type(cat, pk.opfamily, self.members.0[pk.vars[0]].typ);
                let strategy = if pk.reverse { 5 } else { 1 };
                let Some(op) = cat.amop(pk.opfamily, t, t, strategy) else {
                    continue 'lists;
                };
                spec.push((ems, op.amopopr, pk.nulls_first));
            }
            kept.push(keys);
            specs.push(spec);
        }
        let mut fr = None;
        let mut paths = Vec::new();
        for (private, fp, list) in routine.get_join_paths(&jin, &specs) {
            let keys = list.map_or_else(Vec::new, |l| kept[l].clone());
            let (r, path) = path_of(private, fp, keys);
            if list.is_none() && fr.is_none() {
                fr = Some(r);
            }
            paths.push(path);
        }
        Some((fr?, paths))
    }

    /// `make_join_rel` of `r1` and `r2` (`join_is_legal`: a semi or anti
    /// join's RHS joins only relations having its `min_lefthand`, or, made
    /// unique, any relation). `masks`: the items each clause reads (a semi
    /// or anti join's quals with its RHS item).
    #[allow(clippy::too_many_arguments)]
    fn make_join_rel(
        &self,
        rels: &mut Vec<JoinRel>,
        by_mask: &mut HashMap<Mask, usize>,
        level: &mut Vec<usize>,
        masks: &[(usize, Mask)],
        semis: &[(usize, &SemiJoin, Mask)],
        (sjs, ojs): (&[Sj], &[SjMask]),
        r1: usize,
        r2: usize,
    ) -> Option<(usize, Vec<usize>, eager::Kind)> {
        let (m1, m2) = (rels[r1].mask, rels[r2].mask);
        let m = m1 | m2;
        let items: Vec<&Relids> = (rels.iter())
            .take_while(|r| r.mask.count_ones() == 1)
            .map(|r| &r.relids)
            .collect();
        let (fwd, rev) =
            self.lateral_legal(&rels[r1].relids, &rels[r2].relids, m, &items, ojs, semis)?;
        // (the problem's relations outside semi joins' RHSs; a child
        // join's: over its partitions)
        let kp = self.kid_param.borrow().clone();
        let prels: Relids = match &kp {
            Some((p, _)) => p.clone(),
            None => (items.iter().enumerate())
                .filter(|(k, _)| !semis.iter().any(|s| s.0 == *k))
                .flat_map(|(_, r)| r.iter().copied())
                .chain(self.outer_prels.borrow().iter().copied())
                .collect(),
        };
        let psjs: &[Sj] = kp.as_ref().map_or(sjs, |(_, s)| &s[..]);
        // the semi join this pair does: (LHS, RHS, join, LHS complete)
        let mut special = None;
        for &(k, sj, lhs) in semis {
            for (a, b) in [(r1, r2), (r2, r1)] {
                if rels[b].mask == 1 << k {
                    let full = rels[a].mask & lhs == lhs;
                    // a semi join's RHS made unique joins anything; once
                    // joined so, the semi join is done (plain inner joins)
                    // (nor can one join do two of them: joinrels.c
                    // join_is_legal's match_sjinfo)
                    if !full && sj.jointype != JoinType::Semi || special.is_some() {
                        return None;
                    }
                    special = Some((a, b, sj, full));
                }
            }
        }
        // the LEFT join this pair does, as (LHS, RHS, join)
        let lj = match join_is_legal(ojs, m1, m2) {
            Err(()) => return None,
            Ok(None) => None,
            Ok(Some(_)) if special.is_some() => return None,
            Ok(Some((k, false))) => Some((r1, r2, &sjs[k])),
            Ok(Some((k, true))) => Some((r2, r1, &sjs[k])),
        };
        // (its LHS can't read its RHS)
        if let Some((a, b, _)) = lj
            && !self.req(&rels[a].relids).is_disjoint(&rels[b].relids)
        {
            return None;
        }
        // a semi join's LHS can't read its RHS, nor can its RHS made
        // unique read or be read by the other side
        if let Some((a, b, _, full)) = special
            && (!full && (fwd || rev) || !self.req(&rels[a].relids).is_disjoint(&rels[b].relids))
        {
            return None;
        }
        let unique = match special {
            Some((_, b, sj, full)) => {
                let u = self.unique_paths(&rels[b], sj);
                if u.is_none() && !full {
                    return None;
                }
                u
            }
            None => None,
        };
        let mut restrict: Vec<usize> = masks
            .iter()
            .filter(|&&(c, cm)| c != NO_CLAUSE && cm & !m == 0 && cm & !m1 != 0 && cm & !m2 != 0)
            .map(|&(c, _)| c)
            .collect();
        // build_joinrel_restrictlist: then one clause per equivalence class
        // (generate_join_implied_equalities; a semi join's RHS members too:
        // its output has the matched RHS row)
        let usable = |r: usize, v: VarKey| self.member_rels(v).is_subset(&rels[r].relids);
        for k in 0..self.ec.keys.len() {
            let c = self.ec.join_clause(
                &self.hashop,
                self.members,
                k,
                |v| usable(r1, v),
                |v| usable(r2, v),
            );
            if let Some(c) = c {
                restrict.push(c);
            }
            restrict.extend(self.ec.new_member_clauses(
                self.members,
                k,
                &rels[r1].relids,
                &rels[r2].relids,
            ));
        }
        (self.ec_made.borrow_mut().joins)
            .extend(restrict.iter().filter(|c| self.ec.of.contains_key(c)));
        // the sides (outer first), join type and join clauses of a
        // partitionwise join (build_joinrel_partition_info)
        let (pw_l, pw_r, pw_jt, pw_quals) = match special {
            Some((a, b, sj, _)) => (a, b, sj.jointype, restrict.clone()),
            None => match lj {
                Some((a, b, sj)) => (a, b, JoinType::Left, sj.on.clone()),
                None => (r1, r2, JoinType::Inner, restrict.clone()),
            },
        };
        let j = match by_mask.get(&m) {
            Some(&j) => j,
            None => {
                let rows = match special {
                    None if let Some((a, b, sj)) = lj => {
                        // (the key's selectivity scales the cross product)
                        let mut all: Vec<usize> = sj.on.iter().chain(&restrict).copied().collect();
                        let fk = self.fk_sel(&rels[a].relids, &rels[b].relids, &mut all);
                        let kept = |l: &[usize]| -> Vec<usize> {
                            l.iter().filter(|c| all.contains(c)).copied().collect()
                        };
                        self.est.join_rows(
                            JoinType::Left,
                            rels[a].rows,
                            rels[b].rows * fk,
                            &self.exprs(&kept(&sj.on)),
                            &self.exprs(&kept(&restrict)),
                            &Default::default(),
                            0.0,
                            LVL,
                        )
                    }
                    Some((a, b, sj, _)) => self.est.join_rows(
                        sj.jointype,
                        rels[a].rows,
                        rels[b].rows,
                        &self.exprs(&restrict),
                        &[],
                        &bset(&rels[b].relids),
                        rels[b].rows,
                        LVL,
                    ),
                    None => {
                        let mut kept = restrict.clone();
                        let fk = self.fk_sel(&rels[r1].relids, &rels[r2].relids, &mut kept);
                        clamp_row_est(
                            rels[r1].rows
                                * rels[r2].rows
                                * fk
                                * self.est.selectivity(&self.exprs(&kept), LVL),
                        )
                    }
                };
                let relids = &rels[r1].relids | &rels[r2].relids;
                // build_joinrel_tlist's order: make_join_rel's rel1 then
                // rel2, swapped to an outer or semi join's sides
                (self.pairs.borrow_mut())
                    .push((rels[pw_l].relids.clone(), rels[pw_r].relids.clone()));
                // build_join_rel's consider_parallel
                let safe = rels[r1].safe
                    && rels[r2].safe
                    && super::parallel::safe(self.est.cat, self.exprs(&restrict));
                let pw = self.joinrel_pw(&rels[pw_l], &rels[pw_r], pw_jt, &pw_quals);
                rels.push(JoinRel {
                    fdw: None,
                    fdw_tried: false,
                    mask: m,
                    relids,
                    rows,
                    paths: Vec::new(),
                    partial: Vec::new(),
                    safe,
                    pw,
                    grouped: None,
                    param: ParamRel::default(),
                });
                by_mask.insert(m, rels.len() - 1);
                level.push(rels.len() - 1);
                rels.len() - 1
            }
        };
        if self.pw.is_some() && !self.covers_scope(&rels[j].relids) {
            self.try_partitionwise_join(rels, pw_l, pw_r, j, pw_jt, masks, semis, (sjs, ojs));
        }
        // an inner join left parameterized by LATERAL references: the join
        // clauses movable into it (and into neither input) are its own
        // (get_joinrel_parampathinfo's pclauses; the joinrel's rows don't
        // count them)
        let need = self.req(&rels[j].relids);
        if special.is_none()
            && lj.is_none()
            && !need.is_empty()
            && let Some(ji) = self.joininfo.borrow().as_ref()
        {
            let jrels = &rels[j].relids;
            let into = |x: &Relids, cl: (usize, Option<usize>)| {
                self.movable(cl, x, &(&self.req(x) | &need), psjs)
            };
            for &(c, on) in ji {
                if !restrict.contains(&c)
                    && !self.ec.of.contains_key(&c)
                    && !self.req_rels(c).is_subset(jrels)
                    && into(jrels, (c, on))
                    && !into(&rels[r1].relids, (c, on))
                    && !into(&rels[r2].relids, (c, on))
                {
                    restrict.push(c);
                }
            }
        }
        // a semi or anti join's variable-free quals are its join's
        if let Some((_, _, sj, _)) = special {
            restrict.extend(
                sj.on
                    .iter()
                    .filter(|&&c| level0(&self.clauses[c]).is_empty()),
            );
        }
        // populate_joinrel_with_paths: a join proven empty (by any of its
        // constructions) stays so
        if self.is_dummy(&rels[j].paths) {
            return None;
        }
        let empty = match special {
            None if let Some((a, ..)) = lj => self.is_dummy(&rels[a].paths),
            None => self.is_dummy(&rels[r1].paths) || self.is_dummy(&rels[r2].paths),
            Some((a, b, sj, _)) if sj.jointype == JoinType::Semi => {
                self.is_dummy(&rels[a].paths)
                    || self.is_dummy(&rels[b].paths)
                    || self.const_false(&sj.on)
            }
            Some((a, ..)) => self.is_dummy(&rels[a].paths),
        };
        if empty || self.const_false(&restrict) {
            let (a, b, jt) = match special {
                Some((a, b, sj, _)) => (a, b, sj.jointype),
                None if let Some((a, b, _)) = lj => (a, b, JoinType::Left),
                None => (r1, r2, JoinType::Inner),
            };
            rels[j].paths = dummy_join(&rels[a].paths, &rels[b].paths, jt, &rels[j].relids);
            rels[j].rows = 0.0;
            rels[j].param = ParamRel::default();
            return None;
        }
        // an anti join's constant FALSE qual empties its RHS
        if let Some((_, b, sj, _)) = special
            && sj.jointype == JoinType::Anti
            && self.const_false(&sj.on)
            && !self.is_dummy(&rels[b].paths)
        {
            rels[b].paths = dummy_paths(&rels[b].paths, &rels[b].relids);
        }
        let rows = rels[j].rows;
        let mut list = std::mem::take(&mut rels[j].paths);
        if let Some((a, b, sj)) = lj {
            // a constant FALSE ON conjunct empties its nullable side
            let bpaths = match self.const_false(&sj.on) && !self.is_dummy(&rels[b].paths) {
                true => self.dummy_rel(&rels[b].paths, &rels[b].relids),
                false => rels[b].paths.clone(),
            };
            let mut plist = std::mem::take(&mut rels[j].partial);
            let mut pr = std::mem::take(&mut rels[j].param);
            let src = self.param_source(&rels[j].relids, &prels, psjs);
            let bpp = match self.const_false(&sj.on) {
                true => &[],
                false => &rels[b].param.paths[..],
            };
            self.left_paths(
                (&mut list, &mut plist),
                (&rels[a].paths, &rels[a].relids, &rels[a].partial),
                (&bpaths, &rels[b].relids, &rels[b].partial),
                &rels[j].relids,
                &sj.on,
                &restrict,
                rows,
                Some((&mut pr, &rels[a].param.paths, bpp, &src, psjs)),
            );
            let restrict_pd = (sj.on.iter().map(|&c| (c, false)))
                .chain(restrict.iter().map(|&c| (c, true)))
                .collect();
            self.foreign_join(rels, j, (a, b), JoinType::Left, restrict_pd, &mut list);
            rels[j].paths = list;
            rels[j].partial = plist;
            rels[j].param = pr;
            if self.const_false(&sj.on) {
                return None;
            }
            let on = sj.on.clone();
            return Some((j, restrict, eager::Kind::Left { a, b, on }));
        }
        let Some((a, b, sj, full)) = special else {
            let mut plist = std::mem::take(&mut rels[j].partial);
            let mut pr = std::mem::take(&mut rels[j].param);
            let src = self.param_source(&rels[j].relids, &prels, psjs);
            let restrict_pd: Vec<(usize, bool)> = restrict.iter().map(|&c| (c, true)).collect();
            for (a, b) in [(r1, r2), (r2, r1)] {
                let s = JoinSides {
                    jointype: JoinType::Inner,
                    outer: &rels[a].paths,
                    orels: &rels[a].relids,
                    inner: &rels[b].paths,
                    irels: &rels[b].relids,
                    jrels: &rels[j].relids,
                    quals: &restrict,
                    filter: &[],
                    rows,
                    rel_rows: rows,
                    factors: None,
                    unique: false,
                    safe: rels[j].safe,
                    grouped_inner: false,
                    complete: None,
                };
                // (stock's dummy SpecialJoinInfo has rel2 on the right
                // in both directions)
                let s = self.with_unique(s, &rels[r2].relids, rels[r2].rows);
                self.add_paths(&mut list, &s);
                if self.joininfo.borrow().is_some() {
                    let (op, ip) = (&rels[a].param.paths, &rels[b].param.paths);
                    self.param_join_paths(&mut pr, &mut list, &s, op, ip, &src, psjs);
                }
                if rels[j].safe {
                    self.add_partial(&mut plist, &s, &rels[a].partial, &rels[b].partial, &list);
                }
                // GetForeignJoinPaths at the end of the first direction's
                // add_paths_to_joinrel (GetExistingLocalJoinPath sees its
                // paths only)
                if a == r1 {
                    let pd = restrict_pd.clone();
                    self.foreign_join(rels, j, (r1, r2), JoinType::Inner, pd, &mut list);
                }
            }
            rels[j].paths = list;
            rels[j].partial = plist;
            rels[j].param = pr;
            return Some((j, restrict, eager::Kind::Inner));
        };
        // populate_joinrel_with_paths: SEMI / RIGHT SEMI, then the
        // unique-ified RHS inner joined both ways; ANTI / RIGHT ANTI
        let rhs = &rels[b].relids;
        // (a qual from above reading a join PlaceHolderVar computed with
        // the RHS filters the join's result: RINFO_IS_PUSHED_DOWN)
        let (filter, on): (Vec<usize>, Vec<usize>) = restrict.iter().partition(|&&c| {
            !sj.on.contains(&c)
                && !sj.uniq.contains(&c)
                && (self.clauses[c].vars().iter()).any(|v| {
                    (self.phvs.iter())
                        .any(|p| (p.0, p.1) == (v.varno, v.varattno) && !p.3.is_disjoint(rhs))
                })
        });
        let quals = self.exprs(&on);
        let rhs_rows = rels[b].rows;
        let right = match sj.jointype {
            JoinType::Semi => JoinType::RightSemi,
            _ => JoinType::RightAnti,
        };
        let mut pr = std::mem::take(&mut rels[j].param);
        let src = self.param_source(&rels[j].relids, &prels, psjs);
        let mut plist = std::mem::take(&mut rels[j].partial);
        let rhs = &rels[b].relids;
        let mut sides = Vec::new();
        if full {
            sides.push((sj.jointype, &rels[a], &rels[b].paths[..], rhs, false));
            sides.push((right, &rels[a], &rels[b].paths[..], rhs, true));
        }
        if let Some(u) = &unique {
            let inner = match full {
                true => JoinType::UniqueInner,
                false => JoinType::UniqueInnerPartial,
            };
            sides.push((inner, &rels[a], &u.0[..], rhs, false));
            sides.push((JoinType::UniqueOuter, &rels[a], &u.0[..], rhs, true));
        }
        for (jointype, other, paths, prels, swap) in sides {
            let inner_rows = if jointype == JoinType::UniqueInner {
                unique.as_ref().map_or(rhs_rows, |u| u.1)
            } else {
                rhs_rows
            };
            let factors =
                self.est
                    .join_factors(jointype, &quals, &[], &bset(rhs), rhs_rows, inner_rows, LVL);
            let (outer, orels, inner, irels) = if swap {
                (paths, prels, &other.paths[..], &other.relids)
            } else {
                (&other.paths[..], &other.relids, paths, prels)
            };
            let s = JoinSides {
                jointype,
                outer,
                orels,
                inner,
                irels,
                jrels: &rels[j].relids,
                quals: &on,
                filter: &filter,
                rows,
                rel_rows: rows,
                factors,
                unique: false,
                safe: rels[j].safe,
                grouped_inner: false,
                complete: None,
            };
            let s = self.with_unique(s, rhs, rhs_rows);
            self.add_paths(&mut list, &s);
            // (match_unsorted_outer: the RHS's parameterized paths)
            if !swap && jointype == JoinType::Semi && self.joininfo.borrow().is_some() {
                let (op, ip) = (&other.param.paths, &rels[b].param.paths);
                self.param_join_paths(&mut pr, &mut list, &s, op, ip, &src, psjs);
            }
            // (a SEMI or ANTI join of a partial LHS: add_paths_to_joinrel's
            // partial paths)
            if !swap && s.safe && matches!(jointype, JoinType::Semi | JoinType::Anti) {
                self.add_partial(&mut plist, &s, &other.partial, &rels[b].partial, &list);
            }
        }
        rels[j].partial = plist;
        rels[j].param = pr;
        let jt = match full {
            true => sj.jointype,
            false => JoinType::UniqueInner,
        };
        let restrict_pd = restrict.iter().map(|&c| (c, true)).collect();
        self.foreign_join(rels, j, (a, b), jt, restrict_pd, &mut list);
        rels[j].paths = list;
        let jointype = sj.jointype;
        Some((
            j,
            restrict,
            eager::Kind::Semi {
                a,
                b,
                jointype,
                full,
                unique,
            },
        ))
    }

    /// `create_unique_paths` of a semi join's RHS (`compute_semijoin_info`
    /// first: its quals must be equalities of an RHS column and an LHS
    /// expression): sorted (`Unique`) and hashed paths, and their rows.
    fn unique_paths(&self, x: &JoinRel, sj: &SemiJoin) -> Option<(Vec<Path>, f64)> {
        if sj.jointype != JoinType::Semi {
            return None;
        }
        let cat = self.est.cat;
        // (RHS expression, btree family, hash and equality functions, the
        // operator's input collation: canonicalize_ec_expression)
        type Key = (Expr, Option<Oid>, Option<(Oid, Oid)>, Oid);
        let mut keys: Vec<Key> = Vec::new();
        let (mut all_btree, mut all_hash) = (true, self.en.hashagg);
        for &c in &sj.uniq {
            let e = &self.clauses[c];
            let r = varnos(e);
            if r.is_disjoint(&x.relids) || r.is_subset(&x.relids) {
                if func_volatility(cat, e, b'v') {
                    return None;
                }
                continue;
            }
            let Expr::Op(o) = e else { return None };
            if o.args.len() != 2 {
                return None;
            }
            let (l, rr) = (varnos(&o.args[0]), varnos(&o.args[1]));
            let op = cat.oper(o.opno)?;
            let (rhs_arg, rtype) =
                if !rr.is_empty() && rr.is_subset(&x.relids) && l.is_disjoint(&x.relids) {
                    (&o.args[1], op.oprright)
                } else if !l.is_empty() && l.is_subset(&x.relids) && rr.is_disjoint(&x.relids) {
                    (&o.args[0], op.oprleft)
                } else {
                    return None;
                };
            // (the expressions unique-ified mustn't be volatile)
            let v = cost::strip(rhs_arg);
            if func_volatility(cat, v, b'v') {
                return None;
            }
            // (a clause whose collation differs from its sides' isn't a
            // merge clause here: its operator's own btree family)
            let family = self.mclause[c].map(|m| m.family).or_else(|| {
                (op.oprcanmerge && o.inputcollid != v.collation())
                    .then(|| {
                        cat.amops_of(o.opno)
                            .filter(|a| a.amopmethod == BTREE_AM_OID && a.amopstrategy == BT_EQUAL)
                            .map(|a| a.amopfamily)
                            .min()
                    })
                    .flatten()
            });
            all_btree &= family.is_some();
            // matches planner.c create_unique_paths: a cross-type IN
            // operator groups by its hash family's equality of the RHS type
            // (get_compatible_hash_operators)
            let eqop = match op.oprleft == op.oprright {
                true => Some(o.opno),
                false => cat
                    .amops_of(o.opno)
                    .filter(|a| a.amopmethod == HASH_AM_OID && a.amopstrategy == 1)
                    .find_map(|a| cat.amop(a.amopfamily, rtype, rtype, 1))
                    .map(|a| a.amopopr),
            };
            let procs = eqop
                .filter(|_| self.hashop[c])
                .and_then(|eq| super::group_hash_procs(cat, eq, v.typ()));
            all_hash &= procs.is_some();
            if !(all_btree || all_hash) {
                return None;
            }
            // matches planner.c create_unique_paths: a key the classes make
            // redundant (equated to a constant or to an earlier key) is
            // dropped (make_pathkeys_for_sortclauses)
            let coll = o.inputcollid;
            let redundant = family.is_some_and(|f| {
                let in_const = self.const_classes.iter().any(|(ms, fams, c)| {
                    fams.contains(&f) && *c == coll && ms.iter().any(|m| same_member(m, v))
                });
                let m = self.members.find(v);
                in_const
                    || keys.iter().any(|k| {
                        k.1 == Some(f)
                            && k.3 == coll
                            && m.is_some_and(|m| {
                                (self.members.find(&k.0)).is_some_and(|mk| {
                                    self.closure(&[mk], None, f, coll).contains(&m)
                                })
                            })
                    })
            });
            if !redundant && !(keys.iter()).any(|k| same_member(&k.0, v)) {
                keys.push((v.clone(), family, procs, coll));
            }
        }
        if keys.is_empty() {
            return None;
        }
        // matches initsplan.c compute_semijoin_info: the RHS exposes the
        // join's collation, so input sorted under the column's own
        // collation is not grouped compatibly
        let relabeled = keys.iter().any(|k| k.3 != k.0.collation());
        let key_refs: Vec<&Expr> = keys.iter().map(|k| &k.0).collect();
        // (expression keys are projected into the input first:
        // create_projection_path)
        let extra: Vec<&Expr> = (key_refs.iter().copied())
            .filter(|e| !matches!(cost::strip(e), Expr::Var(_)))
            .collect();
        let qc = self.est.qual_cost(extra.iter().copied());
        let width: i32 = extra.iter().map(|e| cost::expr_width(cat, e)).sum();
        let proj = |e: Est| Est {
            startup: e.startup + qc.startup,
            total: e.total + qc.startup + qc.per_tuple * e.rows,
            rows: e.rows,
            width: e.width + width,
        };
        // create_final_unique_paths of `input`, each path to `add`; the
        // unique relation's rows
        let unique = |input: &[Path], add: &mut dyn FnMut(Path)| -> f64 {
            let ci = cheapest_of(input, false);
            let mut rows = 0.0;
            if all_btree {
                // (relabeled: none, the Unique's own keys are sorted on)
                let sort_pks: Vec<Pk> = keys
                    .iter()
                    .filter(|_| !relabeled)
                    .map(|(v, f, _, c)| {
                        let family = f.expect("btree");
                        let m = self.members.find(v);
                        Pk {
                            vars: (m.map_or(Vec::new(), |m| {
                                self.closure(&[m], Some(&x.relids), family, *c)
                            }))
                            .into(),
                            opfamily: family,
                            coll: *c,
                            reverse: false,
                            nulls_first: false,
                        }
                    })
                    .collect();
                if relabeled || sort_pks.iter().all(|pk| !pk.vars.is_empty()) {
                    let fams: Vec<(Expr, Oid, Oid)> = keys
                        .iter()
                        .map(|(v, f, _, c)| (v.clone(), f.expect("btree"), *c))
                        .collect();
                    for (k, p) in input.iter().enumerate() {
                        let sorted = !relabeled
                            && sort_pks.len() <= p.pathkeys.len()
                            && sort_pks.iter().zip(&p.pathkeys).all(|(a, b)| same_ec(a, b));
                        if !sorted && k != ci {
                            continue;
                        }
                        let (input, disabled, pathkeys) = if sorted {
                            (proj(p.est), p.disabled, p.pathkeys.clone())
                        } else {
                            (
                                self.est.cp.sort(proj(p.est), None),
                                p.disabled + !self.en.sort as u32,
                                sort_pks.clone(),
                            )
                        };
                        let est = self.est.unique_est(input, &key_refs, false, LVL);
                        rows = est.rows;
                        add(Path {
                            par_unsafe: p.par_unsafe,
                            disabled,
                            est,
                            pathkeys,
                            shape: Rc::new(Shape::Unique {
                                child: p.shape.clone(),
                                keys: fams.clone(),
                                sort: (!sorted).then(|| sort_pks.clone()),
                                hash: None,
                            }),
                        });
                    }
                }
            }
            if all_hash {
                let p = &input[ci];
                let est = self.est.unique_est(proj(p.est), &key_refs, true, LVL);
                let est = Est {
                    width: p.est.width,
                    ..est
                };
                rows = est.rows;
                let cp = self.est.cp;
                let entry = self.est.hash_entry_size(&[], p.est.width);
                let hash = AggHash {
                    procs: keys.iter().map(|k| k.2.expect("hashable")).collect(),
                    nbuckets: cp.hashagg_buckets(entry, est.rows, 0),
                    partitions: cp.hash_agg_set_limits(entry, est.rows).2,
                    groups: est.rows,
                    entry,
                };
                add(Path {
                    par_unsafe: p.par_unsafe,
                    disabled: p.disabled,
                    est,
                    pathkeys: Vec::new(),
                    shape: Rc::new(Shape::Unique {
                        child: p.shape.clone(),
                        keys: keys
                            .iter()
                            .map(|(v, f, _, c)| (v.clone(), f.unwrap_or(0), *c))
                            .collect(),
                        sort: None,
                        hash: Some(hash),
                    }),
                });
            }
            rows
        };
        let mut list = Vec::new();
        let mut rows = unique(&x.paths, &mut |p| self.add_path(&mut list, p));
        // matches planner.c create_partial_unique_paths: unique per worker
        // (the cheapest partial path hashed, or a sorted one), gathered
        // (generate_useful_gather_paths), then unique-ified again
        // (a semi join item's `consider_parallel`: its relations')
        if (x.safe || x.relids.iter().all(|&r| self.rel_safe(r)))
            && !x.partial.is_empty()
            && super::parallel::safe(cat, key_refs.iter().copied())
        {
            let mut partial = Vec::new();
            let prows = unique(&x.partial, &mut |p| self.add_partial_path(&mut partial, p));
            if !partial.is_empty() {
                let mut pu = JoinRel {
                    fdw: None,
                    fdw_tried: false,
                    mask: x.mask,
                    relids: x.relids.clone(),
                    rows: prows,
                    paths: Vec::new(),
                    partial,
                    safe: true,
                    pw: None,
                    grouped: None,
                    param: ParamRel::default(),
                };
                self.gather_paths(&mut pu, true);
                rows = unique(&pu.paths, &mut |p| self.add_path(&mut list, p));
            }
        }
        if !list.is_empty() {
            (self.semi_unique.borrow_mut()).push((x.relids.clone(), rows));
        }
        (!list.is_empty()).then_some((list, rows))
    }
}

impl Planner<'_, '_> {
    /// postgres_fdw.c `add_paths_with_pathkeys_for_rel` of foreign table
    /// `r` (`get_useful_pathkeys_for_rel`): its scans sorted on the query
    /// pathkeys, if all are of `r`, and on each class a merge join could
    /// use where the wrapper asks the remote server for estimates.
    fn foreign_sorted_paths(
        &self,
        r: usize,
        paths: &mut super::indxpath::ScanPaths,
        members: &Members,
        info: &EcInfo,
    ) {
        let cat = self.cat;
        let Some((
            Plan::SeqScan {
                relid,
                fdw: Some(_),
                ..
            },
            ..,
        )) = paths.first()
        else {
            return;
        };
        let (Ok(_), Some(w)) = (
            crate::fdw::routine_by_relid(cat, *relid),
            self.join_wants.get(&r),
        ) else {
            return;
        };
        let rel = Relids::from([r]);
        // the query pathkeys as expressions of `r` (find_em_for_rel)
        let own: Option<Vec<super::indxpath::PathKey>> = (w.pathkeys.iter())
            .map(|pk| {
                let m = members.find(&pk.expr)?;
                let e = (info.closure(members, &[m], Some(&rel), pk.opfamily, pk.collation))
                    .into_iter()
                    .map(|k| &members.0[k])
                    .find(|k| k.relids == rel)?
                    .expr
                    .clone();
                Some(super::indxpath::PathKey {
                    expr: e,
                    ..pk.clone()
                })
            })
            .collect();
        let mut lists: Vec<Vec<super::indxpath::PathKey>> =
            own.into_iter().filter(|l| !l.is_empty()).collect();
        if crate::fdw::param_paths(cat, *relid) {
            for (e, family, _) in &w.merge {
                let pk = super::indxpath::PathKey {
                    expr: e.clone(),
                    opfamily: *family,
                    collation: e.collation(),
                    reverse: false,
                    nulls_first: false,
                };
                let same = |l: &Vec<super::indxpath::PathKey>| {
                    l.len() == 1 && l[0].expr == pk.expr && l[0].opfamily == pk.opfamily
                };
                if !lists.iter().any(same) {
                    lists.push(vec![pk]);
                }
            }
        }
        let sorted: Vec<_> = (lists.into_iter())
            .filter_map(|keys| {
                let plan = self.foreign_sorted_scan(r, &paths[0].0, &keys)?;
                Some((plan, keys, paths[0].2))
            })
            .collect();
        paths.extend(sorted);
    }

    /// Foreign scan `plan` of `r` sorted on `keys` by the wrapper
    /// (`add_paths_with_pathkeys_for_rel`'s path for one useful order),
    /// if it can.
    pub(super) fn foreign_sorted_scan(
        &self,
        r: usize,
        plan: &Plan,
        keys: &[super::indxpath::PathKey],
    ) -> Option<Plan> {
        let cat = self.cat;
        let Plan::SeqScan {
            relid,
            qual,
            fdw: Some(f),
            ..
        } = plan
        else {
            return None;
        };
        let routine = crate::fdw::routine_by_relid(cat, *relid).ok()?;
        let mut specs = Vec::new();
        for pk in keys {
            let t = family_type(cat, pk.opfamily, pk.expr.typ());
            let strategy = if pk.reverse { 5 } else { 1 };
            let op = cat.amop(pk.opfamily, t, t, strategy)?;
            specs.push(crate::fdw::SortSpec {
                expr: &pk.expr,
                sortop: op.amopopr,
                nulls_first: pk.nulls_first,
            });
        }
        let rel = crate::fdw::ForeignRel {
            cat,
            relid: *relid,
            rti: r,
            cols: &f.attrs,
            width: 0,
            lock: f.lock,
            user: f.user,
        };
        let quals: Vec<&Expr> = qual.iter().chain(&f.remote).collect();
        let env = self.g.env;
        let planner = crate::fdw::api::HostPlanner::new(
            cat,
            env.map_or_else(Default::default, |e| e.cp),
            env.and_then(|e| e.fdw.as_deref()),
        );
        let scan = routine.sorted_scan(&rel, &quals, f, &specs, &planner)?;
        let mut plan = plan.clone();
        if let Plan::SeqScan { fdw: Some(f), .. } = &mut plan {
            **f = scan;
        }
        Some(plan)
    }

    /// The join problem of this level, if costs choose its joins: the
    /// WHERE conjuncts go into it (their scan quals into `pushed`), the
    /// variable-free ones into `top_quals`.
    pub(super) fn join_search(&mut self, top_quals: &mut Vec<Expr>) -> Option<JoinSearch> {
        let q = self.q;
        self.g.env?;
        let from = &q.jointree.fromlist;
        if from.len() < 2 && !matches!(from.first(), Some(JoinNode::Join(_))) {
            return None;
        }
        let mut all = Relids::new();
        from.iter().for_each(|n| rels_of(n, &mut all));
        // lateral_relids (initsplan.c create_lateral_join_info): VALUES and
        // subqueries reading other FROM items run as the inner side of
        // nested loops supplying them.
        let mut lateral = HashMap::default();
        for &r in &all {
            let refs: Relids = match &q.rte(r).kind {
                RteKind::Function { functions, .. } => (functions.iter())
                    .flat_map(|f| f.funcexpr.vars())
                    .filter(|v| v.varlevelsup == 0 && v.varno != r)
                    .flat_map(|v| var_rels(q, v))
                    .collect(),
                RteKind::TableFunc(tf) if tf.is_lateral() => (tf.exprs())
                    .flat_map(|e| e.vars())
                    .filter(|v| v.varlevelsup == 0 && v.varno != r)
                    .flat_map(|v| var_rels(q, v))
                    .collect(),
                RteKind::Relation { .. } if let Some(ts) = &q.rte(r).tablesample => (ts.exprs())
                    .flat_map(|e| e.vars())
                    .filter(|v| v.varlevelsup == 0 && v.varno != r)
                    .flat_map(|v| var_rels(q, v))
                    .collect(),
                RteKind::Values { lists, .. } => (lists.iter().flatten())
                    .flat_map(|e| e.vars())
                    .filter(|v| v.varlevelsup == 0 && v.varno != r)
                    .flat_map(|v| var_rels(q, v))
                    .collect(),
                RteKind::Subquery(sq) => {
                    let mut refs = Relids::new();
                    super::walk_lateral(sq, &mut |e, depth| {
                        if let Expr::Var(v) = e
                            && v.varlevelsup == depth
                        {
                            // (a join PlaceHolderVar: where it is computed)
                            match (q.placeholders.iter()).find(|p| {
                                !p.eval_at.is_empty() && (p.rti, p.attno) == (v.varno, v.varattno)
                            }) {
                                Some(p) => refs.extend(&p.eval_at),
                                None => {
                                    refs.insert(v.varno);
                                }
                            }
                        }
                        true
                    });
                    refs
                }
                _ => Relids::new(),
            };
            // (and a table computing lateral PlaceHolderVars: ph_lateral)
            let mut refs = refs;
            refs.extend(super::phv_lateral(q, r));
            if !refs.is_empty() {
                lateral.insert(r, refs);
            }
        }
        let mut pool = Vec::new();
        let (mut consts, mut vol) = (Vec::new(), Vec::new());
        if let Some(w) = q.jointree.quals.clone() {
            let mut cs = Vec::new();
            conjuncts(w, &mut cs);
            for c in cs {
                // (a volatile one isn't a pseudoconstant: a qual of the top
                // join, distribute_qual_to_rels' qualscope)
                if !c.has_vars() && !cost::func_volatility(self.cat, &c, b'v') {
                    consts.push(c);
                } else if !c.has_vars() {
                    vol.push(c);
                } else {
                    pool.push(c);
                }
            }
        }
        let mut b = Build {
            cat: self.cat,
            q,
            clauses: Vec::new(),
            pushed: HashMap::default(),
            limits: (
                self.g.env?.enable.join_collapse_limit,
                self.g.env?.enable.from_collapse_limit,
            ),
            ecs: Ecs::default(),
            domain: 0,
            ndomains: 0,
            lat: (lateral.iter())
                .filter_map(|(&r, refs)| match &q.rte(r).kind {
                    RteKind::Subquery(sq) if !q.rte(r).security_barrier => {
                        Some((r, (refs.clone(), Some(&**sq))))
                    }
                    // (a table computing lateral PlaceHolderVars keeps its
                    // join clauses: its parameterized paths take them)
                    RteKind::Relation { .. } if q.rte(r).tablesample.is_some() => {
                        Some((r, (refs.clone(), None)))
                    }
                    _ => None,
                })
                .collect(),
            oj: Vec::new(),
            later: Vec::new(),
            top_consts: Vec::new(),
            const_scope: HashMap::default(),
            null_scope: null_scopes(q),
            base_pool: (None, Vec::new()),
        };
        // (a pulled-up semi or anti join: never an outer join reduced)
        let pulled = |n: &JoinNode| match n {
            JoinNode::Join(j) => {
                j.jointype == JoinType::Semi && j.rtindex == 0
                    || j.jointype == JoinType::Anti
                        && j.rtindex > 0
                        && q.rte(j.rtindex).eref.aliasname == "*ANTI*"
            }
            _ => false,
        };
        if let [JoinNode::Join(top)] = &from[..]
            && pulled(&from[0])
        {
            let mut j = &**top;
            while let JoinNode::Join(l) = &j.larg
                && pulled(&j.larg)
            {
                j = l;
            }
            b.base_pool = (Some(j as *const JoinTree), std::mem::take(&mut pool));
        }
        let nodes: Vec<&JoinNode> = from.iter().collect();
        let mut top = b.problem(&nodes, pool, true);
        b.reconsider();
        throw_back_order(&mut top, &b.oj);
        let fks = self.foreign_keys(&all, &b.ecs.0, &b.clauses);
        // the top domain's classes with a constant, which base_clauses
        // turns into restrictions: GROUP BY / ORDER BY keys in them are
        // redundant (pathkey_is_redundant)
        let group_ecs = (b.ecs.0.iter())
            .filter(|ec| ec.domain == 1 && ec.has_const())
            .map(|ec| {
                let es = ec.members.iter().map(|m| m.expr.clone()).collect();
                (es, ec.families.clone(), ec.coll)
            })
            .collect();
        // (have_relevant_eclass_joinclause counts a class with a constant)
        let const_ecs: Vec<Relids> = (b.ecs.0.iter())
            .filter(|ec| ec.has_const())
            .map(|ec| ec.members.iter().flat_map(|m| m.relids.iter()).collect())
            .filter(|r: &Relids| r.len() > 1)
            .collect();
        b.base_clauses(&mut top);
        for c in vol {
            let i = b.add(c);
            top.consts.push(i);
        }
        let mut rels = Vec::new();
        collect_rels(&top, &mut rels);
        let mut f = Flat {
            q,
            cat: b.cat,
            clauses: &b.clauses,
            scope: &b.const_scope,
            scoped: Vec::new(),
            join_limit: b.limits.0,
            lateral: &lateral,
            req: HashMap::default(),
            // (a scan's: its table)
            phvs: (q.placeholders.iter())
                .map(|p| match p.eval_at.is_empty() {
                    true => Relids::from([p.rti]),
                    false => p.eval_at.iter().collect(),
                })
                .collect(),
            gating: Vec::new(),
        };
        let top = f.problem(top);
        // (before the quals are taken: the FROM-order planner takes them
        // all itself)
        if max_items(&top) > MAX_ITEMS {
            return None;
        }
        self.group_ecs = group_ecs;
        for (r, qs) in b.pushed {
            self.pushed.entry(r).or_default().extend(qs);
        }
        top_quals.extend(consts);
        for (x, c) in f.gating {
            self.pushed.entry(x).or_default().push(b.clauses[c].clone());
        }
        let (req, scoped) = (f.req, f.scoped);
        // create_lateral_join_info: a join PlaceHolderVar's LATERAL
        // references count (indirectly) for each of its relations; then
        // the transitive closure
        let direct = lateral.clone();
        for p in q.placeholders.iter().filter(|p| p.eval_at.len() > 1) {
            let refs: Relids = (level0(&p.expr).into_iter())
                .filter(|r| all.contains(r) && !p.eval_at.contains(r))
                .collect();
            if !refs.is_empty() {
                for r in p.eval_at.iter().filter(|r| all.contains(r)) {
                    lateral.entry(*r).or_default().extend(&refs);
                }
            }
        }
        for &k in &all {
            if let Some(lk) = lateral.get(&k).cloned() {
                for (r, v) in lateral.iter_mut() {
                    if v.contains(&k) {
                        v.extend(lk.iter().filter(|x| *x != r));
                    }
                }
            }
        }
        Some(JoinSearch {
            top,
            clauses: b.clauses,
            rels,
            ecs: b.ecs.0,
            lateral,
            direct,
            const_ecs,
            req,
            fks,
            scoped,
        })
    }

    /// plancat.c `get_relation_foreign_keys` and initsplan.c
    /// `match_foreign_keys_to_quals`: the enforced foreign keys between
    /// two plain (non-inheritance) tables of `all` whose every column
    /// an equivalence class or join clauses equate.
    fn foreign_keys(&self, all: &Relids, ecs: &[Ec], clauses: &[Expr]) -> Vec<Fk<FkEc>> {
        let (cat, q) = (self.cat, self.q);
        let Some(env) = self.g.env else {
            return Vec::new();
        };
        let plain = |r: usize| match q.rte(r).kind {
            RteKind::Relation { relid, .. } if !self.inh.contains_key(&r) => Some(relid),
            _ => None,
        };
        let is_var = |e: &Expr, r: usize, a: i16| matches!(cost::strip(e), Expr::Var(v) if v.varlevelsup == 0 && (v.varno, v.varattno) == (r, a));
        let mut out = Vec::new();
        for &con in all {
            let Some(conrel) = plain(con) else { continue };
            for c in cat.constraints_of(conrel) {
                if c.contype != b'f' || !c.conenforced {
                    continue;
                }
                let (Some(conkey), Some(confkey), Some(eqops)) =
                    (&c.conkey, &c.confkey, &c.conpfeqop)
                else {
                    continue;
                };
                for &refr in all {
                    if refr == con || plain(refr) != Some(c.confrelid) {
                        continue;
                    }
                    let mut cols = Vec::new();
                    for ((&ca, &ra), &eqop) in conkey.iter().zip(confkey).zip(eqops) {
                        // match_eclasses_to_foreign_key_col: the first class
                        // with both columns, if its families are the
                        // operator's (get_mergejoin_opfamilies)
                        let ec = ecs.iter().find(|ec| {
                            ec.members.iter().any(|m| is_var(&m.expr, con, ca))
                                && ec.members.iter().any(|m| is_var(&m.expr, refr, ra))
                        });
                        if let Some(ec) = ec.filter(|ec| ec.families == merge_families(cat, eqop)) {
                            let rm = ec.members.iter().find(|m| is_var(&m.expr, refr, ra));
                            let rm = rm.expect("a member").expr.clone();
                            if !ec.has_const() {
                                let cm = ec.members.iter().find(|m| is_var(&m.expr, con, ca));
                                let cm = cm.expect("a member").expr.clone();
                                cols.push(FkCol::Ec((cm, rm, ec.families.clone())));
                                continue;
                            }
                            // generate_base_implied_equalities_const's
                            // clause of the member
                            let k = (ec.members.iter())
                                .find(|m| matches!(m.expr, Expr::Const(_)))
                                .or_else(|| ec.members.iter().find(|m| m.is_const));
                            let Some(k) = k else { break };
                            let Some(op) = equivclass::eq_op(cat, &ec.families, rm.typ(), k.typ)
                            else {
                                break;
                            };
                            let e = equivclass::make_eq(cat, op, ec.coll, rm, k.expr.clone());
                            cols.push(FkCol::Const(e));
                            continue;
                        }
                        // loose join clauses: `ref = con` by the operator,
                        // `con = ref` by its commutator
                        let com = cat.oper(eqop).map_or(0, |o| o.oprcom);
                        let loose: Vec<usize> = (clauses.iter().enumerate())
                            .filter(|(_, e)| match e {
                                Expr::Op(o) if o.args.len() == 2 => {
                                    let (l, r) = (&o.args[0], &o.args[1]);
                                    is_var(l, refr, ra) && is_var(r, con, ca) && o.opno == eqop
                                        || is_var(l, con, ca)
                                            && is_var(r, refr, ra)
                                            && o.opno == com
                                }
                                _ => false,
                            })
                            .map(|(i, _)| i)
                            .collect();
                        if loose.is_empty() {
                            break;
                        }
                        cols.push(FkCol::Loose(loose));
                    }
                    // (multicolumn keys only fully matched)
                    if cols.len() != conkey.len() {
                        continue;
                    }
                    let RteKind::Relation { relid, .. } = q.rte(refr).kind else {
                        continue;
                    };
                    let cur = (cat.locator(env.cluster, relid))
                        .and_then(|l| env.cluster.nblocks(l))
                        .unwrap_or(0);
                    out.push(Fk {
                        con,
                        refr,
                        ref_tuples: cost::rel_size(cat, relid, cur).1,
                        cols,
                    });
                }
            }
        }
        out
    }

    /// initsplan.c `add_vars_to_targetlist`'s `attr_needed`, which
    /// `build_joinrel_tlist` keeps a join's output columns by: the final
    /// target list's columns (and other upper ones') are needed above the
    /// joins, a join clause's at the relations it requires, an equivalence
    /// class member's at all the class's relations, an outer join
    /// clause's at its join's scope
    /// (`generate_base_implied_equalities_no_const`), a join
    /// PlaceHolderVar's at where it is evaluated, a LATERAL reference's at
    /// the relation reading it, a scan qual's at its relation.
    fn attr_needed(
        &self,
        clauses: &[Expr],
        req: &HashMap<usize, Relids>,
        scopes: &HashMap<usize, Relids>,
        ecs: &[Ec],
        phvs: &[JoinPhv],
    ) -> super::AttrNeeded {
        let q = self.q;
        let mut need = super::AttrNeeded::default();
        let mut add = |e: &Expr, at: &Relids| {
            for v in e.vars().into_iter().filter(|v| v.varlevelsup == 0) {
                need.entry((v.varno, v.varattno))
                    .or_default()
                    .push(bset(at));
            }
        };
        let top = Relids::new();
        // (a foreign table's whole row: its whole-row Var)
        let mut upper: Vec<&Expr> = Vec::new();
        for t in &q.target_list {
            match foreign_whole_row(self.cat, q, &t.expr) {
                Some(r) => add(&crate::analyze::var(r, 0, 0, -1, 0), &top),
                None => upper.push(&t.expr),
            }
        }
        // (everything but the FROM items' quals, which are the clauses)
        upper.extend(q.with_check_options.iter().flat_map(|w| &w.qual));
        // (RETURNING reads the result relation's columns from the row
        // the command writes, not from the plan: preprocess_targetlist)
        let target_ret = matches!(q.command_type, CmdType::Update | CmdType::Delete)
            && matches!(
                q.rte(q.result_relation).kind,
                RteKind::Relation {
                    relkind: b'r' | b'p' | b'f',
                    ..
                }
            );
        for t in &q.returning_list {
            match target_ret {
                true => {
                    for v in t.expr.vars() {
                        if v.varlevelsup == 0 && v.varno != q.result_relation {
                            add(&Expr::Var(v.clone()), &top);
                        }
                    }
                }
                false => upper.push(&t.expr),
            }
        }
        for a in &q.merge_action_list {
            upper.extend(a.target_list.iter().map(|t| &t.expr));
            upper.extend(&a.qual);
        }
        upper.extend(&q.merge_join_condition);
        upper.extend(&q.having_qual);
        if let Some(oc) = &q.on_conflict {
            upper.extend(oc.arbiter_elems.iter().map(|e| &e.expr));
            upper.extend(&oc.arbiter_where);
            upper.extend(oc.set.iter().map(|s| &s.1));
            upper.extend(&oc.where_clause);
        }
        upper.extend(&q.limit_offset);
        upper.extend(&q.limit_count);
        for w in &q.window_clause {
            upper.extend(w.start_offset.iter().chain(&w.end_offset));
        }
        for (i, rte) in q.rtable.iter().enumerate() {
            if let RteKind::Group { exprs } = &rte.kind {
                upper.extend(exprs);
            }
            let here = Relids::from([i + 1]);
            for e in rte
                .security_quals
                .iter()
                .chain(rte.tablesample.iter().flat_map(|t| t.exprs()))
            {
                add(e, &here);
            }
            match &rte.kind {
                RteKind::Function { functions, .. } => {
                    functions.iter().for_each(|f| add(&f.funcexpr, &here))
                }
                RteKind::Values { lists, .. } => lists.iter().flatten().for_each(|e| add(e, &here)),
                RteKind::TableFunc(tf) => tf.exprs().for_each(|e| add(e, &here)),
                RteKind::Subquery(sq) => super::walk_lateral(sq, &mut |e, depth| {
                    if let Expr::Var(v) = e
                        && v.varlevelsup == depth
                    {
                        add(
                            &Expr::Var(Var {
                                varlevelsup: 0,
                                ..v.clone()
                            }),
                            &here,
                        );
                    }
                    true
                }),
                _ => {}
            }
        }
        for e in upper {
            add(e, &top);
        }
        for p in &q.placeholders {
            let at = if p.eval_at.is_empty() {
                Relids::from([p.rti])
            } else {
                p.eval_at.iter().collect()
            };
            add(&p.expr, &at);
        }
        // (a WHERE or inner join clause over Vars an outer join nulls is
        // evaluated above that join: its `required_relids` have the
        // `ojrelid`; an outer join's own ON clause goes by its scope, which
        // may commute below it)
        let nulled = null_scopes(q);
        for (i, c) in clauses.iter().enumerate() {
            let mut at = phv_varnos(c, phvs);
            if !scopes.contains_key(&i) {
                at.extend(nulled_rels(c, &nulled));
            }
            at.extend(req.get(&i).into_iter().flatten());
            at.extend(scopes.get(&i).into_iter().flatten());
            add(c, &at);
        }
        // (the quals as written, as distribute_qual_to_rels first sees them)
        fn quals<'e>(n: &'e JoinNode, out: &mut Vec<&'e Expr>) {
            if let JoinNode::Join(j) = n {
                quals(&j.larg, out);
                quals(&j.rarg, out);
                out.extend(&j.quals);
            }
        }
        let mut written: Vec<&Expr> = q.jointree.quals.iter().collect();
        q.jointree
            .fromlist
            .iter()
            .for_each(|n| quals(n, &mut written));
        for w in written {
            let mut cs = Vec::new();
            conjuncts(w.clone(), &mut cs);
            for c in &cs {
                add(c, &phv_varnos(c, phvs));
            }
        }
        for ec in ecs.iter().filter(|ec| !ec.has_const()) {
            let at: Relids = ec.members.iter().flat_map(|m| m.relids.iter()).collect();
            for m in &ec.members {
                add(&m.expr, &at);
            }
        }
        for (&r, qs) in &self.pushed {
            for c in qs {
                let mut at = phv_varnos(c, phvs);
                at.insert(r);
                add(c, &at);
            }
        }
        // a subquery's output nothing reads (remove_unused_subquery_outputs
        // nulled it) has an empty attr_needed: needed at no join
        let mut read = std::collections::BTreeSet::new();
        walk_query(q, 0, &mut |e, d| {
            if let Expr::Var(v) = e
                && v.varlevelsup == d
            {
                read.insert((v.varno, v.varattno));
            }
            true
        });
        for (i, rte) in q.rtable.iter().enumerate() {
            let RteKind::Subquery(sq) = &rte.kind else {
                continue;
            };
            if read.contains(&(i + 1, 0)) {
                continue;
            }
            for t in sq.target_list.iter().filter(|t| !t.resjunk) {
                if !read.contains(&(i + 1, t.resno)) {
                    need.entry((i + 1, t.resno))
                        .or_default()
                        .push([i + 1].into());
                }
            }
        }
        need
    }

    /// The cheapest join plan of `s` (after `prepare_scans`).
    /// orclauses.c `extract_restriction_or_clauses`: an inner join's OR
    /// clause whose every arm has a restriction of one table gives that
    /// table the OR of them as a scan qual (unless it removes almost
    /// nothing), so it can use an index.
    /// The join clause's selectivity is divided by the restriction's
    /// ([`super::OrSels`], stock's `norm_selec` hack).
    /// ponytail: plain tables only, no outer joins' clauses.
    // matches src/backend/optimizer/util/orclauses.c extract_restriction_or_clauses
    fn extract_restriction_or_clauses(
        &mut self,
        top: &Problem,
        clauses: &[Expr],
        lateral: &HashMap<usize, Relids>,
    ) {
        let (cat, q) = (self.cat, self.q);
        let Some(env) = self.g.env else { return };
        let mut cands = Vec::new();
        or_candidates(top, &mut cands);
        let mut found: Vec<(usize, Expr, usize, f64)> = Vec::new();
        for (c, nullable) in cands {
            let e = &clauses[c];
            if !matches!(e, Expr::Bool(b) if b.boolop == parser::ast::BoolExprType::Or) {
                continue;
            }
            let rels = varnos(e);
            for &r in &(&rels - &nullable) {
                // join_clause_is_movable_to
                if lateral.contains_key(&r)
                    || rels
                        .iter()
                        .any(|x| lateral.get(x).is_some_and(|l| l.contains(&r)))
                    || self.inh.contains_key(&r)
                {
                    continue;
                }
                let RteKind::Relation { relid, .. } = q.rte(r).kind else {
                    continue;
                };
                let Some(or) = extract_or_clause(cat, e, r) else {
                    continue;
                };
                // consider_new_or_clause
                let cur = (cat.locator(env.cluster, relid))
                    .and_then(|l| env.cluster.nblocks(l))
                    .unwrap_or(0);
                let tuples = cost::rel_size(cat, relid, cur).1;
                let col = |v: &Var| {
                    (v.varno == r && v.varlevelsup == 0).then(|| {
                        let unique = cost::has_unique_index(cat, relid, v.varattno);
                        cost::ColStat {
                            cluster: Some(env.cluster),
                            ..cost::ColStat::of(cat, relid, v.varattno, tuples, unique)
                        }
                    })
                };
                let sel = cost::clause_selectivity(cat, &or, &col);
                if sel > 0.9 {
                    continue;
                }
                found.push((r, or, c, sel));
            }
        }
        found.sort_by_key(|f| f.0);
        for (r, or, c, sel) in found {
            self.pushed.entry(r).or_default().push(or);
            if sel > 0.0 {
                match self.or_sels.iter_mut().find(|o| o.0 == clauses[c]) {
                    Some(o) => o.1.push(sel),
                    None => self.or_sels.push((clauses[c].clone(), vec![sel])),
                }
            }
        }
    }

    pub(super) fn plan_join_search(&mut self, s: JoinSearch) -> Result<Plan> {
        let cat = self.cat;
        let JoinSearch {
            top,
            mut clauses,
            rels: srels,
            ecs,
            lateral,
            direct,
            const_ecs,
            req,
            fks,
            scoped,
        } = s;
        self.extract_restriction_or_clauses(&top, &clauses, &lateral);
        let phvs = self.join_phvs();
        let mut scopes = HashMap::default();
        oj_scopes(&top, &mut scopes);
        self.attr_needed = self.attr_needed(&clauses, &req, &scopes, &ecs, &phvs);
        // the merge-joinable join clauses
        let mut members = Members::default();
        let mut mclause: Vec<Option<MClause>> = clauses
            .iter()
            .map(|c| merge_clause(cat, c, &mut members))
            .collect();
        let (mut inner, mut on) = (Vec::new(), Vec::new());
        join_clauses(&top, &mut inner, &mut on);
        // the join clauses equivalence classes can make: one for each
        // two members, but two of one relation (a restriction already)
        let mut info = EcInfo::default();
        // the top join domain's classes: GROUP BY keys equal to an
        // earlier one's are redundant (processed_groupClause)
        let mut nulls = std::collections::BTreeSet::new();
        for n in &self.q.jointree.fromlist {
            super::nullable(n, &mut nulls);
        }
        self.lone_quals = (self.pushed.iter())
            .filter(|(r, _)| !nulls.contains(r))
            .flat_map(|(_, qs)| qs.iter().cloned())
            .collect();
        let classes = (ecs.iter())
            .filter(|ec| ec.domain == 1)
            .map(|ec| {
                let es = ec.members.iter().map(|m| m.expr.clone()).collect();
                (es, ec.families.clone(), ec.coll)
            })
            .collect::<Vec<_>>();
        self.group_ecs.extend(classes);
        for (k, ec) in ecs.into_iter().enumerate() {
            let keys: Vec<VarKey> = (ec.members.iter())
                .map(|m| members.add(&m.expr, m.typ))
                .collect();
            let ms = &ec.members;
            for i in 0..ms.len() {
                for j in i + 1..ms.len() {
                    let disjoint = ms[i].relids.is_disjoint(&ms[j].relids);
                    if !disjoint && ms[i].relids.len() == 1 && ms[i].relids == ms[j].relids {
                        continue;
                    }
                    let Some(op) = equivclass::eq_op(cat, &ec.families, ms[i].typ, ms[j].typ)
                    else {
                        continue;
                    };
                    let e = equivclass::make_eq(
                        cat,
                        op,
                        ec.coll,
                        ms[i].expr.clone(),
                        ms[j].expr.clone(),
                    );
                    let c = clauses.len();
                    mclause.push(merge_clause(cat, &e, &mut members));
                    clauses.push(e);
                    info.pair.insert((k, keys[i], keys[j]), c);
                    info.pair.insert((k, keys[j], keys[i]), c);
                    info.of.insert(c, k);
                    info.ems.insert(c, (keys[i], keys[j]));
                    if disjoint {
                        inner.push(c);
                    }
                    let src = ec.sources.iter().find(|q| {
                        matches!(q, Expr::Op(o) if o.args.len() == 2
                            && (equivclass::same(&o.args[0], &ms[i].expr)
                                && equivclass::same(&o.args[1], &ms[j].expr)
                                || equivclass::same(&o.args[0], &ms[j].expr)
                                    && equivclass::same(&o.args[1], &ms[i].expr)))
                    });
                    if let Some(q) = src {
                        info.kept.insert(c, q.clone());
                    }
                }
            }
            for &m in &keys {
                info.class.entry((m, ec.family(), ec.coll)).or_insert(k);
            }
            info.keys.push(keys);
            info.ecs.push(ec);
        }
        let index_made = index_made(cat, self.q, &info, &clauses, &lateral);
        // the foreign keys' classes
        for fk in fks {
            let cols: Option<Vec<FkCol<usize>>> = (fk.cols.into_iter())
                .map(|c| match c {
                    FkCol::Ec((cm, rm, fams)) => (info.ecs.iter())
                        .position(|ec| {
                            ec.families == fams
                                && ec
                                    .members
                                    .iter()
                                    .any(|m| equivclass::same_col(&m.expr, &cm))
                                && ec
                                    .members
                                    .iter()
                                    .any(|m| equivclass::same_col(&m.expr, &rm))
                        })
                        .map(FkCol::Ec),
                    FkCol::Const(e) => Some(FkCol::Const(e)),
                    FkCol::Loose(l) => Some(FkCol::Loose(l)),
                })
                .collect();
            if let Some(cols) = cols {
                info.fks.push(Fk {
                    con: fk.con,
                    refr: fk.refr,
                    ref_tuples: fk.ref_tuples,
                    cols,
                });
            }
        }
        let joinclauses: Vec<usize> = inner.into_iter().chain(on).collect();
        // query_pathkeys: a plain SELECT's ORDER BY (with LIMIT too: a
        // presorted path cheaper in total is cheaper for any fraction)
        let q = self.q;
        let order = if q.command_type == CmdType::Select
            && !q.has_aggs
            && q.group_clause.is_empty()
            && q.having_qual.is_none()
            && !q.has_window_funcs
            && q.distinct_clause.is_empty()
            && !q.target_list.iter().any(|t| super::has_srf(&t.expr))
        {
            super::indxpath::sort_pathkeys(cat, &q.target_list, &q.sort_clause, &[])
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        // a grouped or DISTINCT query: the orders its grouping can use
        let upper = self.upper_sets();
        // (and its query_pathkeys: standard_qp_callback)
        let upper_qp = if upper.is_empty() {
            Vec::new()
        } else {
            self.upper_want(&[]).pathkeys
        };
        for pk in (order.iter())
            .chain(upper.iter().flatten())
            .chain(&upper_qp)
        {
            members.add(&pk.expr, pk.expr.typ());
        }
        let eager_setup = eager::setup(
            self,
            &clauses,
            [&req, &scopes],
            &info,
            &mut members,
            &srels,
            !phvs.is_empty() || !lateral.is_empty(),
        );
        let mut nscopes = null_scopes(self.q);
        sj_null_scopes(&top, &mut nscopes);
        members.phv_relids(&phvs, &nscopes);
        for &r in &srels {
            // query_pathkeys: a grouped or DISTINCT query's
            // (standard_qp_callback)
            let mut pathkeys = if order.is_empty() {
                upper_qp.clone()
            } else {
                order.clone()
            };
            // (pathkey_is_redundant: a key on an earlier key's class)
            let mut seen = Vec::new();
            pathkeys.retain(|pk| {
                let Some(m) = members.find(&pk.expr) else {
                    return true;
                };
                let mut c = info.closure(&members, &[m], None, pk.opfamily, pk.collation);
                c.sort_unstable();
                let new = !seen.contains(&c);
                seen.push(c);
                new
            });
            // matches allpaths.c get_useful_pathkeys_for_relation: the
            // leading ones with a class member of this relation alone,
            // parallel safe (find_em_expr_usable_for_sorting_rel)
            let rel = Relids::from([r]);
            let gather = (pathkeys.iter())
                .map_while(|pk| {
                    let m = members.find(&pk.expr)?;
                    let e = (info.closure(&members, &[m], Some(&rel), pk.opfamily, pk.collation))
                        .into_iter()
                        .map(|k| &members.0[k])
                        .find(|k| k.relids == rel)?
                        .expr
                        .clone();
                    super::parallel::safe(cat, [&e]).then(|| super::indxpath::PathKey {
                        expr: e,
                        ..pk.clone()
                    })
                })
                .collect();
            self.join_wants.insert(
                r,
                super::indxpath::Want {
                    pathkeys,
                    unordered: upper.clone(),
                    gather: Some(gather),
                    ..Default::default()
                },
            );
        }
        // matches pathkeys.c right_merge_direction: a query pathkey's
        // direction for its class, else ascending
        let qp = if order.is_empty() { &upper_qp } else { &order };
        let cmerge: Vec<(VarKey, Oid)> = (joinclauses.iter())
            .filter(|&&c| mclause[c].is_none())
            .filter_map(|&c| {
                let (e, typ, family) = const_merge_side(cat, &clauses[c])?;
                Some((members.add(e, typ), family))
            })
            .collect();
        let merges = (joinclauses.iter())
            .filter_map(|&c| mclause[c])
            .map(|m| (vec![m.l, m.r], m.family))
            .chain(cmerge.iter().map(|&(k, f)| (vec![k], f)));
        for (ks, family) in merges {
            for k in ks {
                let reverse = (qp.iter())
                    .find(|q| {
                        q.opfamily == family
                            && members.find(&q.expr).is_some_and(|qm| {
                                info.closure(&members, &[qm], None, q.opfamily, q.collation)
                                    .contains(&k)
                            })
                    })
                    .is_some_and(|q| q.reverse);
                let mb = &members.0[k];
                if let Some(&r) = mb.relids.first()
                    && mb.relids.len() == 1
                    && let Some(w) = self.join_wants.get_mut(&r)
                {
                    w.merge.push((mb.expr.clone(), family, reverse));
                }
            }
        }
        // the relations innerrel_is_unique can prove distinct (plancat.c:
        // no indexes of a traditional inheritance parent)
        let mut distinct = HashMap::default();
        for &r in &srels {
            let d = match &q.rte(r).kind {
                RteKind::Relation { relid, relkind, .. }
                    if !self.inh.contains_key(&r) || *relkind == b'p' =>
                {
                    Distinct::Table {
                        relid: *relid,
                        quals: self.pushed.get(&r).cloned().unwrap_or_default(),
                    }
                }
                RteKind::Subquery(sq) => Distinct::Subquery(sq),
                _ => continue,
            };
            if analyzejoins::supports_distinctness(cat, &d) {
                distinct.insert(r, d);
            }
        }
        let lat_quals: Vec<Expr> = (lateral.keys())
            .filter(|&&r| {
                matches!(
                    q.rte(r).kind,
                    RteKind::Relation { .. } | RteKind::Subquery(_)
                )
            })
            .filter_map(|r| self.pushed.get(r))
            .flatten()
            .filter(|e| varnos(e).len() > 1)
            .cloned()
            .collect();
        let mut plans = HashMap::default();
        let mut lparams = HashMap::default();
        for &r in &srels {
            let (plan, params) = self.scan(r)?;
            if !params.is_empty() {
                lparams.insert(r, params);
            }
            let mut paths = self
                .scan_paths
                .remove(&r)
                .unwrap_or_else(|| vec![(plan, Vec::new(), 0)]);
            self.foreign_sorted_paths(r, &mut paths, &members, &info);
            plans.insert(r, paths);
        }
        let env = self.g.env.expect("join search needs costs");
        let width = q
            .target_list
            .iter()
            .map(|t| cost::expr_width(cat, &t.expr))
            .sum();
        let param_scans = std::mem::take(&mut self.param_scans);
        let param_inh = std::mem::take(&mut self.param_inh);
        let empty = super::AttSet::default();
        let mut alts: Vec<(Rc<Shape>, Vec<super::indxpath::PathKey>)> = Vec::new();
        type Alt = (Rc<Shape>, Vec<super::indxpath::PathKey>);
        let mut eager_alts: Vec<Alt> = Vec::new();
        let partial;
        let pw_top;
        let fdw_top;
        // (each child join's grouped paths, as eager_alts)
        let mut pw_eager: Vec<(Vec<usize>, Vec<Alt>)> = Vec::new();
        let mut kids: Vec<partwise::Kid> = Vec::new();
        // (the merged positions' solvers a search wanted: for the next one)
        let mut kids2: Vec<partwise::Kid> = Vec::new();
        // a partitionwise join's partitions are scanned on their own: their
        // reltargets (for their widths)
        if env.enable.partitionwise_join {
            for (scans, _) in param_inh.values() {
                for m in scans {
                    self.upper_needed.insert(m.c.rti, m.reltarget.clone());
                }
            }
        }
        let pairs = RefCell::new(Vec::new());
        // (a table computing lateral PlaceHolderVars: they read the
        // parameters its plain scan's do)
        let virt = |r: usize, p: Plan| {
            // (a partition's, in a child join: its parent's, translated)
            let parent = (self.inh.iter())
                .filter(|(pr, _)| self.virt.contains_key(pr))
                .find_map(|(pr, ms)| Some((*pr, ms.iter().find(|c| c.rti == r)?)));
            if let Some((pr, c)) = parent {
                let mut p = self.member_phvs(p, pr, c, &self.virt[&pr].1);
                if let Some(ps) = lparams.get(&pr) {
                    lateral_phv_params(&mut p, ps);
                }
                return p;
            }
            let mut p = self.virtual_scan(r, p);
            if let Some(ps) = lparams.get(&r) {
                lateral_phv_params(&mut p, ps);
            }
            p
        };
        // (the orientation of class-made clauses a parameterized join
        // made first: create_join_clause's, kept in ec_derives)
        let ec_made = RefCell::new(EcMade {
            index: index_made.clone(),
            ..EcMade::default()
        });
        let (best, sorted, nparams) = {
            let g = &*self.g;
            let mut scanrels: HashMap<usize, ScanRel> = (param_scans.iter())
                .map(|(&rti, (relid, cols, quals))| {
                    let sr = ScanRel {
                        rti,
                        relid: *relid,
                        cols: cols.clone(),
                        qual_only: self.qual_only(rti, cols),
                        quals: quals.clone(),
                        reltarget: self.upper_needed.get(&rti).unwrap_or(&empty),
                        total_table_pages: self.total_table_pages,
                        is_target: rti == q.result_relation
                            || q.row_marks.iter().any(|m| m.rti == rti),
                        security: &q.rte(rti).security_quals,
                        qual_level: super::qual_level(&q.rtable),
                        phv_quals: self.phv_quals.get(&rti).cloned().unwrap_or_default(),
                        advice: self.scan_advice(rti, *relid),
                    };
                    (rti, sr)
                })
                .collect();
            // partitionwise join: its partitioned tables, their
            // partitions' paths and positions
            // (LATERAL references only of partitioned tables' TABLESAMPLEs
            // or lateral PlaceHolderVars to partitioned tables)
            let part = |r: usize| matches!(q.rte(r).kind, RteKind::Relation { relkind: b'p', .. });
            let lateral_ok = (lateral.iter()).all(|(&r, refs)| {
                part(r)
                    && (q.rte(r).tablesample.is_some()
                        || !self.phv_lateral(r).is_empty()
                        || super::join_phv_lateral(q, r))
                    && refs.iter().all(|&x| part(x))
            });
            let pw = match env.enable.partitionwise_join && lateral_ok {
                true => self.pw_setup(&srels, &param_inh, &mut plans, &mut scanrels, &lparams)?,
                false => None,
            };
            let lat = (
                &lateral,
                &lparams,
                &direct,
                &const_ecs[..],
                &phvs[..],
                &lat_quals[..],
                &info.kept,
            );
            // (eager aggregation's setup over each position's partitions)
            let with_eager = |mut k: partwise::Kid| {
                k.set_eager(eager_setup.as_ref());
                k
            };
            if let Some(setup) = &pw {
                kids = (0..setup.nparts)
                    .map(|i| partwise::Kid::new(setup, i, &clauses, &members, &req, lat))
                    .chain((setup.extra.iter()).map(|m| {
                        partwise::Kid::with_map(setup, m.clone(), &clauses, &members, &req, lat)
                    }))
                    .map(with_eager)
                    .collect();
            }
            let pruning = env.enable.partition_pruning;
            let inh_rels: HashMap<usize, InhRel> = (param_inh.iter())
                .filter_map(|(&rti, (scans, quals))| {
                    let (relid, relkind) = match q.rte(rti).kind {
                        RteKind::Relation { relid, relkind, .. } => (relid, relkind),
                        // a UNION ALL appendrel
                        RteKind::Subquery(_) => (0, 0),
                        _ => return None,
                    };
                    let members = (self.inh[&rti].iter())
                        // (a foreign member: no parameterized paths, unless
                        // its wrapper makes them)
                        .map(|c| match scans.iter().find(|m| m.c.rti == c.rti) {
                            Some(m)
                                if m.foreign.is_none()
                                    || crate::fdw::param_paths(cat, m.c.relid) =>
                            {
                                (m.c.clone(), Some(m.scanrel(self)))
                            }
                            _ => (c.clone(), None),
                        })
                        .collect();
                    let ir = InhRel {
                        members,
                        quals,
                        relid,
                        pruning: pruning && relkind == b'p',
                    };
                    Some((rti, ir))
                })
                .collect();
            // a sub-partitioned partition's parameterized Appends
            // (add_paths_to_append_rel of a partitioned child rel): its
            // leaves' scans
            let mut inh_rels = inh_rels;
            for (&rti, b) in pw.iter().flat_map(|s| &s.rels) {
                let Some(leaves) = &b.leaves else { continue };
                let members: Option<Vec<_>> = (leaves.iter())
                    .map(|l| {
                        let m = (param_inh.values())
                            .flat_map(|(scans, _)| scans)
                            .find(|m| m.c.rti == l.rti)
                            .filter(|m| m.foreign.is_none())?;
                        Some((l.clone(), Some(m.scanrel(self))))
                    })
                    .collect();
                let RteKind::Relation { relid, .. } = q.rte(rti).kind else {
                    continue;
                };
                if let Some(members) = members {
                    let ir = InhRel {
                        members,
                        quals: &[],
                        relid,
                        pruning: false,
                    };
                    inh_rels.insert(rti, ir);
                }
            }
            let mut est = Estimator::new(cat, env.cluster, env.cp);
            est.spc_costs = env.spc_costs.clone();
            est.expr_stats_denied = &env.expr_stats_denied;
            est.fdw = env.fdw.clone();
            for (&r, qs) in &self.phv_quals {
                for q in qs {
                    walk_expr(q, 0, &mut |e, _| {
                        if let Expr::Param(p) = e
                            && p.paramkind == ParamKind::Exec
                        {
                            est.phv_params.insert(p.paramid, r);
                        }
                        true
                    });
                }
            }
            for (id, e) in lparams.values().flatten() {
                if let Expr::Var(v) = e
                    && v.varattno >= PHV_ATTNO
                {
                    let mut x = e.clone();
                    expand_phvs(&mut x, &q.placeholders);
                    if let Expr::Const(_) = cost::strip(&x) {
                        est.phv_consts.insert(*id, cost::strip(&x).clone());
                    }
                }
            }
            // (PlaceHolderVars are transparent for statistics:
            // examine_variable's strip_all_phvs_deep)
            for p in &phvs {
                if let Expr::Var(v) = cost::strip(&p.2)
                    && v.varlevelsup == 0
                {
                    est.phv_vars.insert((p.0, p.1), v.clone());
                }
            }
            est.ctes = (g.ctes.iter().enumerate())
                .map(|(i, c)| Some((c.as_ref()?, g.cte_info.get(i)?.1)))
                .collect();
            est.reltargets = g.done_levels.iter().map(|l| &l.reltarget).collect();
            est.group_keys = g.done_levels.iter().map(|l| l.group_keys).collect();
            est.reltarget_cur = Some(&self.upper_needed);
            est.members = g.done_levels.iter().map(|l| &l.members).collect();
            est.members_cur = Some(&self.members);
            est.or_sels = g.done_levels.iter().map(|l| &l.or_sels).collect();
            est.or_sels_cur = Some(&self.or_sels);
            let hashop: Vec<bool> = clauses.iter().map(|c| hashable_op(cat, c)).collect();
            let pvars = RefCell::default();
            let next_param = Cell::new(g.nparams);
            let const_classes: Vec<_> = (self.group_ecs.iter())
                .filter(|(ms, _, _)| ms.iter().any(|m| !m.has_vars()))
                .cloned()
                .collect();
            let jadv = (!env.planner_hooks.is_empty()).then(|| {
                crate::modules::planning_level(self.cat, q, self.g.plan_name(), &self.inh)
            });
            let mut pass = 0;
            loop {
                let mut solver = Solver {
                    attr_needed: &self.attr_needed,
                    scan_only: &self.scan_only,
                    est: &est,
                    plans: &plans,
                    clauses: &clauses,
                    hashop: hashop.clone(),
                    mclause: mclause.clone(),
                    cmerge: cmerge.clone(),
                    members: &members,
                    ec: &info,
                    joinclauses: joinclauses.clone(),
                    query: Vec::new(),
                    unordered: Vec::new(),
                    qp: Vec::new(),
                    en: env.enable,
                    env,
                    jadv: jadv.as_ref(),
                    epq: matches!(q.command_type, CmdType::Update | CmdType::Delete)
                        || !q.row_marks.is_empty(),
                    scanrels: &scanrels,
                    inh_rels: &inh_rels,
                    ppaths: RefCell::default(),
                    pvars: &pvars,
                    next_param: &next_param,
                    semi_unique: RefCell::default(),
                    lateral: &lateral,
                    direct: &direct,
                    const_ecs: &const_ecs,
                    const_classes: &const_classes,
                    lparams: &lparams,
                    lkeys: &self.phv_keys,
                    phvs: &phvs,
                    placeholders: &q.placeholders,
                    virt: &virt,
                    distinct: &distinct,
                    req: &req,
                    top_partial: RefCell::default(),
                    outer_prels: RefCell::default(),
                    semi_on: RefCell::default(),
                    top_param: RefCell::default(),
                    scoped: &scoped,
                    restricted: RefCell::default(),
                    eager: eager_setup.as_ref(),
                    top_grouped: RefCell::default(),
                    limit: match (q.limit_count.is_some() || q.limit_offset.is_some())
                        .then(|| cost::limit_args(q.limit_offset.as_ref(), q.limit_count.as_ref()))
                    {
                        Some(l) if l.1.is_some() => Some(l),
                        Some(_) => None,
                        None => self.limit_hint,
                    },
                    kids: Vec::new(),
                    pw: pw.as_ref(),
                    kid: None,
                    top_pw: RefCell::default(),
                    top_fdw: RefCell::default(),
                    lat_quals: &lat_quals,
                    pairs: &pairs,
                    nrtable: q.rtable.len(),
                    joininfo: RefCell::default(),
                    unneeded: RefCell::default(),
                    ec_made: &ec_made,
                    sel_cache: RefCell::default(),
                    scansel_cache: RefCell::default(),
                    bucket_cache: RefCell::default(),
                    jpk_cache: RefCell::default(),
                    safe_cache: RefCell::default(),
                    clause_safe: RefCell::default(),
                    hashable: RefCell::default(),
                    kid_param: RefCell::default(),
                };
                // (pathkey_is_redundant: a key equated to a constant)
                solver.query = (order.iter())
                    .filter(|pk| {
                        !const_classes.iter().any(|(ms, fams, c)| {
                            fams.contains(&pk.opfamily)
                                && *c == pk.collation
                                && ms.iter().any(|m| same_member(m, &pk.expr))
                        })
                    })
                    .map(|pk| {
                        let k = members.find(&pk.expr)?;
                        Some(Pk {
                            vars: solver.closure(&[k], None, pk.opfamily, pk.collation).into(),
                            opfamily: pk.opfamily,
                            coll: pk.collation,
                            reverse: pk.reverse,
                            nulls_first: pk.nulls_first,
                        })
                    })
                    .collect::<Option<_>>()
                    .unwrap_or_default();
                drop_redundant(&mut solver.query);
                let pks = |keys: &[super::indxpath::PathKey]| -> Option<Vec<Pk>> {
                    (keys.iter())
                        .map(|pk| {
                            let k = members.find(&pk.expr)?;
                            Some(Pk {
                                vars: solver.closure(&[k], None, pk.opfamily, pk.collation).into(),
                                opfamily: pk.opfamily,
                                coll: pk.collation,
                                reverse: pk.reverse,
                                nulls_first: pk.nulls_first,
                            })
                        })
                        .collect::<Option<Vec<Pk>>>()
                        .map(|mut v| {
                            drop_redundant(&mut v);
                            v
                        })
                };
                let unordered = (upper.iter())
                    .map(|set| pks(set).unwrap_or_default())
                    .collect();
                let qp = if solver.query.is_empty() {
                    pks(&upper_qp).unwrap_or_default()
                } else {
                    solver.query.clone()
                };
                (solver.unordered, solver.qp) = (unordered, qp);
                solver.kids = kids.iter().chain(&kids2).map(|k| solver.kid(k)).collect();
                let paths = solver.solve_in(&top, true)?;
                // merged positions first met: search again with their solvers
                let want = solver.pw.map(|s| s.want.take()).unwrap_or_default();
                if !want.is_empty() && pass < 4 {
                    drop(solver);
                    pass += 1;
                    kids2.extend((want.into_iter()).map(|m| {
                        let setup = pw.as_ref().expect("partitionwise");
                        with_eager(partwise::Kid::with_map(
                            setup, m, &clauses, &members, &req, lat,
                        ))
                    }));
                    pvars.borrow_mut().clear();
                    *ec_made.borrow_mut() = EcMade {
                        index: index_made.clone(),
                        ..EcMade::default()
                    };
                    pairs.borrow_mut().clear();
                    next_param.set(g.nparams);
                    continue;
                }
                partial = (solver.top_partial.take().first()).map(|p| p.shape.clone());
                // the top join's foreign path, even where it isn't kept
                // (the grouping's GetForeignUpperPaths reads the join
                // relation's fdw_private)
                fdw_top = solver.top_fdw.take();
                pw_top = solver.pw_input();
                // window functions with no window ORDER BY / PARTITION BY:
                // every path goes up (create_window_paths, as
                // pathkeys_count_contained_in(NIL, ..) holds for all), the
                // WindowAgg's startup decides under a LIMIT
                let win_all = upper.is_empty()
                    && q.has_window_funcs
                    && !(q.has_aggs || !q.group_clause.is_empty() || q.having_qual.is_some());
                let grouped_top = solver.top_grouped.take();
                break if upper.is_empty() && !win_all {
                    let (best, n) = solver.ordered(&paths, width);
                    // (all ORDER BY keys, else how many of `order`'s: the
                    // pathkeys match them one to one unless some dropped)
                    let all = !solver.query.is_empty() && n == solver.query.len();
                    let n = if solver.query.len() == order.len() {
                        n
                    } else {
                        0
                    };
                    (best, (all, n), solver.next_param.get())
                } else {
                    // every path goes up, cheapest total first, its pathkeys
                    // as the upper query's (add_paths_to_grouping_rel)
                    let ci = cheapest_of(&paths, false);
                    let wanted: Vec<&super::indxpath::PathKey> = upper.iter().flatten().collect();
                    let upper_keys = |p: &Path| -> Vec<super::indxpath::PathKey> {
                        (p.pathkeys.iter())
                            .map_while(|pk| {
                                wanted
                                    .iter()
                                    .find(|w| {
                                        w.opfamily == pk.opfamily
                                            && w.collation == pk.coll
                                            && w.reverse == pk.reverse
                                            && w.nulls_first == pk.nulls_first
                                            && members
                                                .find(&w.expr)
                                                .is_some_and(|k| pk.vars.contains(&k))
                                    })
                                    .map(|w| (*w).clone())
                            })
                            .collect()
                    };
                    for (i, p) in paths.iter().enumerate() {
                        if i != ci && p.pathkeys.is_empty() && !win_all {
                            continue;
                        }
                        let at = if i == ci { 0 } else { alts.len() };
                        alts.insert(at, (p.shape.clone(), upper_keys(p)));
                    }
                    if let Some((.., gs)) = &pw_top {
                        for (i, ps) in gs {
                            let mut alts = Vec::new();
                            if !ps.is_empty() {
                                let gi = cheapest_of(ps, false);
                                for (j, p) in ps.iter().enumerate() {
                                    let at = if j == gi { 0 } else { alts.len() };
                                    alts.insert(at, (p.shape.clone(), upper_keys(p)));
                                }
                            }
                            pw_eager.push((i.clone(), alts));
                        }
                    }
                    // the grouped paths (eager aggregation), cheapest first
                    if !grouped_top.is_empty() {
                        let gi = cheapest_of(&grouped_top, false);
                        for (i, p) in grouped_top.iter().enumerate() {
                            let at = if i == gi { 0 } else { eager_alts.len() };
                            eager_alts.insert(at, (p.shape.clone(), upper_keys(p)));
                        }
                    }
                    (paths[ci].clone(), (false, 0), solver.next_param.get())
                };
            }
        };
        kids.append(&mut kids2);
        self.g.nparams = nparams;
        // (EXPLAIN finds a join's relations by the tables it scans: an
        // inheritance parent's members' too)
        let inh = &self.inh;
        let expand = |s: Relids| {
            let mut out = s.clone();
            let mut todo: Vec<usize> = s.into_iter().collect();
            while let Some(r) = todo.pop() {
                for c in inh.get(&r).into_iter().flatten() {
                    if out.insert(c.rti) {
                        todo.push(c.rti);
                    }
                }
            }
            out
        };
        let jo = &mut self.join_order;
        (jo.pairs).extend(
            pairs
                .into_inner()
                .into_iter()
                .map(|(a, b)| (bset(&expand(a)), bset(&expand(b)))),
        );
        (jo.phv_at).extend(phvs.iter().map(|p| ((p.0, p.1), bset(&p.3))));
        self.presorted = sorted.0;
        // (partly sorted: an incremental sort's presorted keys)
        if !sorted.0 && sorted.1 > 0 {
            self.scan_order = self.clauses_of(&order[..sorted.1]);
        }
        // (check_index_predicates runs for these)
        let partial_idx: Relids = (srels.iter().copied())
            .filter(|&r| {
                let relid = self.q.rte_relid(r);
                relid != 0 && cat.indexes_of(relid).any(|i| i.indpred.is_some())
            })
            .collect();
        // apply_scanjoin_target_to_paths: the top join relation's target
        // is the final target list's (its Vars, for a foreign join's
        // columns)
        let q = self.q;
        let mut top_order: Vec<(usize, i16)> = Vec::new();
        if !q.has_aggs
            && q.group_clause.is_empty()
            && q.grouping_sets.is_empty()
            && q.having_qual.is_none()
            && !q.has_window_funcs
        {
            for t in &q.target_list {
                // (a whole row: a foreign join's whole-row column)
                if let Some(r) = foreign_whole_row(cat, q, &t.expr) {
                    top_order.push((r, 0));
                    continue;
                }
                for v in t.expr.vars() {
                    let k = (v.varno, v.varattno);
                    if v.varlevelsup == 0 && srels.contains(&v.varno) && !top_order.contains(&k) {
                        top_order.push(k);
                    }
                }
            }
        }
        let top_rels: Relids = srels.iter().copied().collect();
        let next_param = Cell::new(nparams);
        let (pending, bpvars) = (RefCell::default(), RefCell::default());
        let rels: HashMap<usize, (Oid, bool)> = (self.q.rtable.iter().enumerate())
            .filter_map(|(i, rte)| match rte.kind {
                RteKind::Relation { relid, inh, .. } => {
                    Some((i + 1, (relid, inh && self.inh.contains_key(&(i + 1)))))
                }
                _ => None,
            })
            .collect();
        let b = Builder {
            kid: None,
            rels: &rels,
            next_param: &next_param,
            partial: &partial_idx,
            cat,
            plans: &plans,
            clauses: &clauses,
            kept: &info.kept,
            members: &members,
            ec: &info,
            lparams: &lparams,
            inh: &self.inh,
            phvs: &phvs,
            phv_only: &self.phv_only,
            scan_only: &self.scan_only,
            kids: &kids,
            pending: &pending,
            pvars: &bpvars,
            ec_made: &ec_made,
            join_order: &self.join_order,
            attr_needed: &self.attr_needed,
            reltarget: &self.upper_needed,
            top: (&top_rels, &top_order),
            scoped: &scoped,
        };
        self.join_inputs = (alts.iter())
            .map(|(shape, keys)| (b.build(shape), keys.clone()))
            .collect();
        self.eager_inputs = (eager_alts.iter())
            .map(|(shape, keys)| (b.build(shape), keys.clone()))
            .collect();
        // the cheapest partial path, for partial aggregation
        self.partial = partial.map(|s| b.build(&s));
        self.fdw_input = (fdw_top.and_then(|f| Some((f.est?, f))))
            .map(|(e, f)| b.build(&Shape::Foreign(Rc::new(f), top_rels.clone(), e)));
        self.pw_input = pw_top.map(|(s, keys, colls, _)| {
            let eager = (pw_eager.iter())
                .map(|(i, alts)| {
                    (alts.iter())
                        .map(|(shape, keys)| (b.pw_child(i, shape), keys.clone()))
                        .collect()
                })
                .collect();
            (b.build(&s), keys, colls, eager)
        });
        let plan = b.build(&best.shape);
        self.g.nparams = next_param.get();
        Ok(plan)
    }
}

/// The inner join clauses and outer joins' ON clauses of a problem.
/// The inner join clauses under `p`, each with the relations it can't
/// restrict (an outer join's, or a LEFT join's nullable side, below it).
fn or_candidates(p: &Problem, out: &mut Vec<(usize, Relids)>) {
    let mut nullable = Relids::new();
    for sj in &p.ojs {
        nullable.extend(&sj.syn_r);
    }
    for it in &p.items {
        match it {
            Item::Outer(o) => {
                item_rels(it, &mut nullable);
                or_candidates(&o.left, out);
                or_candidates(&o.right, out);
            }
            Item::Semi(sj) => {
                item_rels(it, &mut nullable);
                or_candidates(&sj.right, out);
            }
            Item::Sub(sp) => {
                nullable.extend(sp.ojs.iter().flat_map(|sj| sj.syn_r.iter().copied()));
                nullable_rels(sp, &mut nullable);
                or_candidates(sp, out);
            }
            Item::Rel(_) => {}
        }
    }
    out.extend(p.clauses.iter().map(|&c| (c, nullable.clone())));
}

/// orclauses.c `extract_or_clause`: the OR of each arm's restrictions of
/// relation `r` (a nested OR's own), if every arm has one.
fn extract_or_clause(cat: &catalog::CatalogSnapshot, e: &Expr, r: usize) -> Option<Expr> {
    use parser::ast::BoolExprType;
    let is_or = |e: &Expr| matches!(e, Expr::Bool(b) if b.boolop == BoolExprType::Or);
    let Expr::Bool(b) = e else { return None };
    let mut list = Vec::new();
    for arm in &b.args {
        let conj: Vec<&Expr> = match arm {
            Expr::Bool(a) if a.boolop == BoolExprType::And => a.args.iter().collect(),
            _ => vec![arm],
        };
        let mut subs = Vec::new();
        for c in conj {
            if is_or(c) {
                subs.extend(extract_or_clause(cat, c, r));
            } else if varnos(c) == Relids::from([r])
                && !func_volatility(cat, c, b'v')
                && !equivclass::has_sub(c)
            {
                // is_safe_restriction_clause_for
                subs.push(c.clone());
            }
        }
        if subs.is_empty() {
            return None;
        }
        match super::sublinks::and_of(subs) {
            Expr::Bool(o) if o.boolop == BoolExprType::Or => list.extend(o.args),
            s => list.push(s),
        }
    }
    Some(Expr::Bool(BoolExpr {
        boolop: BoolExprType::Or,
        args: list,
        location: Loc(-1),
    }))
}

/// The set-aside outer-join clauses come back after the others, LEFT
/// ones with the outer operand on the left first, then the other LEFT
/// ones, then FULL ones (matches equivclass.c
/// reconsider_outer_join_clauses: "any remaining clauses have to be
/// thrown back").
fn throw_back_order(p: &mut Problem, oj: &[OjClause]) {
    let key = |c: &usize| {
        oj.iter()
            .find_map(|o| match *o {
                OjClause::Left {
                    c: x, outer_left, ..
                } if x == *c => Some(if outer_left { 1 } else { 2 }),
                OjClause::Full { c: x, .. } if x == *c => Some(3),
                _ => None,
            })
            .unwrap_or(0)
    };
    for it in &mut p.items {
        match it {
            Item::Rel(_) => {}
            Item::Outer(o) => {
                o.on.sort_by_key(key);
                throw_back_order(&mut o.left, oj);
                throw_back_order(&mut o.right, oj);
            }
            Item::Semi(s) => throw_back_order(&mut s.right, oj),
            Item::Sub(sp) => throw_back_order(sp, oj),
        }
    }
}

fn join_clauses(p: &Problem, inner: &mut Vec<usize>, on: &mut Vec<usize>) {
    inner.extend(&p.clauses);
    for sj in &p.ojs {
        on.extend(&sj.on);
    }
    for it in &p.items {
        match it {
            Item::Outer(o) => {
                join_clauses(&o.left, inner, on);
                join_clauses(&o.right, inner, on);
                on.extend(&o.on);
            }
            // a semi join's quals make equivalence classes, an anti join's
            // don't
            Item::Semi(sj) => {
                join_clauses(&sj.right, inner, on);
                if sj.jointype == JoinType::Semi {
                    inner.extend(&sj.on);
                } else {
                    on.extend(&sj.on);
                }
            }
            Item::Sub(sp) => join_clauses(sp, inner, on),
            Item::Rel(_) => {}
        }
    }
}

/// `BTREE_AM_OID`, `BTEqualStrategyNumber`, `BTORDER_PROC`.
const BTREE_AM_OID: Oid = 403;
const BT_EQUAL: i16 = 3;
const BTORDER_PROC: i16 = 1;
const HASH_AM_OID: Oid = 405;
/// `varno` of a unique-ified semi join RHS's projected expression keys.
const UNIQUE_KEY_VARNO: usize = usize::MAX / 2 - 3;

/// A clause a merge join can use (`check_mergejoinable`): `a = b` by an
/// operator in a btree opfamily whose comparison functions we can run,
/// its sides reading different relations of this level, nothing
/// volatile. Its sides become `members`.
fn merge_clause(
    cat: &catalog::CatalogSnapshot,
    c: &Expr,
    members: &mut Members,
) -> Option<MClause> {
    let (o, (oprleft, oprright), family) = merge_op(cat, c)?;
    let side = |e: &Expr| {
        let vs = e.vars();
        (!vs.is_empty() && vs.iter().all(|v| v.varlevelsup == 0)).then(|| varnos(e))
    };
    let (l, r) = (side(&o.args[0])?, side(&o.args[1])?);
    if !l.is_disjoint(&r) {
        return None;
    }
    Some(MClause {
        l: members.add(&o.args[0], oprleft),
        r: members.add(&o.args[1], oprright),
        family,
        coll: o.inputcollid,
    })
}

/// A merge-joinable join clause whose other side is variable-free (a
/// constant from a pulled-up subquery, stock's PlaceHolderVar): the side
/// with Vars and the family. `check_mergejoinable` sets its
/// `mergeopfamilies` all the same, so it makes that side's order useful
/// (postgres_fdw.c get_useful_ecs_for_relation, pathkeys_useful_for_merging);
/// no merge join uses it here.
fn const_merge_side<'e>(
    cat: &catalog::CatalogSnapshot,
    c: &'e Expr,
) -> Option<(&'e Expr, Oid, Oid)> {
    let (o, (oprleft, oprright), family) = merge_op(cat, c)?;
    let (l, r) = (&o.args[0], &o.args[1]);
    match (!l.has_vars(), !r.has_vars()) {
        (true, false) => Some((r, oprright, family)),
        (false, true) => Some((l, oprleft, family)),
        _ => None,
    }
}

/// `check_mergejoinable`: `c` is a non-volatile binary operator clause
/// whose operator can merge, with a btree equality family whose
/// comparison we can run.
fn merge_op<'e>(
    cat: &catalog::CatalogSnapshot,
    c: &'e Expr,
) -> Option<(&'e crate::nodes::OpExpr, (Oid, Oid), Oid)> {
    let Expr::Op(o) = c else { return None };
    if o.kind != OpKind::Op || o.args.len() != 2 || func_volatility(cat, c, b'v') {
        return None;
    }
    let op = cat.oper(o.opno).filter(|op| op.oprcanmerge)?;
    let family = cat
        .amops_of(o.opno)
        .filter(|a| a.amopmethod == BTREE_AM_OID && a.amopstrategy == BT_EQUAL)
        .map(|a| a.amopfamily)
        .min()?;
    let runs = |a: Oid, b: Oid| {
        cat.amproc(family, a, b, BTORDER_PROC)
            .is_some_and(|p| crate::exec::expr::function_support(cat, p.amproc).is_ok())
    };
    // (the sides' own sort support isn't checked: like stock, a Sort
    // lacking it fails when it runs, EXPLAIN shows the plan)
    if !runs(op.oprleft, op.oprright) {
        return None;
    }
    Some((o, (op.oprleft, op.oprright), family))
}

/// An `a op b` clause a hash join can use (`check_hashjoinable`): `op`
/// has hash support we can run and nothing is volatile.
fn hashable_op(cat: &catalog::CatalogSnapshot, c: &Expr) -> bool {
    let Expr::Op(o) = c else { return false };
    o.kind == OpKind::Op
        && o.args.len() == 2
        && (!POLYMORPHIC_EQ.contains(&o.opno) || super::type_hashable(cat, o.args[0].typ()))
        && crate::exec::hashjoin::hash_procs(cat, o.opno).is_some_and(|(l, r)| {
            crate::exec::expr::function_support(cat, l).is_ok()
                && crate::exec::expr::function_support(cat, r).is_ok()
        })
        && !func_volatility(cat, c, b'v')
}

/// `c` with its arguments swapped (`commute_op_clause`).
/// Column `attno` of table `relid` is a key column of a valid,
/// non-partial index with an operator family of `families`
/// (`ec_member_matches_indexcol`, plain columns only).
fn indexed_col(cat: &catalog::CatalogSnapshot, relid: Oid, attno: i16, families: &[Oid]) -> bool {
    cat.indexes_of(relid).any(|i| {
        cat.index(i.indexrelid).is_some_and(|ind| {
            ind.indisvalid
                && ind.indpred.is_none()
                && (0..ind.indnkeyatts as usize).any(|j| {
                    ind.indkey.get(j) == Some(&attno)
                        && (ind.indclass.get(j))
                            .and_then(|&oc| cat.opclass(oc))
                            .is_some_and(|o| families.contains(&o.opcfamily))
                })
        })
    })
}

fn commute(cat: &catalog::CatalogSnapshot, c: &Expr) -> Expr {
    let mut e = c.clone();
    if let Expr::Op(o) = &mut e
        && let Some(com) = cat.oper(o.opno).map(|op| op.oprcom)
        // no commutator: as written (a cross-type EC clause stock
        // can't build the other way round, generate_join_implied_equalities_broken)
        && com != 0
    {
        o.opno = com;
        o.opfuncid = cat.oper(com).map_or(0, |op| op.oprcode);
        o.args.swap(0, 1);
    }
    e
}

/// The join search's equivalence classes and the join clauses they can
/// make.
#[derive(Default)]
struct EcInfo {
    ecs: Vec<Ec>,
    /// Each class's members.
    keys: Vec<Vec<VarKey>>,
    /// The join clause of two members (either order) of a class.
    pair: HashMap<(usize, VarKey, VarKey), usize>,
    /// The class of a made join clause.
    of: HashMap<usize, usize>,
    /// The two members a made join clause equates.
    ems: HashMap<usize, (VarKey, VarKey)>,
    /// The source clauses equating a made join clause's two members, as
    /// written (a join's new member reuses one: create_join_clause
    /// with no parent class finds it in `ec_sources`).
    kept: HashMap<usize, Expr>,
    /// The foreign keys the join quals match (class indexes).
    fks: Vec<Fk<usize>>,
    /// The first class with a member by (member, family, collation).
    class: HashMap<(VarKey, Oid, Oid), usize>,
}

impl EcInfo {
    /// The Vars equal to `seed` in a relation of `rels` by `family`: the
    /// equivalence class members there, in class order.
    fn closure(
        &self,
        members: &Members,
        seed: &[VarKey],
        rels: Option<&Relids>,
        family: Oid,
        coll: Oid,
    ) -> Vec<VarKey> {
        let mut out: Vec<VarKey> = Vec::new();
        for &v in seed {
            match self.class.get(&(v, family, coll)).copied() {
                Some(k) => {
                    for &m in &self.keys[k] {
                        let inside = rels.is_none_or(|r| members.0[m].relids.is_subset(r));
                        if (inside || m == v) && !out.contains(&m) {
                            out.push(m);
                        }
                    }
                }
                None if !out.contains(&v) => out.push(v),
                None => {}
            }
        }
        out
    }

    /// `generate_join_implied_equalities_normal`'s new members: the
    /// members of class `k` computable only at the join of `outer` and
    /// `inner` (reading both), each equal to the next and the last to
    /// the first old member. These clauses are not redundant: none of
    /// them is made by a lower join or scan.
    fn new_member_clauses(
        &self,
        members: &Members,
        k: usize,
        outer: &Relids,
        inner: &Relids,
    ) -> Vec<usize> {
        let rels = |m: VarKey| &members.0[m].relids;
        let join = outer | inner;
        let keys = &self.keys[k];
        let mut chain: Vec<VarKey> = (keys.iter().copied())
            .filter(|&m| {
                rels(m).is_subset(&join) && !rels(m).is_subset(outer) && !rels(m).is_subset(inner)
            })
            .collect();
        if chain.is_empty() {
            return Vec::new();
        }
        // matches equivclass.c generate_join_implied_equalities_normal:
        // the first outer member, else the first inner one
        let old = (keys.iter().find(|&&m| rels(m).is_subset(outer)))
            .or_else(|| keys.iter().find(|&&m| rels(m).is_subset(inner)));
        chain.extend(old);
        // (base_clauses made the class broken if a pair has no operator)
        (chain.windows(2))
            .filter_map(|w| self.pair.get(&(k, w[0], w[1])).copied())
            .collect()
    }

    /// `generate_join_implied_equalities_normal`: the join clause of class
    /// `k` between the members `outer` and `inner` can use (Vars and
    /// hashable operators first), if both have one.
    fn join_clause(
        &self,
        hashop: &[bool],
        members: &Members,
        k: usize,
        outer: impl Fn(VarKey) -> bool,
        inner: impl Fn(VarKey) -> bool,
    ) -> Option<usize> {
        let isvar = |m: VarKey| matches!(cost::strip(&members.0[m].expr), Expr::Var(_));
        let (mut best, mut score) = (None, -1);
        for &x in self.keys[k].iter().filter(|&&x| outer(x)) {
            for &y in self.keys[k].iter().filter(|&&y| inner(y)) {
                let Some(&c) = self.pair.get(&(k, x, y)) else {
                    continue;
                };
                let sc = isvar(x) as i32 + isvar(y) as i32 + hashop[c] as i32;
                if sc > score {
                    (best, score) = (Some(c), sc);
                    if sc == 3 {
                        return best;
                    }
                }
            }
        }
        best
    }
}

/// The relations a plan shape reads.
/// The join clauses the parameterized scans in `s` enforce
/// (`get_param_path_clause_serials`).
fn param_clauses(s: &Shape, out: &mut Vec<usize>) {
    match s {
        Shape::Param(_, pp) => out.extend(&pp.clauses),
        Shape::Join { outer, inner, .. } => {
            param_clauses(outer, out);
            param_clauses(inner, out);
        }
        Shape::Memo(c, _) | Shape::Unique { child: c, .. } => param_clauses(c, out),
        _ => {}
    }
}

fn shape_rels(s: &Shape) -> Relids {
    match s {
        Shape::Rel(r, _) | Shape::Param(r, _) => Relids::from([*r]),
        Shape::Dummy(c, _)
        | Shape::Gate(c, _)
        | Shape::Unique { child: c, .. }
        | Shape::Memo(c, _)
        | Shape::Gather { child: c, .. }
        | Shape::PartialAgg { child: c, .. } => shape_rels(c),
        Shape::Join { outer, inner, .. } => &shape_rels(outer) | &shape_rels(inner),
        Shape::PwAppend(_, r, _) | Shape::Foreign(_, r, _) => r.clone(),
    }
}

/// [`Solver::fdw_first`]: whether a foreign table `t` whose wrapper
/// makes parameterized paths made the join clause of class `k` (of
/// `ecs`) to relation `x` with its own member first.
fn fdw_made_first(ecs: &[Ec], t: usize, k: usize, x: usize) -> bool {
    let own = super::equivclass::Relids::from_iter([t]);
    let mut covered: Vec<&super::equivclass::Relids> = Vec::new();
    for (k2, ec) in ecs.iter().enumerate() {
        if ec.has_const() || !ec.members.iter().any(|m| m.relids == own) {
            continue;
        }
        if k2 == k {
            return !covered.iter().any(|c| c.contains(&x));
        }
        covered.extend(
            (ec.members.iter())
                .map(|m| &m.relids)
                .filter(|rs| !rs.is_empty() && rs.is_disjoint(&own)),
        );
    }
    true
}

/// The class-made clauses an index's paths make before any join
/// (`generate_implied_equalities_for_column` from
/// `match_eclass_clauses_to_index`, tables in range table order): the
/// clause's table whose index column is its member, first.
// matches src/backend/optimizer/path/equivclass.c generate_implied_equalities_for_column
fn index_made(
    cat: &catalog::CatalogSnapshot,
    q: &Query,
    info: &EcInfo,
    clauses: &[Expr],
    lateral: &HashMap<usize, Relids>,
) -> HashMap<usize, bool> {
    let col = |e: &Expr| match cost::strip(e) {
        Expr::Var(v) if v.varlevelsup == 0 && v.varattno > 0 && v.varnullingrels.is_empty() => {
            Some((v.varno, v.varattno))
        }
        _ => None,
    };
    let indexed = |(r, a): (usize, i16), ec: &equivclass::Ec| {
        let RteKind::Relation { relid, .. } = q.rte(r).kind else {
            return false;
        };
        cat.indexes_of(relid).any(|ind| {
            ind.indisvalid
                && ind.indpred.is_none()
                && (0..ind.indnkeyatts as usize).any(|i| {
                    ind.indkey.get(i) == Some(&a)
                        && (cat.opclass(ind.indclass[i]))
                            .is_some_and(|o| ec.families.contains(&o.opcfamily))
                        && (ind.indcollation.get(i)).is_none_or(|&c| c == 0 || c == ec.coll)
                })
        })
    };
    // (an index's table makes no clause to a relation reading it laterally)
    let reads = |x: usize, y: usize| lateral.get(&x).is_some_and(|l| l.contains(&y));
    let semi_rhs = analyzejoins::semijoin_distinct_rhs(cat, q);
    // (a foreign table's parameterized paths: postgresGetForeignPaths,
    // its own member first or the outer one's, Solver::fdw_first)
    let fdw = |r: usize| {
        matches!(q.rte(r).kind, RteKind::Relation { relid, .. }
            if crate::fdw::param_paths(cat, relid))
    };
    let mut out = HashMap::default();
    for (&c, &k) in &info.of {
        let Expr::Op(op) = &clauses[c] else { continue };
        let (Some(l), Some(r)) = (col(&op.args[0]), col(&op.args[1])) else {
            // (an expression member: only a wrapper's paths make it)
            let one = |e: &Expr| match varnos(e).into_iter().collect::<Vec<_>>()[..] {
                [r] => Some(r),
                _ => None,
            };
            if let (Some(a), Some(b)) = (one(&op.args[0]), one(&op.args[1]))
                && a != b
            {
                let (x, y) = (a.min(b), a.max(b));
                if fdw(x) && !reads(y, x) {
                    out.insert(c, fdw_made_first(&info.ecs, x, k, y) == (x == a));
                } else if fdw(y) && !reads(x, y) {
                    out.insert(c, fdw_made_first(&info.ecs, y, k, x) == (y == a));
                }
            }
            continue;
        };
        let (x, y) = if l.0 <= r.0 { (l, r) } else { (r, l) };
        // (a semi join's distinct-able RHS: reduce_unique_semijoins made it
        // first, the lefthand member first)
        if x.0 != y.0 && (semi_rhs.contains(&x.0) || semi_rhs.contains(&y.0)) {
            out.insert(c, !semi_rhs.contains(&l.0));
            continue;
        }
        // (a self-join's: remove_self_joins_one_group made it first, lower
        // relation first)
        let plain = |r: usize| match q.rte(r).kind {
            RteKind::Relation {
                relid,
                relkind: b'r',
                ..
            } if q.rte(r).tablesample.is_none() => Some(relid),
            _ => None,
        };
        // (or check_index_predicates', of a table with a partial index)
        let partial = |r: usize| match q.rte(r).kind {
            RteKind::Relation { relid, .. } => cat.indexes_of(relid).any(|i| i.indpred.is_some()),
            _ => false,
        };
        if x.0 == y.0
            || plain(x.0).is_some() && plain(x.0) == plain(y.0)
            || partial(x.0)
            || partial(y.0)
        {
            continue;
        }
        let ec = &info.ecs[k];
        let made = |t: (usize, i16), o: (usize, i16)| match fdw_made_first(&info.ecs, t.0, k, o.0) {
            true => t == l,
            false => o == l,
        };
        if fdw(x.0) && !reads(y.0, x.0) {
            out.insert(c, made(x, y));
        } else if indexed(x, ec) && !reads(y.0, x.0) {
            out.insert(c, x == l);
        } else if indexed(y, ec) && !reads(x.0, y.0) {
            out.insert(c, y == l);
        } else if fdw(y.0) && !reads(x.0, y.0) {
            out.insert(c, made(y, x));
        }
    }
    out
}

/// Plans of join paths (`create_join_plan`).
struct Builder<'b> {
    cat: &'b catalog::CatalogSnapshot,
    /// The position whose child join it builds (its relations are
    /// partitions).
    kid: Option<&'b partwise::Kid>,
    plans: &'b HashMap<usize, ScanPaths>,
    clauses: &'b [Expr],
    /// [`EcInfo::kept`] over these clauses' relations.
    kept: &'b HashMap<usize, Expr>,
    members: &'b Members,
    ec: &'b EcInfo,
    /// The parameters of the LATERAL relations' scans.
    lparams: &'b HashMap<usize, Vec<(usize, Expr)>>,
    /// The appendrels' members.
    inh: &'b HashMap<usize, Vec<InhChild>>,
    phvs: &'b [JoinPhv],
    /// The columns only `phvs` read above the scans.
    phv_only: &'b super::HashSet<(usize, i16)>,
    /// The columns only their scans' quals read.
    scan_only: &'b super::HashSet<(usize, i16)>,
    /// The partition positions' clauses (partitionwise joins).
    kids: &'b [partwise::Kid],
    /// The relations with a partial index.
    partial: &'b Relids,
    /// The next executor parameter.
    next_param: &'b Cell<usize>,
    /// The nested loop parameters the plans built so far read that no
    /// nested loop supplies yet (`curOuterParams`).
    pending: &'b RefCell<Vec<(usize, Expr)>>,
    /// The parameter of each outer Var a parameterized join's quals read.
    pvars: &'b RefCell<Vec<(Var, usize)>>,
    /// [`EcMade`].
    ec_made: &'b RefCell<EcMade>,
    /// The join relations' column orders.
    join_order: &'b super::JoinOrder,
    /// The plain tables' range table entries: their table, and whether
    /// it has inheritance children here (`rte->inh`).
    rels: &'b HashMap<usize, (Oid, bool)>,
    /// [`super::Level::attr_needed`].
    attr_needed: &'b super::AttrNeeded,
    /// [`super::Level::reltarget`].
    reltarget: &'b HashMap<usize, super::AttSet>,
    /// The level's relations and its final target list's Vars.
    top: (&'b Relids, &'b [(usize, i16)]),
    /// [`JoinSearch::scoped`].
    scoped: &'b [(usize, Relids)],
}

/// The type btree family `fam` sorts `t` as (`em_datatype`: a varchar
/// column's is text, its default opclass's input type).
pub(super) fn family_type(cat: &catalog::CatalogSnapshot, fam: Oid, t: Oid) -> Oid {
    if cat.amop(fam, t, t, 1).is_some() {
        return t;
    }
    (cat.default_opclass(t, crate::analyze::BTREE_AM_OID)
        .ok()
        .flatten())
    .and_then(|o| cat.opclass(o))
    .filter(|c| c.opcfamily == fam)
    .map_or(t, |c| c.opcintype)
}

/// Column `c` is needed above the join of `rels` (`build_joinrel_tlist`);
/// a child join's (`kid`) as its parents' (`attr_needed` is theirs).
fn needed_above(
    attr_needed: &super::AttrNeeded,
    scan_only: &super::HashSet<(usize, i16)>,
    kid: Option<&partwise::Kid>,
    c: &(usize, i16),
    rels: &Relids,
) -> bool {
    if let Some(k) = kid {
        let (pc, prels) = k.parent_col(*c, rels);
        return needed_above(attr_needed, scan_only, None, &pc, &prels);
    }
    !scan_only.contains(c)
        && (attr_needed.get(c)).is_none_or(|at| {
            at.iter()
                .any(|s| s.is_empty() || !s.iter().all(|r| rels.contains(r)))
        })
}

/// Local join path `s` with its foreign join inputs replaced by their
/// local join paths (`GetExistingLocalJoinPath`).
fn epq_shape(s: &Rc<Shape>) -> Rc<Shape> {
    // (a sorted one's sorts: built as such, `as_local`)
    let local = |s: &Rc<Shape>| match &**s {
        Shape::Foreign(fr, relids, est) if fr.epq_sort.is_some() => {
            let pks = fr.epq_sort.clone()?;
            let fr = FdwRel {
                as_local: true,
                ..(**fr).clone()
            };
            Some((
                Rc::new(Shape::Foreign(Rc::new(fr), relids.clone(), *est)),
                pks,
            ))
        }
        Shape::Foreign(fr, ..) => fr.epq.clone(),
        _ => None,
    };
    // (a merge join's side sorted already: no Sort)
    let sorted = |side: Option<(Rc<Shape>, Rc<Vec<Pk>>)>, keys: &Option<Vec<Pk>>| match (side, keys)
    {
        (Some((_, pks)), Some(keys)) => {
            keys.len() <= pks.len() && keys.iter().zip(pks.iter()).all(|(a, b)| same_ec(a, b))
        }
        _ => false,
    };
    match &**s {
        Shape::Join {
            method,
            jointype,
            outer,
            inner,
            conds,
            joinqual,
            qual,
            unique,
            req,
            size,
        } => Rc::new(Shape::Join {
            method: match method.clone() {
                Method::Merge {
                    outer_sort,
                    outer_presorted,
                    inner_sort,
                    mat,
                    strategies,
                } => {
                    let o = sorted(local(outer), &outer_sort);
                    let i = sorted(local(inner), &inner_sort);
                    Method::Merge {
                        outer_sort: if o { None } else { outer_sort },
                        outer_presorted: if o { 0 } else { outer_presorted },
                        inner_sort: if i { None } else { inner_sort },
                        mat,
                        strategies,
                    }
                }
                m => m,
            },
            jointype: *jointype,
            outer: local(outer).map_or_else(|| outer.clone(), |l| l.0),
            inner: local(inner).map_or_else(|| inner.clone(), |l| l.0),
            conds: conds.clone(),
            joinqual: joinqual.clone(),
            qual: qual.clone(),
            unique: *unique,
            req: req.clone(),
            size: *size,
        }),
        _ => s.clone(),
    }
}

/// The foreign table whose whole row target list entry `e` is (a
/// whole-row Var; a `ROW_MARK_COPY` row mark's junk column): its scan
/// returns the row as column 0 (stock's whole-row Var in the reltarget,
/// build_base_rel_tlists), not the columns only the row reads.
pub(super) fn foreign_whole_row(
    cat: &catalog::CatalogSnapshot,
    q: &Query,
    e: &Expr,
) -> Option<usize> {
    let Expr::Row(r) = e else { return None };
    let own = r.args.iter().enumerate().all(|(i, a)| match a {
        Expr::Var(v) => (v.varno, v.varattno as usize, v.varlevelsup) == (r.wholerow.0, i + 1, 0),
        Expr::Const(c) => c.value.is_none(),
        _ => false,
    });
    (r.wholerow.0 > 0
        && r.wholerow.2 == 0
        && own
        && matches!(
            q.rte(r.wholerow.0).kind,
            RteKind::Relation { relkind: b'f', .. }
        )
        && !super::is_inh_parent(cat, &q.rte(r.wholerow.0).kind)
        && q.target_list.iter().any(|t| std::ptr::eq(&t.expr, e)))
    .then_some(r.wholerow.0)
}

/// A PlaceHolderVar a join computes: its Var's `(varno, attno)`, its
/// expression and `ph_eval_at`.
pub(super) type JoinPhv = (usize, i16, Expr, Relids);

/// [`Builder::with_phvs`].
// matches src/backend/optimizer/util/placeholder.c add_placeholders_to_joinrel
pub(super) fn with_phvs(
    join: Plan,
    o: &Relids,
    i: &Relids,
    phvs: &[JoinPhv],
    phv_only: &super::HashSet<(usize, i16)>,
    scan_only: &super::HashSet<(usize, i16)>,
    needed: &dyn Fn(&JoinPhv) -> bool,
) -> Plan {
    let rels = o | i;
    let here: Vec<&JoinPhv> = (phvs.iter())
        .filter(|p| p.3.is_subset(&rels) && !p.3.is_subset(o) && !p.3.is_subset(i))
        .filter(|p| needed(p))
        .collect();
    if here.is_empty() {
        return join;
    }
    let mut layout = Vec::new();
    let mut tlist = Vec::new();
    for (r, a) in join.layout() {
        let reads = |e: &Expr| e.vars().iter().any(|v| (v.varno, v.varattno) == (r, a));
        // (another join PlaceHolderVar's, computed above, stays)
        if scan_only.contains(&(r, a))
            || phv_only.contains(&(r, a))
                && (phvs.iter()).all(|p| !reads(&p.2) || p.3.is_subset(&rels))
        {
            continue;
        }
        layout.push((r, a));
        tlist.push(crate::analyze::var(r, a, 0, -1, 0));
    }
    for p in here {
        layout.push((p.0, p.1));
        tlist.push(p.2.clone());
    }
    Plan::Project {
        tlist,
        layout,
        child: Box::new(join),
    }
}

/// matches pathkeys.c pathkey_is_redundant: a key on a class an earlier
/// key has sorts nothing more.
fn drop_redundant(pks: &mut Vec<Pk>) {
    let mut seen: Vec<Rc<[VarKey]>> = Vec::new();
    pks.retain(|p| {
        let new = !seen.contains(&p.vars);
        seen.push(p.vars.clone());
        new
    });
}

/// `child` with `extra` computed after its columns (a unique-ified semi
/// join RHS's expression keys: columns no Var above reads).
/// The PlaceHolderVars a virtual scan computes (its Result target lists)
/// read the nested loop parameters `params` for other relations' Vars.
fn lateral_phv_params(p: &mut Plan, params: &[(usize, Expr)]) {
    match p {
        Plan::Append { children, .. } => children
            .iter_mut()
            .for_each(|c| lateral_phv_params(c, params)),
        Plan::Result { tlist, .. } | Plan::Project { tlist, .. } => {
            for e in tlist {
                crate::nodes::read::map_vars(e, 0, &mut |v, d| {
                    let var = Expr::Var(v.clone());
                    let (id, _) = params.iter().rev().find(|(_, x)| d == 0 && *x == var)?;
                    Some(Expr::Param(Param {
                        paramkind: ParamKind::Exec,
                        paramid: *id,
                        paramtype: var.typ(),
                        paramtypmod: var.typmod(),
                        paramcollid: var.collation(),
                        location: Loc(-1),
                    }))
                });
            }
        }
        _ => {}
    }
}

/// `child` with `extra` columns appended (their `(varno, attno)` and
/// expressions).
fn project_cols(child: Plan, extra: Vec<((usize, i16), Expr)>) -> Plan {
    if extra.is_empty() {
        return child;
    }
    let (mut tlist, mut layout, child) = match child {
        Plan::Project {
            tlist,
            layout,
            child,
        } => (tlist, layout, child),
        c => {
            let layout = c.layout();
            let tlist = (layout.iter())
                .map(|&(r, a)| crate::analyze::var(r, a, 0, -1, 0))
                .collect();
            (tlist, layout, Box::new(c))
        }
    };
    for (k, e) in extra {
        layout.push(k);
        tlist.push(e);
    }
    Plan::Project {
        tlist,
        layout,
        child,
    }
}

fn project_extra(child: Plan, extra: Vec<Expr>) -> Plan {
    let (mut tlist, mut layout, child) = match child {
        Plan::Project {
            tlist,
            layout,
            child,
        } => (tlist, layout, child),
        c => {
            let layout = c.layout();
            let tlist = (layout.iter())
                .map(|&(r, a)| crate::analyze::var(r, a, 0, -1, 0))
                .collect();
            (tlist, layout, Box::new(c))
        }
    };
    for e in extra {
        layout.push((UNIQUE_KEY_VARNO, layout.len() as i16));
        tlist.push(e);
    }
    Plan::Project {
        tlist,
        layout,
        child,
    }
}

impl Builder<'_> {
    /// A LATERAL VALUES, function or table scan `r` under a nested loop: its
    /// path is parameterized by the outer side, so the join clauses
    /// movable into it go to its quals (`get_baserel_parampathinfo`,
    /// `join_clause_is_movable_into`), the outer columns they read as
    /// parameters (`replace_nestloop_params`). Not a LEFT join's filters.
    #[allow(clippy::too_many_arguments)]
    fn push_lateral_quals(
        &self,
        inner: &mut Plan,
        r: usize,
        outer: &Relids,
        jointype: JoinType,
        joinqual: &mut Vec<Expr>,
        qual: &mut Vec<Expr>,
        params: &mut Vec<(usize, Expr)>,
    ) {
        // (a table computing lateral PlaceHolderVars: its scan under their
        // projection)
        fn scan_qual(p: &mut Plan) -> Option<&mut Vec<Expr>> {
            match p {
                Plan::ValuesScan { qual, .. }
                | Plan::FunctionScan { qual, .. }
                | Plan::SeqScan {
                    qual, sample: None, ..
                }
                | Plan::IndexScan { qual, .. }
                | Plan::BitmapHeapScan { qual, .. } => Some(qual),
                Plan::Append {
                    children, relid: 0, ..
                } if children.len() == 1 => scan_qual(&mut children[0]),
                Plan::Result {
                    child: Some(c),
                    qual,
                    ..
                } if qual.is_empty() => scan_qual(c),
                _ => None,
            }
        }
        // (a UNION ALL appendrel's members: each child its own translated
        // copy, set_append_rel_size; a member's projection over its scan
        // or subquery, a RESULT member's One-Time Filter)
        fn member_qual(p: &mut Plan, rti: usize) -> Option<&mut Vec<Expr>> {
            match p {
                Plan::Result {
                    child: None, qual, ..
                } => Some(qual),
                Plan::Result {
                    child: Some(c),
                    qual,
                    ..
                } if qual.is_empty() => member_qual(c, rti),
                Plan::SubqueryScan {
                    scanrelid, qual, ..
                }
                | Plan::SeqScan {
                    scanrelid,
                    qual,
                    sample: None,
                    ..
                }
                | Plan::IndexScan {
                    scanrelid, qual, ..
                }
                | Plan::BitmapHeapScan {
                    scanrelid, qual, ..
                } if *scanrelid == rti => Some(qual),
                _ => None,
            }
        }
        let table = !matches!(inner, Plan::ValuesScan { .. } | Plan::FunctionScan { .. });
        let members = match inner {
            Plan::Append {
                children,
                apprelid,
                relid: 0,
                ..
            } if *apprelid == r && children.len() > 1 => self.inh.get(&r).filter(|m| {
                m.len() == children.len()
                    && (children.iter_mut().zip(m.iter()))
                        .all(|(p, c)| member_qual(p, c.rti).is_some())
            }),
            _ => None,
        };
        if members.is_none() && scan_qual(inner).is_none() {
            return;
        }
        // (a table's: clauses of its LATERAL references only, its
        // `required_outer`: join_clause_is_movable_into)
        let lat: Relids = (self.lparams.get(&r).into_iter().flatten())
            .flat_map(|(_, e)| phv_varnos(e, self.phvs))
            .collect();
        // (a class's member reading `r` and another relation: its
        // equality is the join's, generate_join_implied_equalities)
        let mixed_member = |c: &Expr| match c {
            Expr::Op(o) if o.args.len() == 2 => {
                o.args.iter().any(|a| {
                    let n = varnos(a);
                    n.contains(&r) && n.len() > 1
                }) && (self.clauses.iter().enumerate()).any(|(i, x)| {
                    self.ec.of.contains_key(&i) && (*x == *c || commute(self.cat, x) == *c)
                })
            }
            _ => false,
        };
        let movable = |c: &Expr| {
            let vars = c.vars();
            (vars.iter()).all(|v| {
                v.varlevelsup > 0
                    || v.varno == r
                    || outer.contains(&v.varno) && (!table || lat.contains(&v.varno))
            }) && vars.iter().any(|v| v.varlevelsup == 0 && v.varno == r)
                && !func_volatility(self.cat, c, b'v')
                && !mixed_member(c)
        };
        // (a class's clause: the outer member first, create_join_clause)
        let orient = |c: Expr| match &c {
            Expr::Op(o)
                if o.args.len() == 2
                    && varnos(&o.args[0]) == Relids::from([r])
                    && varnos(&o.args[1]).is_subset(outer)
                    && (self.clauses.iter().enumerate()).any(|(i, x)| {
                        self.ec.of.contains_key(&i) && (*x == c || commute(self.cat, x) == c)
                    }) =>
            {
                commute(self.cat, &c)
            }
            _ => c,
        };
        let mut lists: Vec<&mut Vec<Expr>> = match jointype {
            JoinType::Inner => vec![joinqual, qual],
            JoinType::Left | JoinType::Semi | JoinType::Anti => vec![joinqual],
            _ => Vec::new(),
        };
        let mut moved_all = Vec::new();
        for list in lists.iter_mut() {
            let (moved, kept): (Vec<Expr>, Vec<Expr>) = std::mem::take(&mut **list)
                .into_iter()
                .partition(|c| movable(c));
            **list = kept;
            moved_all.extend(moved.into_iter().map(orient));
        }
        // (a table computing lateral PlaceHolderVars: the qual goes below
        // their projection, so it reads their expressions, setrefs.c
        // fix_scan_expr)
        let computed: Vec<(i16, Expr)> = match &*inner {
            Plan::Append {
                children,
                cols,
                relid: 0,
                ..
            } if members.is_none() && children.len() == 1 => match &children[0] {
                Plan::Result {
                    tlist,
                    child: Some(_),
                    ..
                } => (cols.iter().zip(tlist))
                    .filter(
                        |(a, e)| !matches!(e, Expr::Var(v) if (v.varno, v.varattno) == (r, **a)),
                    )
                    .map(|(a, e)| (*a, e.clone()))
                    .collect(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        };
        if !computed.is_empty() {
            for c in &mut moved_all {
                crate::nodes::read::map_vars(c, 0, &mut |v, depth| {
                    if v.varlevelsup != 0 || depth != 0 || v.varno != r {
                        return None;
                    }
                    (computed.iter())
                        .find(|(a, _)| *a == v.varattno)
                        .map(|(_, e)| e.clone())
                });
            }
        }
        // the copies: (the member's rti, its scan's quals)
        let mut copies: Vec<(usize, Expr)> = Vec::new();
        for c in moved_all {
            match members {
                Some(m) => {
                    for ch in m {
                        let mut c = c.clone();
                        super::inherit::translate(&mut c, r, ch);
                        super::fold_consts(self.cat, &mut c);
                        copies.push((ch.rti, c));
                    }
                }
                None => copies.push((r, c)),
            }
        }
        for (own, mut c) in copies {
            {
                crate::nodes::read::map_vars(&mut c, 0, &mut |v, depth| {
                    if v.varlevelsup != 0 || depth != 0 || v.varno == own {
                        return None;
                    }
                    let found = params.iter().find(|(_, e)| {
                        matches!(e, Expr::Var(x) if (x.varno, x.varattno) == (v.varno, v.varattno))
                    });
                    let id = match found {
                        Some((id, _)) => *id,
                        None => {
                            let id = self.next_param.get();
                            self.next_param.set(id + 1);
                            params.push((id, Expr::Var(v.clone())));
                            id
                        }
                    };
                    Some(Expr::Param(Param {
                        paramkind: ParamKind::Exec,
                        paramid: id,
                        paramtype: v.vartype,
                        paramtypmod: v.vartypmod,
                        paramcollid: v.varcollid,
                        location: Loc(-1),
                    }))
                });
            }
            let target = match (members, &mut *inner) {
                (Some(m), Plan::Append { children, .. }) => {
                    let k = m.iter().position(|ch| ch.rti == own).expect("member");
                    member_qual(&mut children[k], own)
                }
                _ => scan_qual(inner),
            };
            target.expect("checked above").push(c);
        }
    }

    fn exprs(&self, ids: &[usize]) -> Vec<Expr> {
        ids.iter().map(|&i| self.clauses[i].clone()).collect()
    }

    /// `e` with the join PlaceHolderVars' expressions in place of them.
    fn expand_phvs(&self, e: &mut Expr) {
        crate::nodes::read::map_vars(e, 0, &mut |v, d| {
            let p = (self.phvs.iter()).find(|p| d == 0 && (p.0, p.1) == (v.varno, v.varattno))?;
            let mut x = p.2.clone();
            self.expand_phvs(&mut x);
            Some(x)
        });
    }

    /// Column `c` is needed above the join of `rels` (`build_joinrel_tlist`).
    fn needed_above(&self, c: &(usize, i16), rels: &Relids) -> bool {
        needed_above(self.attr_needed, self.scan_only, self.kid, c, rels)
    }

    /// [`Plan::Hash`]'s `cols` over `inner` (of `rels`): its columns
    /// needed above it, in its target list's order (a join's relation
    /// order); `None` if that's all of them, or `inner` isn't a scan or join
    /// (createplan.c create_hashjoin_plan's CP_SMALL_TLIST inner plan).
    /// The columns the hash join's own clauses `read` stay whatever
    /// `attr_needed` says.
    fn hash_cols(
        &self,
        inner: &Plan,
        rels: &Relids,
        read: super::HashSet<(usize, i16)>,
    ) -> Option<Vec<(usize, i16)>> {
        let is_join = |p: &Plan| {
            matches!(
                p,
                Plan::NestLoop { .. } | Plan::HashJoin { .. } | Plan::MergeJoin { .. }
            )
        };
        let join = match inner {
            Plan::Project { child, .. } => is_join(child),
            p => is_join(p),
        };
        let scan = matches!(
            inner,
            Plan::SeqScan { .. }
                | Plan::IndexScan { .. }
                | Plan::BitmapHeapScan { .. }
                | Plan::TidScan { .. }
                | Plan::Append { apprelid: 1.., .. }
        );
        if !join && !scan {
            return None;
        }
        // (a scan's columns read above it, as EXPLAIN shows them)
        let rt = |&c: &(usize, i16)| {
            let (r, a) = self.kid.map_or(c, |k| k.parent_col(c, rels).0);
            self.reltarget.get(&r).is_some_and(|s| s.contains(&a))
        };
        let keys = inner.layout();
        let order = match join {
            true => self.join_order.order(&bset(rels), &keys),
            false => (0..keys.len()).collect(),
        };
        let cols: Vec<(usize, i16)> = (order.into_iter())
            .map(|i| keys[i])
            .filter(|c| read.contains(c) || self.needed_above(c, rels) || scan && rt(c))
            .collect();
        (cols != keys).then_some(cols)
    }

    /// The Var of column `a` of relation `r` a join returns, typed (a
    /// table's column or a join PlaceHolderVar; else untyped).
    /// The columns of `rels`' base relations needed above their join
    /// (`build_joinrel_tlist`'s `reltarget`), in its order.
    fn reltarget(&self, rels: &Relids) -> Vec<(usize, i16)> {
        let mut keys = Vec::new();
        for &r in rels {
            let scan = self.plans.get(&r).and_then(|ps| ps.first()).map(|p| &p.0);
            let Some(Plan::SeqScan { cols, .. }) = scan else {
                continue;
            };
            for &a in cols {
                if self.needed_above(&(r, a), rels) {
                    keys.push((r, a));
                }
            }
        }
        let mut out: Vec<(usize, i16)> = (self.join_order.order(&bset(rels), &keys).into_iter())
            .map(|k| keys[k])
            .collect();
        if rels == self.top.0 && !self.top.1.is_empty() {
            out.sort_by_key(|k| self.top.1.iter().position(|t| t == k).unwrap_or(usize::MAX));
        }
        out
    }

    /// [`Self::reltarget`] of a foreign join, with the columns the
    /// PlaceHolderVars computed at its top read (`build_tlist_to_deparse`'s
    /// PVC_RECURSE_PLACEHOLDERS).
    fn fdw_reltarget(&self, rels: &Relids) -> Vec<(usize, i16)> {
        let mut out = self.reltarget(rels);
        for p in self.phvs.iter().filter(|p| p.3 == *rels) {
            if !self.needed_above(&(p.0, p.1), rels) {
                continue;
            }
            for v in p.2.vars() {
                let k = (v.varno, v.varattno);
                if v.varlevelsup == 0 && rels.contains(&v.varno) && !out.contains(&k) {
                    out.push(k);
                }
            }
        }
        out
    }

    /// The Foreign Scan of a join its wrapper does
    /// (`create_foreignscan_plan` of a join relation).
    fn foreign_join(&self, fr: &FdwRel, relids: &Relids, est: &Est) -> Plan {
        let target = |s: &std::collections::BTreeSet<usize>| -> Vec<Expr> {
            (self.fdw_reltarget(&s.iter().collect()).into_iter())
                .map(|(r, a)| self.col_var(r, a))
                .collect()
        };
        let routine =
            crate::fdw::routine_by_relid(self.cat, fr.relid).expect("the wrapper made the path");
        let (qual, private, exprs) = routine
            .get_join_plan(self.cat, Default::default(), None, &fr.private, &target)
            .expect("the wrapper planned the join");
        // (the columns returned, then the ones the local quals read)
        let mut layout = self.fdw_reltarget(relids);
        for v in qual.iter().flat_map(|q| q.vars()) {
            if v.varlevelsup == 0 && !layout.contains(&(v.varno, v.varattno)) {
                layout.push((v.varno, v.varattno));
            }
        }
        Plan::ForeignRel {
            relid: fr.relid,
            relids: relids.iter().copied().collect(),
            layout: layout.clone(),
            tlist: Vec::new(),
            qual: qual.clone(),
            fdw: Box::new(ForeignScan {
                private,
                exprs,
                operation: None,
                remote: Vec::new(),
                cost: None,
                sorted: fr.sorted,
                keys: Vec::new(),
                lock: "",
                async_capable: false,
                attrs: Vec::new(),
                user: fr.user,
                names: Vec::new(),
            }),
            cost: (est.startup, est.total, est.rows),
            outer: fr.epq.as_ref().map(|s| {
                let mut p = self.build(&s.0);
                // (postgresGetForeignPlan: the scan's local quals leave
                // the local join's quals, an inner join's join quals; not
                // under a sorted path's Sort, the plan's top there)
                if fr.epq_sort.is_none()
                    && let Plan::NestLoop {
                        jointype,
                        joinqual: jq,
                        qual: q,
                        ..
                    }
                    | Plan::HashJoin {
                        jointype,
                        joinqual: jq,
                        qual: q,
                        ..
                    }
                    | Plan::MergeJoin {
                        jointype,
                        joinqual: jq,
                        qual: q,
                        ..
                    } = &mut p
                {
                    q.retain(|e| !qual.contains(e));
                    if *jointype == JoinType::Inner {
                        jq.retain(|e| !qual.contains(e));
                    }
                }
                let Some(keys) = &fr.epq_sort else {
                    return Box::new(p);
                };
                // (postgresGetForeignPlan's change_plan_targetlist: a Sort
                // can't project, so a Result returns the scan's columns
                // where the join computes PlaceHolderVars)
                // ponytail: other differences of order from the scan's
                // columns don't get a Result
                let p = self.sort(p, keys);
                Box::new(match self.phvs.iter().any(|ph| ph.3 == *relids) {
                    true => Plan::Project {
                        tlist: layout.iter().map(|&(r, a)| self.col_var(r, a)).collect(),
                        layout: layout.clone(),
                        child: Box::new(p),
                    },
                    false => p,
                })
            }),
        }
    }

    fn col_var(&self, r: usize, a: i16) -> Expr {
        if let Some(p) = self.phvs.iter().find(|p| (p.0, p.1) == (r, a)) {
            return crate::analyze::var(r, a, p.2.typ(), p.2.typmod(), p.2.collation());
        }
        let relid = (self.plans.get(&r).and_then(|ps| ps.first())).and_then(|p| match &p.0 {
            Plan::SeqScan { relid, .. }
            | Plan::IndexScan { relid, .. }
            | Plan::BitmapHeapScan { relid, .. }
            | Plan::TidScan { relid, .. } => Some(*relid),
            _ => None,
        });
        if a == 0 {
            let t = relid.and_then(|r| self.cat.rel(r)).map_or(0, |r| r.reltype);
            return crate::analyze::var(r, 0, t, -1, 0);
        }
        match relid.and_then(|relid| self.cat.attribute(relid, a)) {
            Some(at) => crate::analyze::var(r, a, at.atttypid, at.atttypmod, at.attcollation),
            None => crate::analyze::var(r, a, 0, -1, 0),
        }
    }

    /// Class-made clause `e` with the member reading `first` first.
    fn made_first(&self, e: &Expr, first: &Relids) -> Expr {
        match e {
            Expr::Op(op) if op.args.len() == 2 && !varnos(&op.args[0]).is_subset(first) => {
                commute(self.cat, e)
            }
            _ => e.clone(),
        }
    }

    /// `replace_nestloop_params` of a parameterized join's clause `e`: the
    /// Vars of `req` become parameters (one per Var) an upper nested loop
    /// sets.
    /// `v` is a join PlaceHolderVar computed within `req`: a parameter
    /// (replace_nestloop_param_placeholdervar).
    fn phv_param(&self, v: &Var, req: &Relids) -> bool {
        (self.phvs.iter()).any(|p| (p.0, p.1) == (v.varno, v.varattno) && p.3.is_subset(req))
    }

    fn parameterize(&self, e: &mut Expr, req: &Relids) {
        crate::nodes::read::map_vars(e, 0, &mut |v, depth| {
            if v.varlevelsup != 0
                || depth != 0
                || !req.contains(&v.varno) && !self.phv_param(v, req)
            {
                return None;
            }
            let mut pv = self.pvars.borrow_mut();
            let id = match pv.iter().find(|(x, _)| x == v) {
                Some(&(_, id)) => id,
                None => {
                    let id = self.next_param.get();
                    self.next_param.set(id + 1);
                    pv.push((v.clone(), id));
                    id
                }
            };
            let mut pending = self.pending.borrow_mut();
            if !pending.iter().any(|(i, _)| *i == id) {
                pending.push((id, Expr::Var(v.clone())));
            }
            Some(Expr::Param(Param {
                paramkind: ParamKind::Exec,
                paramid: id,
                paramtype: v.vartype,
                paramtypmod: v.vartypmod,
                paramcollid: v.varcollid,
                location: Loc(-1),
            }))
        });
    }

    /// The clauses `ids` of an inner join of `o` and `i`; a join clause
    /// of an equivalence class has the side with the first relation in
    /// the range table first (stock builds it when the first of the two
    /// joins its relations). `ordered`: hash and merge clauses, outer
    /// side first.
    fn joined(&self, ids: &[usize], o: &Relids, i: &Relids, ordered: bool) -> Vec<Expr> {
        let outer_first = o.first() < i.first();
        let a = if outer_first { o } else { i };
        ids.iter()
            .map(|&c| {
                let e = &self.clauses[c];
                let (Some(_), Expr::Op(op)) = (self.ec.of.get(&c), e) else {
                    return e.clone();
                };
                if !ordered && let Some(first) = self.ec_made.borrow().first.get(&c) {
                    return self.made_first(e, first);
                }
                // (a new member's clause: the source clause as written)
                if !ordered
                    && let Some(src) = self.kept.get(&c)
                    && op.args.iter().any(|a| {
                        let r = phv_varnos(a, self.phvs);
                        !r.is_subset(o) && !r.is_subset(i)
                    })
                {
                    return src.clone();
                }
                let mut left_in_a = varnos(&op.args[0]).is_subset(a);
                // check_index_predicates of the lower relation, when it
                // has a partial index, made the clause first, with the
                // other relations' member first
                // (generate_join_implied_equalities' outer_relids)
                if !ordered
                    && let ([l], [r]) = (
                        varnos(&op.args[0])
                            .into_iter()
                            .collect::<Vec<_>>()
                            .as_slice(),
                        varnos(&op.args[1])
                            .into_iter()
                            .collect::<Vec<_>>()
                            .as_slice(),
                    )
                    && self.partial.contains(l.min(r))
                {
                    left_in_a = l > r;
                } else if !ordered && let Some(&left) = self.ec_made.borrow().index.get(&c) {
                    return if left {
                        e.clone()
                    } else {
                        commute(self.cat, e)
                    };
                }
                let target_first = !ordered || outer_first;
                if left_in_a == target_first {
                    e.clone()
                } else {
                    commute(self.cat, e)
                }
            })
            .collect()
    }

    /// `e` with the join PlaceHolderVars first computable at the join of
    /// `o` and `i` (so in neither input) replaced by their expressions.
    fn inline_phvs(&self, e: &mut Expr, o: &Relids, i: &Relids) {
        let rels = o | i;
        crate::nodes::read::map_vars(e, 0, &mut |v, depth| {
            if v.varlevelsup != 0 || depth != 0 {
                return None;
            }
            let p = (self.phvs.iter()).find(|p| (p.0, p.1) == (v.varno, v.varattno))?;
            if !p.3.is_subset(&rels) || p.3.is_subset(o) || p.3.is_subset(i) {
                return None;
            }
            let mut x = p.2.clone();
            self.inline_phvs(&mut x, o, i);
            // (its LATERAL references: the upper nested loop's parameters)
            let outside = &phv_varnos(&x, self.phvs) - &rels;
            if !outside.is_empty() {
                self.parameterize(&mut x, &outside);
            }
            Some(x)
        });
    }

    /// `join` of `o` and `i` computing the PlaceHolderVars first computable
    /// there (placeholder.c `add_placeholders_to_joinrel`; above it
    /// setrefs.c `fix_join_expr` matches them as Vars), without the columns
    /// only PlaceHolderVars computed at or below it read
    /// (`build_joinrel_tlist`).
    fn with_phvs(&self, join: Plan, o: &Relids, i: &Relids) -> Plan {
        // (one only lower relations read isn't returned:
        // add_placeholders_to_joinrel's ph_needed check)
        let rels = o | i;
        let needed = |p: &JoinPhv| self.needed_above(&(p.0, p.1), &rels);
        let mut p = with_phvs(
            join,
            o,
            i,
            self.phvs,
            self.phv_only,
            self.scan_only,
            &needed,
        );
        // (a lateral PlaceHolderVar's references: parameters the nested
        // loop above supplies, replace_nestloop_params)
        if let Plan::Project { tlist, layout, .. } = &mut p {
            for (e, k) in tlist.iter_mut().zip(layout.iter()) {
                // (a PlaceHolderVar over another one first computable
                // here: its expression, setrefs.c fix_join_expr)
                if !matches!(e, Expr::Var(v) if (v.varno, v.varattno) == *k) {
                    self.inline_phvs(e, o, i);
                }
                let outside: Relids = &phv_varnos(e, self.phvs) - &rels;
                if !outside.is_empty() {
                    self.parameterize(e, &outside);
                }
            }
        }
        p
    }

    fn sort(&self, mut child: Plan, keys: &[Pk]) -> Plan {
        let (sk, exprs) = self.sort_keys(&child.layout(), keys, |_| true);
        super::mark_sort_input(&mut child, &exprs);
        Plan::Sort {
            keys: sk,
            exprs,
            presorted: 0,
            child: Box::new(child),
        }
    }

    /// [`Self::sort`] below a Gather Merge: a join's keys on the columns
    /// needed above it, its `reltarget` (prepare_sort_from_pathkeys reads
    /// the tlist, not the columns only the join's own clauses read).
    fn gather_sort(&self, mut child: Plan, keys: &[Pk], shape: &Shape) -> Plan {
        if !matches!(shape, Shape::Join { .. }) {
            return self.sort(child, keys);
        }
        let rels = shape_rels(shape);
        let (sk, exprs) = self.sort_keys(&child.layout(), keys, |l| self.needed_above(l, &rels));
        if sk.len() != keys.len() {
            return self.sort(child, keys);
        }
        super::mark_sort_input(&mut child, &exprs);
        Plan::Sort {
            keys: sk,
            exprs,
            presorted: 0,
            child: Box::new(child),
        }
    }

    /// The sort keys of `keys` over the columns `layout` (those `usable`),
    /// and the expressions computed after them for the others.
    fn sort_keys(
        &self,
        layout: &[(usize, i16)],
        keys: &[Pk],
        usable: impl Fn(&(usize, i16)) -> bool,
    ) -> (Vec<SortKey>, Vec<Expr>) {
        let mut exprs: Vec<Expr> = Vec::new();
        let mut sk = Vec::new();
        for pk in keys {
            let ms = &self.members.0;
            // (prepare_sort_from_pathkeys: the first output column that
            // is a member)
            let found = layout.iter().enumerate().find_map(|(col, l)| {
                let v = pk.vars.iter().find(|&&v| {
                    usable(l) && matches!(&ms[v].expr, Expr::Var(x) if (x.varno, x.varattno) == *l)
                })?;
                Some((col, *v))
            });
            let found = found.or_else(|| {
                let v = *pk.vars.iter().find(|&&v| {
                    ms[v].expr.vars().iter().all(|x| {
                        layout.contains(&(x.varno, x.varattno)) && usable(&(x.varno, x.varattno))
                    })
                })?;
                let k = match exprs.iter().position(|e| same_member(e, &ms[v].expr)) {
                    Some(k) => k,
                    None => {
                        exprs.push(ms[v].expr.clone());
                        exprs.len() - 1
                    }
                };
                Some((layout.len() + k, v))
            });
            let Some((col, v)) = found else { continue };
            let t = family_type(self.cat, pk.opfamily, ms[v].typ);
            sk.push(SortKey {
                col,
                cmp_proc: self
                    .cat
                    .amproc(pk.opfamily, t, t, BTORDER_PROC)
                    .map_or(0, |p| p.amproc),
                opfamily: Some((pk.opfamily, t)),
                reverse: pk.reverse,
                nulls_first: pk.nulls_first,
                collation: Some(pk.coll),
            });
        }
        (sk, exprs)
    }

    fn build(&self, s: &Shape) -> Plan {
        let plan = self.build_shape(s);
        if self.scoped.is_empty() {
            return plan;
        }
        // createplan.c create_scan_plan / create_join_plan: the
        // pseudoconstants of [`Flat::scope_consts`] whose relations this
        // node joins first (get_gating_quals)
        let inputs = match s {
            Shape::Join { outer, inner, .. } => vec![shape_rels(outer), shape_rels(inner)],
            Shape::Rel(..) | Shape::Param(..) | Shape::PwAppend(..) | Shape::Foreign(..) => {
                Vec::new()
            }
            _ => return plan,
        };
        let rels = shape_rels(s);
        let qs: Vec<usize> = (self.scoped.iter())
            .filter(|(_, sc)| sc.is_subset(&rels) && !inputs.iter().any(|i| sc.is_subset(i)))
            .map(|(c, _)| *c)
            .collect();
        match qs.is_empty() {
            true => plan,
            false => self.gate(plan, &qs),
        }
    }

    /// A gating Result checking `qs` above `child` (create_gating_plan),
    /// layout-preserving: it returns its child's columns under their own
    /// names.
    fn gate(&self, child: Plan, qs: &[usize]) -> Plan {
        let layout = child.layout();
        let tlist: Vec<Expr> = layout.iter().map(|&(r, a)| self.col_var(r, a)).collect();
        Plan::Project {
            tlist: (tlist.iter().zip(1..))
                .map(|(e, a)| {
                    crate::analyze::var(RESULT_VARNO, a, e.typ(), e.typmod(), e.collation())
                })
                .collect(),
            layout,
            child: Box::new(Plan::Result {
                tlist,
                qual: self.exprs(qs),
                child: Some(Box::new(child)),
            }),
        }
    }

    fn build_shape(&self, s: &Shape) -> Plan {
        match s {
            Shape::Rel(r, k) => self.plans[r][*k].0.clone(),
            // (computing the PlaceHolderVars evaluated at its top: the
            // wrapper refuses joins with any evaluated lower,
            // foreign_join_ok)
            // (a sorted foreign join in a local join path: its own)
            Shape::Foreign(fr, relids, est) if fr.as_local => {
                match self.foreign_join(fr, relids, est) {
                    Plan::ForeignRel { outer: Some(p), .. } => *p,
                    p => p,
                }
            }
            Shape::Foreign(fr, relids, est) => {
                let (o, i): (Relids, Relids) =
                    relids.iter().partition(|&&r| Some(&r) == relids.first());
                self.with_phvs(self.foreign_join(fr, relids, est), &o, &i)
            }
            Shape::Param(_, pp) => {
                self.pending.borrow_mut().extend(pp.params.iter().cloned());
                pp.plan.clone()
            }
            Shape::PwAppend(children, relids, merge) => {
                self.pw_append(children, relids, merge.as_deref().map(|k| &k[..]))
            }
            Shape::Gather {
                child,
                workers,
                merge,
                rows,
            } => {
                let child_shape = child;
                let mut child = self.build(child);
                // (a presorted child: its pathkeys as sort keys over its
                // columns; computed ones the merge computes again)
                let (mut keys, mut exprs) = (Vec::new(), Vec::new());
                if let Some((k, sort)) = merge {
                    let s = self.gather_sort(child.clone(), k, child_shape);
                    if let Plan::Sort {
                        keys: sk,
                        exprs: se,
                        ..
                    } = &s
                    {
                        (keys, exprs) = (sk.clone(), se.clone());
                    }
                    match (*sort, s) {
                        (
                            Some(n),
                            Plan::Sort {
                                keys,
                                exprs,
                                child: c,
                                ..
                            },
                        ) => {
                            child = Plan::Sort {
                                keys,
                                exprs,
                                presorted: n,
                                child: c,
                            }
                        }
                        (Some(_), s) => child = s,
                        (None, _) => super::mark_sort_input(&mut child, &exprs),
                    }
                }
                Plan::Gather {
                    child: Box::new(child),
                    workers: *workers,
                    single_copy: false,
                    invisible: false,
                    merge: keys,
                    exprs,
                    rows: *rows,
                }
            }
            Shape::Memo(c, m) => Plan::Memoize {
                child: Box::new(self.build(c)),
                keys: m.keys.clone(),
                binary: m.binary,
                calls: m.calls,
                ndistinct: m.ndistinct,
                entries: m.entries,
                hit_ratio: m.hit_ratio,
                mem_limit: m.mem_limit,
            },
            Shape::Gate(c, qs) => self.gate(self.build(c), qs),
            // (the PlaceHolderVars stay computed above it, for EXPLAIN)
            Shape::Dummy(inner, relids) => {
                let (mut tlist, layout, child, proj) = match self.build(inner) {
                    Plan::Project {
                        tlist,
                        layout,
                        child,
                    } => (tlist, layout, dummy(&child, bset(relids)), true),
                    p => {
                        let layout = p.layout();
                        let tlist = (layout.iter())
                            .map(|&(r, a)| crate::analyze::var(r, a, 0, -1, 0))
                            .collect();
                        (tlist, layout, dummy(&p, bset(relids)), false)
                    }
                };
                // setrefs.c fix_scan_expr: a PlaceHolderVar computed within
                // the empty relation is its expression in the Result
                let mut phv = false;
                for e in &mut tlist {
                    if let Expr::Var(v) = e
                        && let Some(p) = (self.phvs.iter())
                            .find(|p| (p.0, p.1) == (v.varno, v.varattno) && p.3.is_subset(relids))
                    {
                        *e = p.2.clone();
                        phv = true;
                    }
                }
                match phv || proj {
                    false => child,
                    true => Plan::Project {
                        tlist,
                        layout,
                        child: Box::new(child),
                    },
                }
            }
            Shape::PartialAgg {
                child,
                info,
                aggs,
                sort,
                hash,
            } => self.partial_agg(self.build(child), info, aggs, *sort, hash.as_ref()),
            Shape::Unique {
                child,
                keys,
                sort,
                hash,
            } => {
                // matches planner.c create_final_unique_paths: expression
                // keys are projected into the input (create_projection_path)
                let child = self.build(child);
                let layout = child.layout();
                let mut extra = Vec::new();
                let cols: Vec<usize> = (keys.iter())
                    .map(|(e, _, _)| match cost::strip(e) {
                        Expr::Var(v) if v.varlevelsup == 0 => (layout.iter())
                            .position(|l| *l == (v.varno, v.varattno))
                            .expect("a unique-ified column"),
                        _ => {
                            extra.push(e.clone());
                            layout.len() + extra.len() - 1
                        }
                    })
                    .collect();
                let projected = !extra.is_empty();
                let child = match projected {
                    false => child,
                    true => project_extra(child, extra),
                };
                let unique = match hash {
                    Some(h) => Plan::Agg {
                        split: crate::nodes::AggSplit::Simple,
                        grouped: false,
                        has_aggs: false,
                        group: (keys.iter().zip(&cols))
                            .map(|((_, _, c), &col)| SortKey {
                                col,
                                cmp_proc: 0,
                                opfamily: None,
                                reverse: false,
                                nulls_first: false,
                                collation: Some(*c),
                            })
                            .collect(),
                        hashed: Some(h.clone()),
                        aggs: Vec::new(),
                        grouping: Vec::new(),
                        sets: None,
                        layout: Vec::new(),
                        child: Box::new(child),
                    },
                    None => {
                        let ukeys = (keys.iter().zip(&cols))
                            .map(|((e, family, c), &col)| {
                                let t = family_type(self.cat, *family, e.typ());
                                SortKey {
                                    col,
                                    cmp_proc: self
                                        .cat
                                        .amproc(*family, t, t, BTORDER_PROC)
                                        .map_or(0, |p| p.amproc),
                                    opfamily: Some((*family, t)),
                                    reverse: false,
                                    nulls_first: false,
                                    collation: Some(*c),
                                }
                            })
                            .collect::<Vec<_>>();
                        let child = match sort {
                            Some(k) if k.is_empty() || projected => Plan::Sort {
                                keys: ukeys.clone(),
                                exprs: Vec::new(),
                                presorted: 0,
                                child: Box::new(child),
                            },
                            Some(k) => self.sort(child, k),
                            None => child,
                        };
                        Plan::Unique {
                            keys: ukeys,
                            child: Box::new(child),
                        }
                    }
                };
                // (the hashed one outputs the input path's target; ponytail:
                // the sorted one too, stock's shows the keys: nothing above
                // trims the join columns no one reads)
                match projected {
                    false => unique,
                    true => Plan::Project {
                        tlist: (layout.iter())
                            .map(|&(r, a)| crate::analyze::var(r, a, 0, -1, 0))
                            .collect(),
                        layout,
                        child: Box::new(unique),
                    },
                }
            }
            Shape::Join {
                method,
                jointype,
                outer: so,
                inner: si,
                conds: cond_ids,
                joinqual: joinqual_ids,
                qual: qual_ids,
                unique,
                req,
                size: jsize,
            } => {
                let outer = self.build(so);
                let inner = self.build(si);
                let conds = cond_ids;
                let (joinqual, qual) = (joinqual_ids, qual_ids);
                let mut conds: Vec<Expr> = conds
                    .iter()
                    .map(|&(c, swap)| {
                        if swap {
                            commute(self.cat, &self.clauses[c])
                        } else {
                            self.clauses[c].clone()
                        }
                    })
                    .collect();
                let (mut joinqual, mut qual) = (self.exprs(joinqual), self.exprs(qual));
                if matches!(
                    jointype,
                    JoinType::Inner
                        | JoinType::Semi
                        | JoinType::UniqueOuter
                        | JoinType::UniqueInner
                        | JoinType::UniqueInnerPartial
                ) {
                    let (o, i) = (shape_rels(so), shape_rels(si));
                    let ids: Vec<usize> = cond_ids.iter().map(|c| c.0).collect();
                    let derived = self.joined(&ids, &o, &i, true);
                    // (only the class-made ones: the others keep the
                    // orientation the path chose)
                    for (k, d) in derived.into_iter().enumerate() {
                        if self.ec.of.contains_key(&ids[k]) {
                            conds[k] = d;
                        }
                    }
                    joinqual = self.joined(joinqual_ids, &o, &i, false);
                    qual = self.joined(qual_ids, &o, &i, false);
                }
                // (a join PlaceHolderVar this join computes: its
                // expression, setrefs.c fix_join_expr)
                let (o, i) = (shape_rels(so), shape_rels(si));
                for e in conds.iter_mut().chain(&mut joinqual).chain(&mut qual) {
                    self.inline_phvs(e, &o, &i);
                }
                // a parameterized join's clauses read the upper nested
                // loop's parameters (replace_nestloop_params)
                if !req.is_empty() {
                    let ids = joinqual_ids.iter().chain(qual_ids);
                    for (e, c) in joinqual.iter_mut().chain(qual.iter_mut()).zip(ids) {
                        if let Some(first) = self.ec_made.borrow().first.get(c) {
                            *e = self.made_first(&self.clauses[*c], first);
                        }
                        self.parameterize(e, req);
                    }
                }
                // matches src/backend/optimizer/plan/createplan.c
                // create_hashjoin_plan: one clause whose outer side is a
                // table column names the column for skew buckets
                let skew = match &conds[..] {
                    [Expr::Op(op)] => match op.args.first() {
                        Some(Expr::Relabel(r)) => Some(&*r.arg),
                        a => a,
                    },
                    _ => None,
                }
                .and_then(|e| match e {
                    Expr::Var(v) if v.varlevelsup == 0 => {
                        (self.rels.get(&v.varno)).map(|&(relid, inh)| (relid, v.varattno, inh))
                    }
                    _ => None,
                });
                let join = match method {
                    Method::Hash { parallel, size, .. } => Plan::HashJoin {
                        jointype: *jointype,
                        outer: Box::new(outer),
                        inner: Box::new(Plan::Hash {
                            cols: self.hash_cols(&inner, &shape_rels(si), {
                                (conds.iter().chain(&joinqual).chain(&qual))
                                    .flat_map(|e| e.vars())
                                    .filter(|v| v.varlevelsup == 0)
                                    .map(|v| (v.varno, v.varattno))
                                    .collect()
                            }),
                            child: Box::new(inner),
                            parallel: *parallel,
                            rows: size.0,
                            width: size.1,
                            workers: size.2,
                            skew,
                        }),
                        hashclauses: conds,
                        joinqual,
                        qual,
                        size: *jsize,
                        inner_unique: *unique,
                    },
                    Method::Merge {
                        outer_sort,
                        outer_presorted,
                        inner_sort,
                        mat,
                        strategies,
                    } => {
                        let outer = match outer_sort {
                            Some(k) => match self.sort(outer, k) {
                                Plan::Sort {
                                    keys, exprs, child, ..
                                } => Plan::Sort {
                                    keys,
                                    exprs,
                                    presorted: *outer_presorted,
                                    child,
                                },
                                p => p,
                            },
                            None => outer,
                        };
                        let mut inner = match inner_sort {
                            Some(k) => self.sort(inner, k),
                            None => inner,
                        };
                        if *mat {
                            inner = Plan::Material {
                                child: Box::new(inner),
                                for_merge: true,
                            };
                        }
                        Plan::MergeJoin {
                            jointype: *jointype,
                            outer: Box::new(outer),
                            inner: Box::new(inner),
                            mergeclauses: conds,
                            strategies: strategies.clone(),
                            joinqual,
                            qual,
                            size: *jsize,
                            inner_unique: *unique,
                        }
                    }
                    Method::Nest | Method::NestMat | Method::NestParam { .. } => {
                        let o = shape_rels(so);
                        let irels = shape_rels(si);
                        // the LATERAL references the outer side supplies;
                        // a join PlaceHolderVar partly from the outer side,
                        // the rest from this join's own required outer
                        // relations, is computed in the outer path
                        // (paramassign.c identify_current_nestloop_params,
                        // createplan.c create_nestloop_plan)
                        let mut outer_phvs: Vec<&JoinPhv> = Vec::new();
                        let mut params: Vec<(usize, Expr)> = Vec::new();
                        for (id, e) in (irels.iter()).filter_map(|r| self.lparams.get(r)).flatten()
                        {
                            let rels = phv_varnos(e, self.phvs);
                            if rels.is_subset(&o) {
                                params.push((*id, e.clone()));
                            } else if let Expr::Var(v) = e
                                && let Some(ph) =
                                    (self.phvs.iter()).find(|p| (p.0, p.1) == (v.varno, v.varattno))
                                && !rels.is_disjoint(&o)
                                && rels.is_disjoint(&irels)
                            {
                                params.push((*id, e.clone()));
                                if !outer_phvs.iter().any(|p| (p.0, p.1) == (ph.0, ph.1)) {
                                    outer_phvs.push(ph);
                                }
                            }
                        }
                        // identify_current_nestloop_params: those of the
                        // parameterized paths inside the inner side that
                        // the outer side supplies (a join PlaceHolderVar
                        // partly from the outer side: computed there too)
                        let mut pending = self.pending.borrow_mut();
                        let mut k = 0;
                        while k < pending.len() {
                            let rels = phv_varnos(&pending[k].1, self.phvs);
                            if rels.is_subset(&o) {
                                let p = pending.remove(k);
                                if !params.iter().any(|(id, _)| *id == p.0) {
                                    params.push(p);
                                }
                            } else if let Expr::Var(v) = &pending[k].1
                                && let Some(ph) = self
                                    .phvs
                                    .iter()
                                    .find(|p| (p.0, p.1) == (v.varno, v.varattno))
                                && !rels.is_disjoint(&o)
                                && rels.is_disjoint(&irels)
                            {
                                let p = pending.remove(k);
                                if !params.iter().any(|(id, _)| *id == p.0) {
                                    params.push(p);
                                }
                                if !outer_phvs.iter().any(|p| (p.0, p.1) == (ph.0, ph.1)) {
                                    outer_phvs.push(ph);
                                }
                            } else {
                                k += 1;
                            }
                        }
                        drop(pending);
                        // (not returned above the join unless all of
                        // ph_eval_at is in it: build_joinrel_tlist)
                        let mut hidden = Vec::new();
                        let outer = if outer_phvs.is_empty() {
                            outer
                        } else {
                            let layout0 = outer.layout();
                            let mut extra = Vec::new();
                            for ph in outer_phvs {
                                if layout0.contains(&(ph.0, ph.1)) {
                                    continue;
                                }
                                if !ph.3.is_subset(&(&o | &irels)) {
                                    hidden.push((ph.0, ph.1));
                                }
                                let mut x = ph.2.clone();
                                let outside = &phv_varnos(&x, self.phvs) - &o;
                                if !outside.is_empty() {
                                    self.parameterize(&mut x, &outside);
                                }
                                extra.push(((ph.0, ph.1), x));
                            }
                            project_cols(outer, extra)
                        };
                        let mut inner = inner;
                        if *method == Method::Nest
                            && let Shape::Rel(r, _) = &**si
                            && self.lparams.contains_key(r)
                        {
                            let o = shape_rels(so);
                            let (jq, q) = (&mut joinqual, &mut qual);
                            self.push_lateral_quals(
                                &mut inner,
                                *r,
                                &o,
                                *jointype,
                                jq,
                                q,
                                &mut params,
                            );
                        }
                        let nl = Plan::NestLoop {
                            jointype: *jointype,
                            outer: Box::new(outer),
                            inner: Box::new(if *method == Method::NestMat {
                                Plan::Material {
                                    child: Box::new(inner),
                                    for_merge: false,
                                }
                            } else {
                                inner
                            }),
                            joinqual,
                            qual,
                            params,
                            size: *jsize,
                            inner_unique: *unique,
                        };
                        if hidden.is_empty() {
                            nl
                        } else {
                            let layout: Vec<(usize, i16)> = (nl.layout().into_iter())
                                .filter(|c| !hidden.contains(c))
                                .collect();
                            Plan::Project {
                                tlist: (layout.iter())
                                    .map(|&(r, a)| crate::analyze::var(r, a, 0, -1, 0))
                                    .collect(),
                                layout,
                                child: Box::new(nl),
                            }
                        }
                    }
                };
                self.with_phvs(join, &shape_rels(so), &shape_rels(si))
            }
        }
    }
}
