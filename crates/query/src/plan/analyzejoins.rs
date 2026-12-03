//! Proofs that a relation yields at most one row per value of some join
//! columns (plan/analyzejoins.c `rel_supports_distinctness`,
//! `rel_is_distinct_for`, `query_supports_distinctness`,
//! `query_is_distinct_for`; path/indxpath.c
//! `relation_has_unique_index_for`), for `innerrel_is_unique`.

use super::wincond::{equality_compatible, nondeterministic};
use crate::nodes::*;
use catalog::CatalogSnapshot;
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
