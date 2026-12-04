//! Proofs that a relation yields at most one row per value of some join
//! columns (plan/analyzejoins.c `rel_supports_distinctness`,
//! `rel_is_distinct_for`, `query_supports_distinctness`,
//! `query_is_distinct_for`; path/indxpath.c
//! `relation_has_unique_index_for`), for `innerrel_is_unique`.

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
fn collations_agree(cat: &CatalogSnapshot, a: Oid, b: Oid) -> bool {
    a == 0 || b == 0 || a == b || !(nondeterministic(cat, a) || nondeterministic(cat, b))
}

/// Whether `opno` is the equality of btree opfamily `family` (in its
/// `mergeopfamilies`).
fn merge_family(cat: &CatalogSnapshot, opno: Oid, family: Oid) -> bool {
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
/// restriction qual. ponytail: expression index columns never match.
fn unique_index_for(
    cat: &CatalogSnapshot,
    rti: usize,
    relid: Oid,
    quals: &[Expr],
    cols: &[JoinCol],
) -> bool {
    let mut all: Vec<JoinCol> = Vec::new();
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
        all.push(JoinCol { op, inner });
    }
    all.extend(cols.iter().map(|c| JoinCol {
        op: c.op,
        inner: c.inner,
    }));
    if all.is_empty() {
        return false;
    }
    cat.indexes_of(relid).any(|ind| {
        if !ind.indisunique || !ind.indimmediate || !ind.indisvalid || ind.indpred.is_some() {
            return false;
        }
        (0..ind.indnkeyatts as usize).all(|c| {
            let attno = ind.indkey.get(c).copied().unwrap_or(0);
            let Some(family) = ind
                .indclass
                .get(c)
                .and_then(|oc| cat.opclass(*oc))
                .map(|oc| oc.opcfamily)
            else {
                return false;
            };
            let coll = ind.indcollation.get(c).copied().unwrap_or(0);
            attno != 0
                && all.iter().any(|jc| {
                    merge_family(cat, jc.op.opno, family)
                        && collations_agree(cat, coll, jc.op.inputcollid)
                        && matches!(super::cost::strip(jc.inner),
                            Expr::Var(v) if v.varno == rti && v.varattno == attno)
                })
        })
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
            walk_query(sq, 1, &mut |e, depth| {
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
/// righthand rows join).
fn remove_join(n: &mut JoinNode, inner: usize) -> bool {
    let JoinNode::Join(j) = n else { return false };
    if j.jointype == JoinType::Left && j.rarg == JoinNode::Rel(inner) {
        let larg = std::mem::replace(&mut j.larg, JoinNode::Rel(0));
        *n = larg;
        return true;
    }
    remove_join(&mut j.larg, inner) || remove_join(&mut j.rarg, inner)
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

/// `reduce_semijoin_in_jointree`.
fn reduce_semijoin(n: &mut JoinNode, inner: usize) -> bool {
    let JoinNode::Join(j) = n else { return false };
    if j.jointype == JoinType::Semi && j.rarg == JoinNode::Rel(inner) {
        j.jointype = JoinType::Inner;
        return true;
    }
    reduce_semijoin(&mut j.larg, inner) || reduce_semijoin(&mut j.rarg, inner)
}

/// `remove_useless_outer_joins` (until nothing more goes) and
/// `reduce_unique_semijoins`, on the join tree. A removed relation stays
/// in the range table, unscanned (`remove_rels_from_query_tree`).
pub(super) fn remove_useless_joins(cat: &CatalogSnapshot, q: &mut Query) {
    while let Some(inner) =
        (q.jointree.fromlist.iter()).find_map(|n| removable_left_join(cat, q, n))
    {
        if !(q.jointree.fromlist.iter_mut()).any(|n| remove_join(n, inner)) {
            break;
        }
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
