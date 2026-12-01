//! The join search of a query level: which join order and join methods
//! (nested loop, nested loop over a materialized inner side, hash join)
//! cost least, like stock (src/backend/optimizer: plan/initsplan.c
//! `deconstruct_jointree` / `distribute_qual_to_rels`, path/allpaths.c
//! `standard_join_search`, path/joinrels.c `join_search_one_level` /
//! `make_join_rel`, path/joinpath.c `match_unsorted_outer` /
//! `hash_inner_and_outer`, util/pathnode.c `add_path`), with the costs
//! of [`Estimator`] (costsize.c).
//!
//! Inner joins and the FROM list are flattened into one join problem
//! whose items are joined in any order; each WHERE or inner ON conjunct
//! goes to the scan of the one relation it reads, else to the lowest join
//! that has all its relations. An outer join is one item: its two sides
//! are join problems of their own, an ON conjunct on its nullable side
//! alone filters that side, and a WHERE conjunct that can't go below it
//! filters its result.
//!
//! ponytail: outer joins are never reordered with other joins, there are
//! no equivalence classes (no implied `a = c` from `a = b and b = c`, no
//! constants propagated through `=`), no merge joins, no parameterized
//! (inner index scan) or memoized nested loops, no unique-inner or
//! semi/anti join costing, one path per relation (its cheapest total
//! cost), and problems of more than eight items (or with LATERAL
//! references) keep the FROM order of nested loops.

use super::cost::{Est, Rescan, clamp_row_est, func_volatility};
use super::indxpath::Enable;
use super::{Planner, conjuncts, dummy, is_const_false, rels_of};
use crate::explain::Estimator;
use crate::nodes::*;
use errors::{Result, error, sqlstate};
use parser::ast::JoinType;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

/// `join_collapse_limit` / `from_collapse_limit` (their defaults).
const COLLAPSE_LIMIT: usize = 8;
/// Equality operators whose hashability depends on the input type
/// (`op_hashjoinable`'s typcache cases): never hashed here.
pub(super) const POLYMORPHIC_EQ: [storage::Oid; 4] = [1070, 2988, 3882, 2860];
/// The estimator's key for this query level (not a planned level).
pub(super) const LVL: usize = usize::MAX;
/// `STD_FUZZ_FACTOR`.
const FUZZ: f64 = 1.01;

/// A FROM item of a join problem.
enum Item {
    Rel(usize),
    Outer(Box<OuterJoin>),
}

struct OuterJoin {
    jointype: JoinType,
    left: Problem,
    right: Problem,
    /// ON conjuncts evaluated at the join (indexes into the clauses).
    on: Vec<usize>,
    /// Conjuncts filtering the join's result.
    filter: Vec<usize>,
}

/// Items joined in any order, and the clauses between them.
#[derive(Default)]
struct Problem {
    items: Vec<Item>,
    clauses: Vec<usize>,
    /// Variable-free ON conjuncts of its inner joins.
    consts: Vec<usize>,
}

/// A query level's join problem and its clauses.
pub(super) struct JoinSearch {
    top: Problem,
    clauses: Vec<Expr>,
    /// The relations in FROM order.
    rels: Vec<usize>,
}

fn varnos(e: &Expr) -> BTreeSet<usize> {
    e.vars().iter().map(|v| v.varno).collect()
}

fn item_rels(it: &Item, out: &mut BTreeSet<usize>) {
    match it {
        Item::Rel(r) => {
            out.insert(*r);
        }
        Item::Outer(o) => {
            problem_rels(&o.left, out);
            problem_rels(&o.right, out);
        }
    }
}

fn problem_rels(p: &Problem, out: &mut BTreeSet<usize>) {
    p.items.iter().for_each(|it| item_rels(it, out));
}

/// `deconstruct_jointree`'s state.
struct Build {
    clauses: Vec<Expr>,
    pushed: HashMap<usize, Vec<Expr>>,
    too_big: bool,
}

impl Build {
    fn add(&mut self, e: Expr) -> usize {
        self.clauses.push(e);
        self.clauses.len() - 1
    }

    fn problem(&mut self, nodes: &[&JoinNode], mut pool: Vec<Expr>) -> Problem {
        let mut p = Problem::default();
        for n in nodes {
            self.flatten(n, &mut p, &mut pool);
        }
        self.too_big |= p.items.len() > COLLAPSE_LIMIT;
        for c in pool {
            self.distribute(&mut p, c);
        }
        p
    }

    fn flatten(&mut self, n: &JoinNode, p: &mut Problem, pool: &mut Vec<Expr>) {
        match n {
            JoinNode::Rel(r) => p.items.push(Item::Rel(*r)),
            JoinNode::Join(j) if j.jointype == JoinType::Inner => {
                self.flatten(&j.larg, p, pool);
                self.flatten(&j.rarg, p, pool);
                let mut on = Vec::new();
                if let Some(q) = j.quals.clone() {
                    conjuncts(q, &mut on);
                }
                for c in on {
                    if c.vars().is_empty() {
                        let i = self.add(c);
                        p.consts.push(i);
                    } else {
                        pool.push(c);
                    }
                }
            }
            JoinNode::Join(j) => {
                let (mut lrels, mut rrels) = (BTreeSet::new(), BTreeSet::new());
                rels_of(&j.larg, &mut lrels);
                rels_of(&j.rarg, &mut rrels);
                let (mut lpool, mut rpool, mut on) = (Vec::new(), Vec::new(), Vec::new());
                let mut qs = Vec::new();
                if let Some(q) = j.quals.clone() {
                    conjuncts(q, &mut qs);
                }
                for c in qs {
                    let r = varnos(&c);
                    match j.jointype {
                        JoinType::Left if !r.is_empty() && r.is_subset(&rrels) => rpool.push(c),
                        JoinType::Right if !r.is_empty() && r.is_subset(&lrels) => lpool.push(c),
                        _ => on.push(self.add(c)),
                    }
                }
                let left = self.problem(&[&j.larg], lpool);
                let right = self.problem(&[&j.rarg], rpool);
                p.items.push(Item::Outer(Box::new(OuterJoin {
                    jointype: j.jointype,
                    left,
                    right,
                    on,
                    filter: Vec::new(),
                })));
            }
        }
    }

    /// `distribute_qual_to_rels` of a conjunct with variables.
    fn distribute(&mut self, p: &mut Problem, c: Expr) {
        let r = varnos(&c);
        let holder = p.items.iter().position(|it| {
            let mut s = BTreeSet::new();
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
                    let mut rels = BTreeSet::new();
                    problem_rels(s, &mut rels);
                    r.is_subset(&rels)
                });
                match side {
                    Some(s) => self.distribute(s, c),
                    None => {
                        let i = self.add(c);
                        o.filter.push(i);
                    }
                }
            }
        }
    }
}

fn collect_rels(p: &Problem, out: &mut Vec<usize>) {
    for it in &p.items {
        match it {
            Item::Rel(r) => out.push(*r),
            Item::Outer(o) => {
                collect_rels(&o.left, out);
                collect_rels(&o.right, out);
            }
        }
    }
}

/// How a join is done.
#[derive(Clone, Copy, PartialEq)]
enum Method {
    Nest,
    /// A nested loop over a Material of the inner side.
    NestMat,
    Hash {
        batches: f64,
    },
}

/// A join path's plan shape.
enum Shape {
    Rel(usize),
    Join {
        method: Method,
        jointype: JoinType,
        outer: Rc<Shape>,
        inner: Rc<Shape>,
        /// Hash clauses, each with whether to commute it (outer side first).
        hash: Vec<(usize, bool)>,
        joinqual: Vec<usize>,
        qual: Vec<usize>,
    },
    /// Proven empty (a constant FALSE inner join clause).
    Dummy(Rc<Shape>, BTreeSet<usize>),
}

#[derive(Clone)]
struct Path {
    disabled: u32,
    est: Est,
    shape: Rc<Shape>,
}

/// `compare_path_costs_fuzzily` (no `consider_startup`).
fn compare(a: &Path, b: &Path, fuzz: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    if a.disabled != b.disabled {
        return a.disabled.cmp(&b.disabled);
    }
    let (a, b) = (a.est, b.est);
    if a.total > b.total * fuzz {
        Greater
    } else if b.total > a.total * fuzz {
        Less
    } else if a.startup > b.startup * fuzz {
        Greater
    } else if b.startup > a.startup * fuzz {
        Less
    } else {
        Equal
    }
}

/// `add_path` among paths of one relation (same rows, no pathkeys).
fn add_path(list: &mut Vec<Path>, new: Path) {
    use std::cmp::Ordering::*;
    let mut insert_at = 0;
    let mut i = 0;
    while i < list.len() {
        let old = &list[i];
        let remove_old = match compare(&new, old, FUZZ) {
            Less => true,
            Greater => return,
            Equal if compare(&new, old, 1.0000000001) == Less => true,
            Equal => return,
        };
        if remove_old {
            list.remove(i);
        } else {
            i += 1;
        }
    }
    for (j, old) in list.iter().enumerate() {
        if new.disabled > old.disabled
            || (new.disabled == old.disabled && new.est.total >= old.est.total)
        {
            insert_at = j + 1;
        }
    }
    list.insert(insert_at, new);
}

/// `set_cheapest`: the cheapest total cost.
fn cheapest(list: &[Path]) -> Path {
    let mut best = &list[0];
    for p in &list[1..] {
        let better = if p.disabled != best.disabled {
            p.disabled < best.disabled
        } else {
            p.est.total < best.est.total
                || (p.est.total == best.est.total && p.est.startup < best.est.startup)
        };
        if better {
            best = p;
        }
    }
    best.clone()
}

/// A join relation of a problem: its items (bitmask), relations, rows
/// and paths.
struct JoinRel {
    mask: u32,
    relids: BTreeSet<usize>,
    rows: f64,
    paths: Vec<Path>,
}

struct Solver<'s, 'a> {
    est: &'s Estimator<'a>,
    plans: &'a HashMap<usize, Plan>,
    clauses: &'a [Expr],
    /// Per clause: an operator clause a hash join could use.
    hashop: Vec<bool>,
    en: Enable,
}

impl<'a> Solver<'_, 'a> {
    fn exprs(&self, ids: &[usize]) -> Vec<&'a Expr> {
        ids.iter().map(|&i| &self.clauses[i]).collect()
    }

    /// `cost_rescan` of a path.
    fn rescan(&self, p: &Path) -> (f64, f64) {
        match &*p.shape {
            Shape::Rel(r) => self.est.rescan(&self.plans[r], p.est, LVL),
            Shape::Join {
                method: Method::Hash { batches },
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
        matches!(&*p.shape, Shape::Rel(r) if matches!(
            self.plans[r],
            Plan::FunctionScan { .. } | Plan::CteScan { .. } | Plan::WorkTableScan { .. }
        ))
    }

    /// The hash clauses among `ids` for these sides (`hash_inner_and_outer`).
    fn hash_clauses(
        &self,
        ids: &[usize],
        outer: &BTreeSet<usize>,
        inner: &BTreeSet<usize>,
    ) -> Vec<(usize, bool)> {
        let mut out = Vec::new();
        for &i in ids {
            if !self.hashop[i] {
                continue;
            }
            let Expr::Op(o) = &self.clauses[i] else {
                continue;
            };
            let (l, r) = (varnos(&o.args[0]), varnos(&o.args[1]));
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

    /// The paths joining `o` and `i` (`add_paths_to_joinrel`): `quals`
    /// are evaluated at the join, `filter` (outer joins) after it; only
    /// `quals` can be hash clauses.
    #[allow(clippy::too_many_arguments)]
    fn add_paths(
        &self,
        list: &mut Vec<Path>,
        jointype: JoinType,
        o: &Path,
        orels: &BTreeSet<usize>,
        i: &Path,
        irels: &BTreeSet<usize>,
        quals: &[usize],
        filter: &[usize],
        rows: f64,
    ) {
        let cp = self.est.cp;
        let all: Vec<&'a Expr> = self
            .exprs(quals)
            .into_iter()
            .chain(self.exprs(filter))
            .collect();
        let join = |method, inner: &Path, hash: Vec<(usize, bool)>, est, disabled| {
            let hashed: Vec<usize> = hash.iter().map(|h| h.0).collect();
            Path {
                disabled: o.disabled + inner.disabled + disabled,
                est,
                shape: Rc::new(Shape::Join {
                    method,
                    jointype,
                    outer: o.shape.clone(),
                    inner: inner.shape.clone(),
                    hash,
                    joinqual: quals
                        .iter()
                        .copied()
                        .filter(|q| !hashed.contains(q))
                        .collect(),
                    qual: filter.to_vec(),
                }),
            }
        };
        // match_unsorted_outer (no nested loop can do RIGHT or FULL)
        if matches!(jointype, JoinType::Inner | JoinType::Left) {
            let qc = self.est.qual_cost(all.iter().copied());
            let e = cp.nestloop(o.est, i.est, self.rescan(i), rows, qc);
            add_path(
                list,
                join(Method::Nest, i, Vec::new(), e, !self.en.nestloop as u32),
            );
            if self.en.nestloop && self.en.material && !self.materializes(i) {
                let m = cp.material(i.est);
                let e = cp.nestloop(o.est, m, cp.rescan_of(Rescan::Materialized, m), rows, qc);
                add_path(list, join(Method::NestMat, i, Vec::new(), e, 0));
            }
        }
        // hash_inner_and_outer
        if self.en.hashjoin || jointype == JoinType::Full {
            let hash = self.hash_clauses(quals, orels, irels);
            if !hash.is_empty() {
                let hc: Vec<&'a Expr> = hash.iter().map(|h| &self.clauses[h.0]).collect();
                let keys: Vec<&Expr> = hash
                    .iter()
                    .map(|&(c, swap)| match &self.clauses[c] {
                        Expr::Op(op) => &op.args[if swap { 0 } else { 1 }],
                        e => e,
                    })
                    .collect();
                let others: Vec<&'a Expr> = quals
                    .iter()
                    .filter(|q| !hash.iter().any(|h| h.0 == **q))
                    .map(|&q| &self.clauses[q])
                    .chain(self.exprs(filter))
                    .collect();
                let (e, batches) = self
                    .est
                    .hashjoin_est(o.est, i.est, &hc, &others, &keys, rows, LVL);
                add_path(
                    list,
                    join(
                        Method::Hash { batches },
                        i,
                        hash,
                        e,
                        !self.en.hashjoin as u32,
                    ),
                );
            }
        }
    }

    fn item(&self, it: &Item) -> Result<(Path, BTreeSet<usize>)> {
        let mut rels = BTreeSet::new();
        item_rels(it, &mut rels);
        let path = match it {
            Item::Rel(r) => Path {
                disabled: 0,
                est: self.est.est(&self.plans[r], LVL),
                shape: Rc::new(Shape::Rel(*r)),
            },
            Item::Outer(o) => self.outer_join(o)?,
        };
        Ok((path, rels))
    }

    /// A merge-joinable clause between these sides (`select_mergejoin_clauses`).
    fn mergeable(&self, c: usize, a: &BTreeSet<usize>, b: &BTreeSet<usize>) -> bool {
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

    fn outer_join(&self, oj: &OuterJoin) -> Result<Path> {
        let (l, lrels) = self.side(&oj.left)?;
        let (r, rrels) = self.side(&oj.right)?;
        // a RIGHT join is a LEFT join the other way around
        let ((a, arels), (b, brels), jt) = match oj.jointype {
            JoinType::Right => ((r, rrels), (l, lrels), JoinType::Left),
            jt => ((l, lrels), (r, rrels), jt),
        };
        let rows = self.est.join_rows(
            jt,
            a.est.rows,
            b.est.rows,
            &self.exprs(&oj.on),
            &self.exprs(&oj.filter),
            LVL,
        );
        let mut list = Vec::new();
        self.add_paths(
            &mut list, jt, &a, &arels, &b, &brels, &oj.on, &oj.filter, rows,
        );
        let swapped = if jt == JoinType::Left {
            JoinType::Right
        } else {
            jt
        };
        self.add_paths(
            &mut list, swapped, &b, &brels, &a, &arels, &oj.on, &oj.filter, rows,
        );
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
            // ponytail: a FULL join stock merges runs as a nested loop.
            let qc = self
                .est
                .qual_cost(self.exprs(&oj.on).into_iter().chain(self.exprs(&oj.filter)));
            let e = self
                .est
                .cp
                .nestloop(a.est, b.est, self.rescan(&b), rows, qc);
            list.push(Path {
                disabled: a.disabled + b.disabled,
                est: e,
                shape: Rc::new(Shape::Join {
                    method: Method::Nest,
                    jointype: jt,
                    outer: a.shape.clone(),
                    inner: b.shape.clone(),
                    hash: Vec::new(),
                    joinqual: oj.on.clone(),
                    qual: oj.filter.clone(),
                }),
            });
        }
        Ok(cheapest(&list))
    }

    fn side(&self, p: &Problem) -> Result<(Path, BTreeSet<usize>)> {
        let mut rels = BTreeSet::new();
        problem_rels(p, &mut rels);
        Ok((self.solve(p)?, rels))
    }

    /// The cheapest path of a join problem (`standard_join_search`).
    fn solve(&self, p: &Problem) -> Result<Path> {
        let base: Vec<(Path, BTreeSet<usize>)> = p
            .items
            .iter()
            .map(|it| self.item(it))
            .collect::<Result<_>>()?;
        let mut rels: Vec<JoinRel> = Vec::new();
        let mut by_mask: HashMap<u32, usize> = HashMap::new();
        let mut levels: Vec<Vec<usize>> = vec![Vec::new(), Vec::new()];
        for (k, (path, relids)) in base.into_iter().enumerate() {
            by_mask.insert(1 << k, rels.len());
            levels[1].push(rels.len());
            rels.push(JoinRel {
                mask: 1 << k,
                rows: path.est.rows,
                relids,
                paths: vec![path],
            });
        }
        // the items each clause reads
        let masks: Vec<(usize, u32)> = p
            .clauses
            .iter()
            .map(|&c| {
                let r = varnos(&self.clauses[c]);
                let m = (0..rels.len())
                    .filter(|&k| !rels[k].relids.is_disjoint(&r))
                    .fold(0, |m, k| m | 1 << k);
                (c, m)
            })
            .collect();
        let n = rels.len();
        let has_joininfo = |m: u32| masks.iter().any(|&(_, cm)| cm & m != 0 && cm & !m != 0);
        let relevant = |a: u32, b: u32| {
            masks
                .iter()
                .any(|&(_, cm)| cm & a != 0 && cm & !a != 0 && cm & b != 0)
        };
        for level in 2..=n {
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
            if pairs.is_empty() {
                for &old in &levels[level - 1] {
                    for &o in &levels[1] {
                        if rels[old].mask & rels[o].mask == 0 {
                            pairs.push((old, o));
                        }
                    }
                }
            }
            for (r1, r2) in pairs {
                self.make_join_rel(&mut rels, &mut by_mask, &mut levels[level], &masks, r1, r2);
            }
        }
        let top = &rels[by_mask[&((1u32 << n) - 1)]];
        let mut best = cheapest(&top.paths);
        if !p.consts.is_empty() {
            let mut relids = BTreeSet::new();
            problem_rels(p, &mut relids);
            if p.consts.iter().any(|&c| is_const_false(&self.clauses[c])) {
                best = Path {
                    disabled: best.disabled,
                    est: Est {
                        width: best.est.width,
                        ..Est::default()
                    },
                    shape: Rc::new(Shape::Dummy(best.shape.clone(), relids)),
                };
            } else if let Shape::Join {
                method,
                jointype,
                outer,
                inner,
                hash,
                joinqual,
                qual,
            } = &*best.shape
            {
                best.shape = Rc::new(Shape::Join {
                    method: *method,
                    jointype: *jointype,
                    outer: outer.clone(),
                    inner: inner.clone(),
                    hash: hash.clone(),
                    joinqual: joinqual.iter().chain(&p.consts).copied().collect(),
                    qual: qual.clone(),
                });
            }
        }
        Ok(best)
    }

    /// `make_join_rel` of `r1` and `r2`.
    fn make_join_rel(
        &self,
        rels: &mut Vec<JoinRel>,
        by_mask: &mut HashMap<u32, usize>,
        level: &mut Vec<usize>,
        masks: &[(usize, u32)],
        r1: usize,
        r2: usize,
    ) {
        let (m1, m2) = (rels[r1].mask, rels[r2].mask);
        let m = m1 | m2;
        let restrict: Vec<usize> = masks
            .iter()
            .filter(|&&(_, cm)| cm & !m == 0 && cm & !m1 != 0 && cm & !m2 != 0)
            .map(|&(c, _)| c)
            .collect();
        let j = match by_mask.get(&m) {
            Some(&j) => j,
            None => {
                let rows = clamp_row_est(
                    rels[r1].rows
                        * rels[r2].rows
                        * self.est.selectivity(&self.exprs(&restrict), LVL),
                );
                let relids = rels[r1].relids.union(&rels[r2].relids).copied().collect();
                rels.push(JoinRel {
                    mask: m,
                    relids,
                    rows,
                    paths: Vec::new(),
                });
                by_mask.insert(m, rels.len() - 1);
                level.push(rels.len() - 1);
                rels.len() - 1
            }
        };
        let rows = rels[j].rows;
        let mut list = std::mem::take(&mut rels[j].paths);
        for (a, b) in [(r1, r2), (r2, r1)] {
            let (pa, pb) = (cheapest(&rels[a].paths), cheapest(&rels[b].paths));
            self.add_paths(
                &mut list,
                JoinType::Inner,
                &pa,
                &rels[a].relids,
                &pb,
                &rels[b].relids,
                &restrict,
                &[],
                rows,
            );
        }
        rels[j].paths = list;
    }
}

impl Planner<'_, '_> {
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
        let mut all = BTreeSet::new();
        from.iter().for_each(|n| rels_of(n, &mut all));
        for &r in &all {
            let lateral = match &q.rte(r).kind {
                RteKind::Function { functions, .. } => functions
                    .iter()
                    .any(|f| f.funcexpr.vars().iter().any(|v| v.varno != r)),
                RteKind::Subquery(sq) => {
                    let mut found = false;
                    walk_query(sq, 1, &mut |e, depth| {
                        found |= matches!(e, Expr::Var(v) if v.varlevelsup == depth);
                        !found
                    });
                    found
                }
                _ => false,
            };
            if lateral {
                return None;
            }
        }
        let mut pool = Vec::new();
        let mut consts = Vec::new();
        if let Some(w) = q.jointree.quals.clone() {
            let mut cs = Vec::new();
            conjuncts(w, &mut cs);
            for c in cs {
                if c.vars().is_empty() {
                    consts.push(c);
                } else {
                    pool.push(c);
                }
            }
        }
        let mut b = Build {
            clauses: Vec::new(),
            pushed: HashMap::new(),
            too_big: false,
        };
        let nodes: Vec<&JoinNode> = from.iter().collect();
        let top = b.problem(&nodes, pool);
        if b.too_big {
            return None;
        }
        for (r, qs) in b.pushed {
            self.pushed.entry(r).or_default().extend(qs);
        }
        top_quals.extend(consts);
        let mut rels = Vec::new();
        collect_rels(&top, &mut rels);
        Some(JoinSearch {
            top,
            clauses: b.clauses,
            rels,
        })
    }

    /// The cheapest join plan of `s` (after `prepare_scans`).
    pub(super) fn plan_join_search(&mut self, s: JoinSearch) -> Result<Plan> {
        let mut plans = HashMap::new();
        for &r in &s.rels {
            let (plan, params) = self.scan(r)?;
            if !params.is_empty() {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unexpected LATERAL reference in a join search"
                ));
            }
            plans.insert(r, plan);
        }
        let env = self.g.env.expect("join search needs costs");
        let cat = self.cat;
        let best = {
            let g = &*self.g;
            let mut est = Estimator::new(cat, env.cluster, env.cp);
            est.ctes = (g.ctes.iter().enumerate())
                .map(|(i, c)| Some((c.as_ref()?, g.cte_info.get(i)?.1)))
                .collect();
            let hashop = s.clauses.iter().map(|c| hashable_op(cat, c)).collect();
            let solver = Solver {
                est: &est,
                plans: &plans,
                clauses: &s.clauses,
                hashop,
                en: env.enable,
            };
            solver.solve(&s.top)?
        };
        Ok(build(cat, &best.shape, &mut plans, &s.clauses))
    }
}

/// An `a op b` clause a hash join can use (`check_hashjoinable`): `op`
/// has hash support we can run and nothing is volatile.
fn hashable_op(cat: &catalog::CatalogSnapshot, c: &Expr) -> bool {
    let Expr::Op(o) = c else { return false };
    o.kind == OpKind::Op
        && o.args.len() == 2
        && !POLYMORPHIC_EQ.contains(&o.opno)
        && crate::exec::hashjoin::hash_procs(cat, o.opno).is_some_and(|(l, r)| {
            crate::exec::expr::function(cat, l).is_ok()
                && crate::exec::expr::function(cat, r).is_ok()
        })
        && !func_volatility(cat, c, b'v')
}

/// `c` with its arguments swapped (`commute_op_clause`).
fn commute(cat: &catalog::CatalogSnapshot, c: &Expr) -> Expr {
    let mut e = c.clone();
    if let Expr::Op(o) = &mut e
        && let Some(com) = cat.oper(o.opno).map(|op| op.oprcom)
    {
        o.opno = com;
        o.opfuncid = cat.oper(com).map_or(0, |op| op.oprcode);
        o.args.swap(0, 1);
    }
    e
}

/// The plan of a join path (`create_join_plan`).
fn build(
    cat: &catalog::CatalogSnapshot,
    s: &Shape,
    plans: &mut HashMap<usize, Plan>,
    clauses: &[Expr],
) -> Plan {
    let exprs = |ids: &[usize]| ids.iter().map(|&i| clauses[i].clone()).collect::<Vec<_>>();
    match s {
        Shape::Rel(r) => plans.remove(r).expect("scan planned once"),
        Shape::Dummy(inner, relids) => dummy(&build(cat, inner, plans, clauses), relids.clone()),
        Shape::Join {
            method,
            jointype,
            outer,
            inner,
            hash,
            joinqual,
            qual,
        } => {
            let outer = Box::new(build(cat, outer, plans, clauses));
            let inner = build(cat, inner, plans, clauses);
            match method {
                Method::Hash { .. } => Plan::HashJoin {
                    jointype: *jointype,
                    outer,
                    inner: Box::new(Plan::Hash {
                        child: Box::new(inner),
                    }),
                    hashclauses: hash
                        .iter()
                        .map(|&(c, swap)| {
                            if swap {
                                commute(cat, &clauses[c])
                            } else {
                                clauses[c].clone()
                            }
                        })
                        .collect(),
                    joinqual: exprs(joinqual),
                    qual: exprs(qual),
                },
                _ => Plan::NestLoop {
                    jointype: *jointype,
                    outer,
                    inner: Box::new(if *method == Method::NestMat {
                        Plan::Material {
                            child: Box::new(inner),
                        }
                    } else {
                        inner
                    }),
                    joinqual: exprs(joinqual),
                    qual: exprs(qual),
                    params: Vec::new(),
                },
            }
        }
    }
}
