//! Proofs that a relation yields at most one row per value of some join
//! columns (plan/analyzejoins.c `rel_supports_distinctness`,
//! `rel_is_distinct_for`, `query_supports_distinctness`,
//! `query_is_distinct_for`; path/indxpath.c
//! `relation_has_unique_index_for`), for `innerrel_is_unique`; and the
//! join removals built on them: left joins, unique semi joins and
//! self-joins (analyzejoins.c `remove_useless_self_joins`, matched against
//! upstream's jointree-based version).

use super::HashMap;
use super::equivclass::{self, Ecs, Em};
use super::wincond::{equality_compatible, nondeterministic};
use crate::nodes::*;
use catalog::CatalogSnapshot;
use parser::ast::JoinType;
use std::collections::BTreeSet;
use storage::Oid;

const BTREE_AM_OID: Oid = 403;
const BT_EQUAL: i16 = 3;

/// A base relation distinctness can be proven for.
pub(super) enum Distinct<'a> {
    /// A plain table and its restriction quals (`baserestrictinfo`).
    Table { relid: Oid, quals: Vec<Expr> },
    /// A subquery in FROM.
    Subquery(&'a Query),
}

/// A mergejoinable equality between an outer expression and `inner`, an
/// expression of the relation tested.
pub(super) struct JoinCol<'e> {
    pub op: &'e OpExpr,
    pub inner: &'e Expr,
}

/// `collations_agree_on_equality`.
pub(super) fn collations_agree(cat: &CatalogSnapshot, a: Oid, b: Oid) -> bool {
    a == 0 || b == 0 || a == b || !(nondeterministic(cat, a) || nondeterministic(cat, b))
}

/// Whether `opno` is the equality of btree opfamily `family` (in its
/// `mergeopfamilies`).
pub(super) fn merge_family(cat: &CatalogSnapshot, opno: Oid, family: Oid) -> bool {
    cat.amops_of(opno).any(|a| {
        a.amopmethod == BTREE_AM_OID && a.amopstrategy == BT_EQUAL && a.amopfamily == family
    })
}

/// `rel_supports_distinctness`.
pub(super) fn supports_distinctness(cat: &CatalogSnapshot, d: &Distinct) -> bool {
    match d {
        Distinct::Table { relid, .. } => cat
            .indexes_of(*relid)
            .any(|i| i.indisunique && i.indimmediate && i.indisvalid && i.indpred.is_none()),
        Distinct::Subquery(q) => query_supports_distinctness(q),
    }
}

/// `rel_is_distinct_for`: relation `rti` has one row per value of the
/// `cols` it is joined on.
pub(super) fn is_distinct_for(
    cat: &CatalogSnapshot,
    rti: usize,
    d: &Distinct,
    cols: &[JoinCol],
) -> bool {
    match d {
        Distinct::Table { relid, quals } => unique_index_for(cat, rti, *relid, quals, cols),
        Distinct::Subquery(q) => {
            let dc: Vec<(i16, Oid, Oid)> = cols
                .iter()
                .filter_map(|c| match super::cost::strip(c.inner) {
                    Expr::Var(v) if v.varno == rti && v.varlevelsup == 0 => {
                        Some((v.varattno, c.op.opno, c.op.inputcollid))
                    }
                    _ => None,
                })
                .collect();
            query_is_distinct_for(cat, q, &dc)
        }
    }
}

/// `relation_has_unique_index_for`: a unique index whose every key column
/// is equated to an outer expression by `cols`, or to a constant by a
/// restriction qual.
fn unique_index_for(
    cat: &CatalogSnapshot,
    rti: usize,
    relid: Oid,
    quals: &[Expr],
    cols: &[JoinCol],
) -> bool {
    unique_index_extra(cat, rti, relid, quals, cols).is_some()
}

/// [`unique_index_for`], giving the restriction quals the proof used
/// (`extra_clauses`); join columns are tried first.
fn unique_index_extra<'q>(
    cat: &CatalogSnapshot,
    rti: usize,
    relid: Oid,
    quals: &'q [Expr],
    cols: &[JoinCol],
) -> Option<Vec<&'q Expr>> {
    let mut all: Vec<(JoinCol, Option<&'q Expr>)> = (cols.iter())
        .map(|c| {
            let jc = JoinCol {
                op: c.op,
                inner: c.inner,
            };
            (jc, None)
        })
        .collect();
    for q in quals {
        let Expr::Op(op) = q else { continue };
        if op.kind != OpKind::Op || op.args.len() != 2 {
            continue;
        }
        if !cat.oper(op.opno).is_some_and(|o| o.oprcanmerge)
            || super::cost::func_volatility(cat, q, b'v')
        {
            continue;
        }
        let (l, r) = (op.args[0].vars(), op.args[1].vars());
        let lvl0 = |vs: &[&Var]| vs.iter().any(|v| v.varlevelsup == 0);
        let inner = match (lvl0(&l), lvl0(&r)) {
            (false, true) => &op.args[1],
            (true, false) => &op.args[0],
            _ => continue,
        };
        all.push((JoinCol { op, inner }, Some(q)));
    }
    if all.is_empty() {
        return None;
    }
    cat.indexes_of(relid).find_map(|ind| {
        if !ind.indisunique || !ind.indimmediate || !ind.indisvalid || ind.indpred.is_some() {
            return None;
        }
        // RelationGetIndexExpressions
        let mut exprs = match &ind.indexprs {
            Some(s) => crate::nodes::read::string_to_list(s).ok()?,
            None => Vec::new(),
        };
        for e in &mut exprs {
            super::fold_consts(cat, e);
            crate::nodes::read::map_vars(e, 0, &mut |v, d| {
                (v.varlevelsup == d).then(|| {
                    Expr::Var(Var {
                        varno: rti,
                        ..v.clone()
                    })
                })
            });
        }
        let mut exprs = exprs.iter();
        let mut used = Vec::new();
        for c in 0..ind.indnkeyatts as usize {
            let attno = ind.indkey.get(c).copied().unwrap_or(0);
            let key = if attno == 0 {
                Some(exprs.next()?)
            } else {
                None
            };
            let family = (ind.indclass.get(c))
                .and_then(|oc| cat.opclass(*oc))
                .map(|oc| oc.opcfamily)?;
            let coll = ind.indcollation.get(c).copied().unwrap_or(0);
            // match_index_to_operand
            let (_, extra) = all.iter().find(|(jc, _)| {
                merge_family(cat, jc.op.opno, family)
                    && collations_agree(cat, coll, jc.op.inputcollid)
                    && match key {
                        None => matches!(super::cost::strip(jc.inner),
                            Expr::Var(v) if v.varno == rti && v.varattno == attno),
                        Some(k) => super::cost::strip(jc.inner) == super::cost::strip(k),
                    }
            })?;
            used.extend(*extra);
        }
        Some(used)
    })
}

/// `query_supports_distinctness`.
pub(crate) fn query_supports_distinctness(q: &Query) -> bool {
    let srfs = q.target_list.iter().any(|t| super::has_srf(&t.expr));
    if srfs && (q.distinct_clause.is_empty() || q.has_distinct_on) {
        return false;
    }
    !q.distinct_clause.is_empty()
        || !q.group_clause.is_empty()
        || !q.grouping_sets.is_empty()
        || q.has_aggs
        || q.having_qual.is_some()
        || q.set_operations.is_some()
}

/// `query_is_distinct_for`: `q`'s rows are distinct on the output columns
/// `cols` (column number, equality operator, its input collation).
pub(crate) fn query_is_distinct_for(
    cat: &CatalogSnapshot,
    q: &Query,
    cols: &[(i16, Oid, Oid)],
) -> bool {
    // every clause's column equated by a compatible operator and collation
    let covered = |sgcs: &[SortGroupClause]| {
        sgcs.iter().all(|sgc| {
            let Some(tle) =
                (q.target_list.iter()).find(|t| t.ressortgroupref == sgc.tle_sort_group_ref)
            else {
                return false;
            };
            cols.iter().any(|&(colno, opno, coll)| {
                colno == tle.resno
                    && equality_compatible(cat, opno, sgc.eqop)
                    && collations_agree(cat, coll, tle.expr.collation())
            })
        })
    };
    let srfs = q.target_list.iter().any(|t| super::has_srf(&t.expr));
    if !q.distinct_clause.is_empty() && !(srfs && q.has_distinct_on) && covered(&q.distinct_clause)
    {
        return true;
    }
    if srfs {
        return false;
    }
    if !q.group_clause.is_empty() && q.grouping_sets.is_empty() {
        if covered(&q.group_clause) {
            return true;
        }
    } else if !q.grouping_sets.is_empty() {
        if !q.group_clause.is_empty() {
            return false;
        }
        if q.group_distinct {
            return true;
        }
        return crate::analyze::expand_grouping_sets(&q.grouping_sets, false, None)
            .is_some_and(|s| s.len() == 1);
    } else if q.has_aggs || q.having_qual.is_some() {
        return true;
    }
    if let Some(op) = &q.set_operations
        && !op.all
    {
        let cols_ok = (q.target_list.iter())
            .filter(|t| !t.resjunk)
            .zip(&op.group_clauses)
            .all(|(tle, sgc)| {
                cols.iter().any(|&(colno, opno, coll)| {
                    colno == tle.resno
                        && equality_compatible(cat, opno, sgc.eqop)
                        && collations_agree(cat, coll, tle.expr.collation())
                })
            });
        if cols_ok {
            return true;
        }
    }
    false
}

/// The `Distinct` of base relation `rti` with restriction quals `quals`,
/// if distinctness could be proven for it (`rel_supports_distinctness`;
/// plancat.c: no indexes of a traditional inheritance parent).
fn distinct_of<'q>(
    cat: &CatalogSnapshot,
    q: &'q Query,
    rti: usize,
    quals: Vec<Expr>,
) -> Option<Distinct<'q>> {
    let d = match &q.rte(rti).kind {
        RteKind::Relation {
            relid,
            relkind,
            inh,
        } if !(*inh && *relkind != b'p' && cat.rel(*relid).is_some_and(|r| r.relhassubclass)) => {
            Distinct::Table {
                relid: *relid,
                quals,
            }
        }
        RteKind::Subquery(sq) => Distinct::Subquery(sq),
        _ => return None,
    };
    supports_distinctness(cat, &d).then_some(d)
}

fn level0_varnos(e: &Expr) -> BTreeSet<usize> {
    (e.vars().iter())
        .filter(|v| v.varlevelsup == 0)
        .map(|v| v.varno)
        .collect()
}

/// Whether relation `rti` is distinct for the conjuncts `quals` of the join
/// it is the righthand side of: those reading only it restrict it, the
/// mergejoinable `outer op inner` ones are its join columns
/// (`join_is_removable`'s clause search, `clause_sides_match_join`).
fn unique_for_join(cat: &CatalogSnapshot, q: &Query, rti: usize, quals: &Option<Expr>) -> bool {
    let mut cs = Vec::new();
    if let Some(e) = quals.clone() {
        super::conjuncts(e, &mut cs);
    }
    let only_inner = BTreeSet::from([rti]);
    let (restrict, join): (Vec<Expr>, Vec<Expr>) =
        cs.into_iter().partition(|c| level0_varnos(c) == only_inner);
    let Some(d) = distinct_of(cat, q, rti, restrict) else {
        return false;
    };
    let mut cols = Vec::new();
    for c in &join {
        let Expr::Op(op) = c else { continue };
        if op.kind != OpKind::Op
            || op.args.len() != 2
            || !cat.oper(op.opno).is_some_and(|o| o.oprcanmerge)
            || super::cost::func_volatility(cat, c, b'v')
        {
            continue;
        }
        let (l, r) = (level0_varnos(&op.args[0]), level0_varnos(&op.args[1]));
        let inner = if l == only_inner && !r.contains(&rti) {
            &op.args[0]
        } else if r == only_inner && !l.contains(&rti) {
            &op.args[1]
        } else {
            continue;
        };
        cols.push(JoinCol { op, inner });
    }
    is_distinct_for(cat, rti, &d, &cols)
}

/// How many times `q` reads relation `rti` outside the quals `own` of the
/// join that is its only use (`attr_needed`, `ph_needed`; lateral
/// references included).
fn uses_outside(q: &Query, rti: usize, own: &Option<Expr>) -> bool {
    let count = |e: &Expr, base: u32| {
        let mut n = 0usize;
        walk_expr(e, base, &mut |e, depth| {
            if let Expr::Var(v) = e
                && v.varno == rti
                && v.varlevelsup == depth
            {
                n += 1;
            }
            true
        });
        n
    };
    let mut total = 0;
    for e in q.exprs() {
        total += count(e, 0);
    }
    for (i, rte) in q.rtable.iter().enumerate() {
        if i + 1 != rti
            && let RteKind::Subquery(sq) = &rte.kind
        {
            super::walk_lateral(sq, &mut |e, depth| {
                if let Expr::Var(v) = e
                    && v.varno == rti
                    && v.varlevelsup == depth
                {
                    total += 1;
                }
                true
            });
        }
    }
    // its own quals, and the placeholders computed at its scan
    let rte = q.rte(rti);
    let own_n: usize = (own.iter())
        .chain(&rte.security_quals)
        .chain(rte.tablesample.iter().flat_map(|t| t.exprs()))
        .chain(
            q.placeholders
                .iter()
                .filter(|p| p.rti == rti)
                .map(|p| &p.expr),
        )
        .map(|e| count(e, 0))
        .sum();
    total > own_n
}

/// The relation of a left join `join_is_removable` proves removable: its
/// righthand side is one relation, distinct for the join quals, read
/// nowhere else.
fn removable_left_join(cat: &CatalogSnapshot, q: &Query, n: &JoinNode) -> Option<usize> {
    let JoinNode::Join(j) = n else { return None };
    if j.jointype == JoinType::Left
        && let JoinNode::Rel(inner) = j.rarg
        && inner != q.result_relation
        && !uses_outside(q, inner, &j.quals)
        && unique_for_join(cat, q, inner, &j.quals)
    {
        return Some(inner);
    }
    removable_left_join(cat, q, &j.larg).or_else(|| removable_left_join(cat, q, &j.rarg))
}

/// `remove_join_from_jointree`: the left join with righthand side `inner`
/// becomes its lefthand input (its ON quals can only have chosen which
/// righthand rows join). The join's rtindex.
fn remove_join(n: &mut JoinNode, inner: usize) -> Option<usize> {
    let JoinNode::Join(j) = n else { return None };
    if j.jointype == JoinType::Left && j.rarg == JoinNode::Rel(inner) {
        let rti = j.rtindex;
        let larg = std::mem::replace(&mut j.larg, JoinNode::Rel(0));
        *n = larg;
        return Some(rti);
    }
    remove_join(&mut j.larg, inner).or_else(|| remove_join(&mut j.rarg, inner))
}

/// A semi join whose righthand side is one relation distinct for the join
/// quals (`reduce_unique_semijoins`).
fn unique_semijoin(cat: &CatalogSnapshot, q: &Query, n: &JoinNode) -> Option<usize> {
    let JoinNode::Join(j) = n else { return None };
    if j.jointype == JoinType::Semi
        && let JoinNode::Rel(inner) = j.rarg
        && unique_for_join(cat, q, inner, &j.quals)
    {
        return Some(inner);
    }
    unique_semijoin(cat, q, &j.larg).or_else(|| unique_semijoin(cat, q, &j.rarg))
}

/// The single-relation righthand sides of the semi joins left whose
/// relation could be distinct (`reduce_unique_semijoins` made their class
/// join clauses first, the lefthand member first, before any index path).
pub(super) fn semijoin_distinct_rhs(cat: &CatalogSnapshot, q: &Query) -> BTreeSet<usize> {
    fn walk(cat: &CatalogSnapshot, q: &Query, n: &JoinNode, out: &mut BTreeSet<usize>) {
        let JoinNode::Join(j) = n else { return };
        if j.jointype == JoinType::Semi
            && let JoinNode::Rel(inner) = j.rarg
            && distinct_of(cat, q, inner, Vec::new()).is_some()
        {
            out.insert(inner);
        }
        walk(cat, q, &j.larg, out);
        walk(cat, q, &j.rarg, out);
    }
    let mut out = BTreeSet::new();
    for n in &q.jointree.fromlist {
        walk(cat, q, n, &mut out);
    }
    out
}

/// `reduce_semijoin_in_jointree`.
fn reduce_semijoin(n: &mut JoinNode, inner: usize) -> bool {
    let JoinNode::Join(j) = n else { return false };
    if j.jointype == JoinType::Semi && j.rarg == JoinNode::Rel(inner) {
        j.jointype = JoinType::Inner;
        return true;
    }
    reduce_semijoin(&mut j.larg, inner) || reduce_semijoin(&mut j.rarg, inner)
}

/// query_planner's join simplification loop (planmain.c `restart`):
/// outer joins, semi joins and (`sje`: `enable_self_join_elimination`)
/// self joins, until none goes. A removed relation stays in the range
/// table, unscanned (`remove_rels_from_query_tree`).
pub(super) fn remove_useless_joins(cat: &CatalogSnapshot, q: &mut Query, sje: bool) {
    loop {
        remove_useless_outer_joins(cat, q);
        if !(sje && remove_useless_self_joins(cat, q)) {
            break;
        }
    }
}

/// `remove_useless_outer_joins` (until nothing more goes) and
/// `reduce_unique_semijoins`, on the join tree.
fn remove_useless_outer_joins(cat: &CatalogSnapshot, q: &mut Query) {
    while let Some(inner) =
        (q.jointree.fromlist.iter()).find_map(|n| removable_left_join(cat, q, n))
    {
        let Some(oj) = (q.jointree.fromlist.iter_mut()).find_map(|n| remove_join(n, inner)) else {
            break;
        };
        // (nothing reads the removed side above it: only its marks go)
        crate::nodes::nullingrels::remove_nulling(q, &BTreeSet::from([oj]), &BTreeSet::new());
        q.placeholders.retain(|p| p.rti != inner);
        for p in &mut q.placeholders {
            p.eval_at.remove(&inner);
        }
        let rte = &mut q.rtable[inner - 1];
        rte.security_quals.clear();
        rte.tablesample = None;
        if let RteKind::Relation { inh, .. } = &mut rte.kind {
            *inh = false;
        }
    }
    while let Some(inner) = (q.jointree.fromlist.iter()).find_map(|n| unique_semijoin(cat, q, n)) {
        if !(q.jointree.fromlist.iter_mut()).any(|n| reduce_semijoin(n, inner)) {
            break;
        }
    }
}

/// What self-join elimination reads of the join tree (the parts of
/// `deconstruct_jointree` it uses): equivalence classes, restriction
/// quals, special joins' sides and the joinlist levels.
#[derive(Default)]
struct SjeInfo {
    ecs: Ecs,
    /// `baserestrictinfo` of each relation.
    restrict: HashMap<usize, Vec<Expr>>,
    /// `syn_lefthand` and `syn_righthand` of each special join.
    special: Vec<(BTreeSet<usize>, BTreeSet<usize>)>,
    /// The relations of each joinlist level (a FULL JOIN's sides are
    /// levels of their own).
    levels: Vec<Vec<usize>>,
    /// Each join domain's parent domain, and the domain of each relation.
    parent: Vec<usize>,
    domain_of: HashMap<usize, usize>,
    /// Conjuncts in distribution order (bottom-up), with their domain.
    quals: Vec<(usize, Expr)>,
}

fn conj(e: &Option<Expr>) -> Vec<Expr> {
    let mut cs = Vec::new();
    if let Some(e) = e.clone() {
        super::conjuncts(e, &mut cs);
    }
    cs
}

impl SjeInfo {
    fn new_domain(&mut self, parent: usize) -> usize {
        self.parent.push(parent);
        self.parent.len() - 1
    }

    fn new_level(&mut self) -> usize {
        self.levels.push(Vec::new());
        self.levels.len() - 1
    }

    /// `deconstruct_recurse`, collecting.
    fn walk(&mut self, n: &JoinNode, d: usize, level: usize) {
        let j = match n {
            JoinNode::Rel(r) => {
                self.domain_of.insert(*r, d);
                self.levels[level].push(*r);
                return;
            }
            JoinNode::Join(j) => j,
        };
        let (mut l, mut r) = (BTreeSet::new(), BTreeSet::new());
        super::rels_of(&j.larg, &mut l);
        super::rels_of(&j.rarg, &mut r);
        // an outer join's quals of its nullable side alone filter that side
        let side_quals = |side: &BTreeSet<usize>| -> Vec<Expr> {
            (conj(&j.quals).into_iter())
                .filter(|c| {
                    let v = level0_varnos(c);
                    !v.is_empty() && v.is_subset(side)
                })
                .collect()
        };
        match j.jointype {
            JoinType::Inner | JoinType::Semi => {
                self.walk(&j.larg, d, level);
                self.walk(&j.rarg, d, level);
                self.quals
                    .extend(conj(&j.quals).into_iter().map(|c| (d, c)));
            }
            JoinType::Left | JoinType::Anti => {
                self.walk(&j.larg, d, level);
                let d2 = self.new_domain(d);
                self.walk(&j.rarg, d2, level);
                self.quals
                    .extend(side_quals(&r).into_iter().map(|c| (d2, c)));
            }
            JoinType::Right => {
                let d2 = self.new_domain(d);
                self.walk(&j.larg, d2, level);
                self.walk(&j.rarg, d, level);
                self.quals
                    .extend(side_quals(&l).into_iter().map(|c| (d2, c)));
            }
            _ => {
                let (dl, ll) = (self.new_domain(d), self.new_level());
                self.walk(&j.larg, dl, ll);
                let (dr, lr) = (self.new_domain(d), self.new_level());
                self.walk(&j.rarg, dr, lr);
            }
        }
        if j.jointype != JoinType::Inner {
            self.special.push((l, r));
        }
    }

    /// Whether relation `x` is in a join domain below `d` (on a nullable
    /// side within it).
    fn below(&self, x: usize, d: usize) -> bool {
        let Some(&(mut e)) = self.domain_of.get(&x) else {
            return false;
        };
        while e != 0 {
            e = self.parent[e];
            if e == d {
                return true;
            }
        }
        false
    }

    fn build(cat: &CatalogSnapshot, q: &Query) -> SjeInfo {
        let mut s = SjeInfo {
            parent: vec![0],
            levels: vec![Vec::new()],
            ..Default::default()
        };
        for n in &q.jointree.fromlist {
            s.walk(n, 0, 0);
        }
        s.quals
            .extend(conj(&q.jointree.quals).into_iter().map(|c| (0, c)));
        // distribute_qual_to_rels
        for (d, c) in std::mem::take(&mut s.quals) {
            let rels = level0_varnos(&c);
            if rels.is_empty() {
                continue;
            }
            let c = if rels.iter().any(|&x| s.below(x, d)) {
                c
            } else {
                match s.ecs.process(cat, c, d) {
                    Ok(()) => continue,
                    Err(c) => c,
                }
            };
            if let [x] = rels.iter().copied().collect::<Vec<_>>()[..]
                && s.domain_of.get(&x) == Some(&d)
            {
                s.restrict.entry(x).or_default().push(c);
            }
        }
        // generate_base_implied_equalities
        for d in 0..s.parent.len() {
            for c in s.ecs.base_clauses(cat, d) {
                if let [x] = level0_varnos(&c).into_iter().collect::<Vec<_>>()[..] {
                    s.restrict.entry(x).or_default().push(c);
                }
            }
        }
        s
    }

    /// `generate_join_implied_equalities` for outer relation `r` and inner
    /// `k`: one `r member = k member` per class over both.
    fn join_equalities(&self, cat: &CatalogSnapshot, r: usize, k: usize) -> Vec<Expr> {
        let is_var = |e: &Expr| matches!(super::cost::strip(e), Expr::Var(_));
        let mut out = Vec::new();
        for ec in self.ecs.0.iter().filter(|ec| !ec.has_const()) {
            let side = |x| {
                (ec.members.iter())
                    .filter(move |m: &&Em| m.relids.len() == 1 && m.relids.contains(&x))
            };
            let mut best: Option<(i32, &Em, &Em, Oid)> = None;
            'outer: for o in side(r) {
                for i in side(k) {
                    let Some(op) = equivclass::eq_op(cat, &ec.families, o.typ, i.typ) else {
                        continue;
                    };
                    let score = is_var(&o.expr) as i32
                        + is_var(&i.expr) as i32
                        + cat.oper(op).is_some_and(|x| x.oprcanhash) as i32;
                    if best.as_ref().is_none_or(|b| score > b.0) {
                        best = Some((score, o, i, op));
                        if score == 3 {
                            break 'outer;
                        }
                    }
                }
            }
            if let Some((_, o, i, op)) = best {
                let (o, i) = (o.expr.clone(), i.expr.clone());
                out.push(equivclass::make_eq(cat, op, ec.coll, o, i));
            }
        }
        out
    }
}

/// `e` with its level-0 Vars of relation `from` reading `to`
/// (`ChangeVarNodes` of an expression).
fn change_varno(e: &Expr, from: usize, to: usize) -> Expr {
    let mut e = e.clone();
    crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
        (v.varno == from && v.varlevelsup == d).then(|| {
            Expr::Var(Var {
                varno: to,
                ..v.clone()
            })
        })
    });
    e
}

/// The relations of a joinlist level self-join elimination can merge
/// (`remove_self_joins_recurse`), in rtindex order, with their table and
/// checking user.
fn sje_candidates(cat: &CatalogSnapshot, q: &Query, rels: &[usize]) -> Vec<(usize, Oid, Oid)> {
    let mut out: Vec<(usize, Oid, Oid)> = (rels.iter().copied())
        .filter_map(|rti| {
            let rte = q.rte(rti);
            let RteKind::Relation {
                relid,
                relkind: b'r',
                inh,
            } = rte.kind
            else {
                return None;
            };
            let inh = inh && cat.rel(relid).is_some_and(|c| c.relhassubclass);
            let target = rti == q.result_relation || rti == q.merge_target_relation;
            let user = rte.perm.as_ref().map_or(0, |p| p.check_as);
            (!inh && rte.tablesample.is_none() && !target).then_some((rti, relid, user))
        })
        .collect();
    out.sort_by_key(|c| c.0);
    out
}

/// Relations `r` < `k` of one table whose join quals prove each row of
/// `r` matches only itself in `k` (`remove_self_joins_one_group`'s tests).
fn self_join_removable(cat: &CatalogSnapshot, q: &Query, s: &SjeInfo, r: usize, k: usize) -> bool {
    // both on the same side of every outer join
    if (s.special.iter())
        .any(|(l, rr)| l.contains(&k) != l.contains(&r) || rr.contains(&k) != rr.contains(&r))
    {
        return false;
    }
    // row marks of one strength (an unlocked relation of a locking query
    // has a ROW_MARK_REFERENCE one)
    let mark = |x| q.row_marks.iter().find(|m| m.rti == x).map(|m| m.strength);
    if mark(r) != mark(k) {
        return false;
    }
    let restrictlist = s.join_equalities(cat, r, k);
    // split_selfjoin_quals: the `x = x` ones
    let cols: Vec<JoinCol> = (restrictlist.iter())
        .filter_map(|c| match c {
            Expr::Op(o)
                if super::cost::strip(&o.args[0])
                    == &change_varno(super::cost::strip(&o.args[1]), k, r) =>
            {
                Some(JoinCol {
                    op: o,
                    inner: &o.args[1],
                })
            }
            _ => None,
        })
        .collect();
    let RteKind::Relation { relid, .. } = q.rte(k).kind else {
        return false;
    };
    let none = Vec::new();
    let kquals = s.restrict.get(&k).unwrap_or(&none);
    // (with no `x = x` quals the restrictions alone may prove it)
    if restrictlist.is_empty() {
        return false;
    }
    let Some(uclauses) = unique_index_extra(cat, k, relid, kquals, &cols) else {
        return false;
    };
    // match_unique_clauses: `r` has the restrictions the proof used
    let rquals = s.restrict.get(&r).unwrap_or(&none);
    (uclauses.iter()).all(|c| rquals.contains(&change_varno(c, k, r)))
}

/// The kept relation and its table.
type Kept = (usize, Oid);

enum Rm {
    NotHere,
    /// This node was the relation.
    Gone,
    /// Quals of a join that went, still to place.
    Up(Vec<Expr>),
    Done,
    /// They would have to go to a FULL JOIN side.
    Fail,
}

/// `remove_rel_from_jointree`: a join one of whose sides was relation
/// `r` becomes its other side, its quals going to the nearest enclosing
/// join that can take them: an inner join, or an outer join's nullable
/// side (a qual of that side alone filters it as the ON clause would).
/// ponytail: stock keeps them in a FromExpr in place; we give up below a
/// FULL JOIN.
fn remove_rel(n: &mut JoinNode, r: usize) -> Rm {
    let j = match n {
        JoinNode::Rel(x) if *x == r => return Rm::Gone,
        JoinNode::Rel(_) => return Rm::NotHere,
        JoinNode::Join(j) => j,
    };
    let (res, left) = match remove_rel(&mut j.larg, r) {
        Rm::NotHere => (remove_rel(&mut j.rarg, r), false),
        x => (x, true),
    };
    match res {
        Rm::Gone if j.jointype == JoinType::Inner => {
            let qs = conj(&j.quals);
            let other = if left { &mut j.rarg } else { &mut j.larg };
            *n = std::mem::replace(other, JoinNode::Rel(0));
            Rm::Up(qs)
        }
        Rm::Gone => Rm::Fail,
        Rm::Up(qs) => {
            let takes = match j.jointype {
                JoinType::Inner => true,
                JoinType::Left | JoinType::Semi | JoinType::Anti => !left,
                JoinType::Right => left,
                _ => return Rm::Fail,
            };
            if takes {
                prepend(&mut j.quals, qs);
                Rm::Done
            } else {
                Rm::Up(qs)
            }
        }
        x => x,
    }
}

/// `merge_quals`: `lower` first.
fn prepend(quals: &mut Option<Expr>, lower: Vec<Expr>) {
    // a constant TRUE (`ON true`) adds nothing
    let mut cs: Vec<Expr> = (lower.into_iter())
        .filter(|c| !matches!(c, Expr::Const(k) if k.value.as_ref().is_some_and(|d| d.as_bool())))
        .collect();
    if cs.is_empty() {
        return;
    }
    cs.extend(conj(quals));
    *quals = Some(super::sublinks::and_of(cs));
}

/// `replace_selfjoin_qual`: `x = x` (strict, mergejoinable, `x` not
/// volatile) becomes `x IS NOT NULL`.
fn replace_selfjoin_qual(cat: &CatalogSnapshot, c: Expr) -> Expr {
    let Expr::Op(o) = &c else { return c };
    if o.kind != OpKind::Op || o.args.len() != 2 || o.args[0] != o.args[1] {
        return c;
    }
    let Some(op) = cat.oper(o.opno) else { return c };
    if !op.oprcanmerge
        || !cat.proc(op.oprcode).is_some_and(|p| p.proisstrict)
        || super::cost::func_volatility(cat, &o.args[0], b'v')
    {
        return c;
    }
    Expr::NullTest(NullTest {
        arg: Box::new(o.args[0].clone()),
        nulltesttype: parser::ast::NullTestType::IsNotNull,
        argisrow: false,
        location: Loc(-1),
    })
}

/// `fixup_selfjoin_quals`: the conjuncts reading `k` with `x = x`
/// replaced and duplicates dropped; `x IS NOT NULL` of a NOT NULL column
/// is (`restriction_is_always_true`).
fn fixup_selfjoin_quals(cat: &CatalogSnapshot, quals: Vec<Expr>, k: Kept) -> Option<Expr> {
    let (k, relid) = k;
    let mut out: Vec<Expr> = Vec::new();
    for c in quals {
        if level0_varnos(&c).contains(&k) {
            let mut c = replace_selfjoin_qual(cat, c);
            if matches!(c, Expr::NullTest(_)) {
                super::reduce_nulltests(cat, relid, k, &mut c);
                if matches!(&c, Expr::Const(b) if b.value.as_ref().is_some_and(|d| d.as_bool())) {
                    continue;
                }
            }
            if !out.contains(&c) {
                out.push(c);
            }
        } else {
            out.push(c);
        }
    }
    (!out.is_empty()).then(|| super::sublinks::and_of(out))
}

/// `fixup_selfjoin_jointree` below the top: the quals to hoist above
/// this node (they read `k`, which it doesn't hold), and whether it holds
/// `k`.
fn fixup_selfjoin(cat: &CatalogSnapshot, n: &mut JoinNode, k: Kept) -> (Vec<Expr>, bool) {
    let j = match n {
        JoinNode::Rel(x) => return (Vec::new(), *x == k.0),
        JoinNode::Join(j) => j,
    };
    let (mut sub, fl) = fixup_selfjoin(cat, &mut j.larg, k);
    let (sr, fr) = fixup_selfjoin(cat, &mut j.rarg, k);
    sub.extend(sr);
    let own = conj(&j.quals);
    let (quals, hoist, found) = if fl || fr {
        sub.extend(own);
        (sub, Vec::new(), true)
    } else {
        let (h, keep): (Vec<Expr>, Vec<Expr>) = own
            .into_iter()
            .partition(|c| level0_varnos(c).contains(&k.0));
        sub.extend(h);
        (keep, sub, false)
    };
    j.quals = fixup_selfjoin_quals(cat, quals, k);
    (hoist, found)
}

/// `remove_self_join_rel`: relation `r` goes from the join tree and every
/// reference to it reads `k`. `None` if its quals had nowhere to go.
fn remove_self_join_rel(cat: &CatalogSnapshot, q: &Query, k: usize, r: usize) -> Option<Query> {
    let kept = match q.rte(k).kind {
        RteKind::Relation { relid, .. } => (k, relid),
        _ => return None,
    };
    let mut q = q.clone();
    let mut at = None;
    for (i, n) in q.jointree.fromlist.iter_mut().enumerate() {
        match remove_rel(n, r) {
            Rm::NotHere => continue,
            x => {
                at = Some((i, x));
                break;
            }
        }
    }
    match at? {
        (i, Rm::Gone) => {
            q.jointree.fromlist.remove(i);
        }
        (_, Rm::Up(qs)) => prepend(&mut q.jointree.quals, qs),
        (_, Rm::Done) => {}
        _ => return None,
    }
    // ChangeVarNodes; a PlaceHolderVar computed at `r`'s scan becomes one
    // of `k`'s
    let base = q.placeholders.iter().filter(|p| p.rti == k).count() as i16;
    let mut attnos = HashMap::default();
    for p in &mut q.placeholders {
        if p.rti == r && p.eval_at.is_empty() {
            let a = PHV_ATTNO + base + attnos.len() as i16;
            attnos.insert(p.attno, a);
            (p.rti, p.attno) = (k, a);
        }
        if p.eval_at.remove(&r) {
            p.eval_at.insert(k);
        }
    }
    crate::nodes::read::map_query_vars(&mut q, 0, &mut |v, d| {
        (v.varno == r && v.varlevelsup == d).then(|| {
            Expr::Var(Var {
                varno: k,
                varattno: attnos.get(&v.varattno).copied().unwrap_or(v.varattno),
                ..v.clone()
            })
        })
    });
    rename_whole_rows(&mut q, 0, r, k);
    // the kept relation has the same security quals
    let rte = &mut q.rtable[r - 1];
    rte.security_quals.clear();
    if let RteKind::Relation { inh, .. } = &mut rte.kind {
        *inh = false;
    }
    // fixup_selfjoin_jointree
    let mut sub = Vec::new();
    for n in &mut q.jointree.fromlist {
        sub.extend(fixup_selfjoin(cat, n, kept).0);
    }
    sub.extend(conj(&q.jointree.quals));
    q.jointree.quals = fixup_selfjoin_quals(cat, sub, kept);
    // both locked (with one strength): `k`'s mark stays
    if let Some(m) = q.row_marks.iter().position(|m| m.rti == r) {
        if q.row_marks.iter().any(|m| m.rti == k) {
            q.row_marks.remove(m);
            drop_mark_columns(&mut q.target_list, m + 1);
        } else {
            q.row_marks[m].rti = k;
        }
    }
    Some(q)
}

/// The whole-row references to relation `r` (`RowExpr.wholerow`, at
/// query depth `depth`) are to `k`.
pub(super) fn rename_whole_rows(q: &mut Query, depth: u32, r: usize, k: usize) {
    fn expr(e: &mut Expr, depth: u32, r: usize, k: usize) {
        match e {
            Expr::Row(row) if row.wholerow.0 == r && row.wholerow.2 == depth => row.wholerow.0 = k,
            Expr::SubLink(s) => rename_whole_rows(&mut s.subselect, depth + 1, r, k),
            _ => {}
        }
        for c in e.children_mut() {
            expr(c, depth, r, k);
        }
    }
    for e in q.exprs_mut() {
        expr(e, depth, r, k);
    }
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            rename_whole_rows(sq, depth + 1, r, k);
        }
    }
    for c in &mut q.cte_list {
        rename_whole_rows(&mut c.query, depth + 1, r, k);
    }
}

/// The junk `ctid<n>` / `tableoid<n>` columns of row mark `n` go, the
/// later marks' move down one.
fn drop_mark_columns(tl: &mut Vec<TargetEntry>, n: usize) {
    let num = |t: &TargetEntry, p: &str| {
        (t.resname.as_deref())
            .filter(|_| t.resjunk)
            .and_then(|s| s.strip_prefix(p))
            .and_then(|s| s.parse::<usize>().ok())
    };
    tl.retain(|t| num(t, "ctid") != Some(n) && num(t, "tableoid") != Some(n));
    for t in tl.iter_mut() {
        for p in ["ctid", "tableoid"] {
            if let Some(i) = num(t, p).filter(|&i| i > n) {
                t.resname = Some(format!("{p}{}", i - 1));
            }
        }
    }
    super::renumber_junk(tl);
}

/// `remove_useless_self_joins`: the first relation (of a joinlist level)
/// proven a unique self-join with a later one of its table and checking
/// user is merged into it. Whether one was.
/// ponytail: stock goes on through the pass with stale facts; the caller
/// starts over instead.
fn remove_useless_self_joins(cat: &CatalogSnapshot, q: &mut Query) -> bool {
    // no work without a table read twice
    if let [] | [JoinNode::Rel(_)] = q.jointree.fromlist.as_slice() {
        return false;
    }
    let mut rels = BTreeSet::new();
    q.jointree
        .fromlist
        .iter()
        .for_each(|n| super::rels_of(n, &mut rels));
    let mut tables = BTreeSet::new();
    let twice = (rels.iter()).any(|&r| match q.rte(r).kind {
        RteKind::Relation { relid, .. } => !tables.insert(relid),
        _ => false,
    });
    if !twice {
        return false;
    }
    let s = SjeInfo::build(cat, q);
    for level in &s.levels {
        let cands = sje_candidates(cat, q, level);
        for (i, &(r, relid, user)) in cands.iter().enumerate() {
            for &(k, krelid, kuser) in &cands[i + 1..] {
                if (krelid, kuser) == (relid, user)
                    && self_join_removable(cat, q, &s, r, k)
                    && let Some(nq) = remove_self_join_rel(cat, q, k, r)
                {
                    *q = nq;
                    return true;
                }
            }
        }
    }
    false
}
