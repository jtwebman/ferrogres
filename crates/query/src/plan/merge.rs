//! MERGE's join (optimizer/prep/prepjointree.c `transform_MERGE_to_join`)
//! and its target list (preptlist.c `preprocess_targetlist` for MERGE).

use crate::analyze::{null_const, var};
use crate::exec::typeio::oid::{TID, UNKNOWN};
use crate::nodes::*;
use parser::ast::{CmdType as Cmd, JoinType, MergeMatchKind};

const BOOL: storage::Oid = 16;

fn junk(expr: Expr, resno: usize, name: &str) -> TargetEntry {
    TargetEntry {
        expr,
        resno: resno as i16,
        resname: Some(name.into()),
        ressortgroupref: 0,
        resorigtbl: 0,
        resorigcol: 0,
        resjunk: true,
    }
}

/// An expression non-NULL exactly when the source row is there: the ctid
/// of a source table that is never NULL-extended inside the source, or a
/// `true` column added to a source subquery.
fn source_marker(q: &mut Query, n: &JoinNode) -> Option<Expr> {
    match n {
        JoinNode::Join(j) => match j.jointype {
            JoinType::Inner | JoinType::Left => source_marker(q, &j.larg),
            JoinType::Right => source_marker(q, &j.rarg),
            _ => None,
        },
        &JoinNode::Rel(r) => match &mut q.rtable[r - 1].kind {
            RteKind::Relation { .. } => Some(var(r, -1, TID, -1, 0)),
            RteKind::Subquery(sq)
                if sq.set_operations.is_none() && !sq.target_list.iter().any(|t| t.resjunk) =>
            {
                let n = sq.target_list.len() + 1;
                sq.target_list.push(TargetEntry {
                    resjunk: false,
                    ..junk(crate::plan::clauses::bool_const(Some(true)), n, "?column?")
                });
                std::sync::Arc::make_mut(&mut q.rtable[r - 1].eref.colnames).push(String::new());
                Some(var(r, n as i16, BOOL, -1, 0))
            }
            _ => None,
        },
    }
}

/// The view the INSTEAD OF MERGE writes (the unexpanded result entry).
fn relid_of(q: &Query) -> storage::Oid {
    match q.rte(q.result_relation).kind {
        RteKind::Relation { relid, .. } => relid,
        _ => unreachable!("MERGE result relation"),
    }
}

/// A column of the expanded view a MERGE reads as its target (INSTEAD OF
/// triggers), non-NULL exactly when a target row joined; where `ctid` is
/// for a table. A view without set operations or junk columns gets a
/// `true` column; any other is wrapped in a subquery that adds one.
fn view_marker(cat: &catalog::CatalogSnapshot, q: &mut Query, rti: usize) -> Expr {
    if let Some(m) = source_marker(q, &JoinNode::Rel(rti)) {
        return m;
    }
    let attrs = cat.columns(relid_of(q));
    let outer = &mut q.rtable[rti - 1];
    let RteKind::Subquery(inner) = std::mem::replace(
        &mut outer.kind,
        RteKind::Values {
            lists: Vec::new(),
            coltypes: Vec::new(),
            coltypmods: Vec::new(),
        },
    ) else {
        unreachable!("an expanded view")
    };
    let mut w = crate::analyze::empty_query(crate::nodes::CmdType::Select);
    w.rtable.push(RangeTblEntry::new(
        RteKind::Subquery(inner),
        None,
        outer.eref.clone(),
    ));
    w.jointree.fromlist.push(JoinNode::Rel(1));
    for a in attrs {
        w.target_list.push(TargetEntry {
            resjunk: false,
            ..junk(
                var(1, a.attnum, a.atttypid, a.atttypmod, a.attcollation),
                a.attnum as usize,
                &a.attname,
            )
        });
    }
    let n = attrs.len() + 1;
    w.target_list.push(TargetEntry {
        resjunk: false,
        ..junk(crate::plan::clauses::bool_const(Some(true)), n, "?column?")
    });
    outer.kind = RteKind::Subquery(Box::new(w));
    std::sync::Arc::make_mut(&mut outer.eref.colnames).push(String::new());
    var(rti, n as i16, BOOL, -1, 0)
}

/// The join type the actions need, and whether there are NOT MATCHED BY
/// SOURCE actions.
fn merge_jointype(q: &Query) -> (JoinType, bool) {
    let mut have = [false; 3];
    for a in &q.merge_action_list {
        if a.command != Cmd::Nothing {
            have[a.match_kind as usize] = true;
        }
    }
    let by_source = have[MergeMatchKind::NotMatchedBySource as usize];
    let by_target = have[MergeMatchKind::NotMatchedByTarget as usize];
    let jointype = match (by_source, by_target) {
        (true, true) => JoinType::Full,
        (true, false) => JoinType::Left,
        (false, true) => JoinType::Right,
        (false, false) => JoinType::Inner,
    };
    (jointype, by_source)
}

/// `transform_MERGE_to_join`, before the pull-ups: the target joins the
/// source (outer joins for NOT MATCHED actions) under a `*MERGE*` join
/// entry. The join condition stays for the executor only with NOT MATCHED
/// BY SOURCE actions (it tells them from MATCHED ones).
pub(super) fn merge_join(q: &mut Query) {
    let (jointype, by_source) = merge_jointype(q);
    q.rtable.push(RangeTblEntry {
        kind: RteKind::Join {
            jointype,
            aliasvars: Vec::new(),
        },
        alias: None,
        eref: Alias {
            aliasname: "*MERGE*".into(),
            colnames: Default::default(),
        },
        security_barrier: false,
        security_quals: Vec::new(),
        perm: None,
        tablesample: None,
    });
    let joinrti = q.rtable.len();
    let source = q.jointree.fromlist.remove(0);
    let cond = match by_source {
        true => q.merge_join_condition.clone(),
        false => q.merge_join_condition.take(),
    };
    q.jointree = FromExpr {
        fromlist: vec![JoinNode::Join(Box::new(JoinTree {
            jointype,
            larg: JoinNode::Rel(q.merge_target()),
            rarg: source,
            quals: cond,
            rtindex: joinrti,
            info: Default::default(),
        }))],
        quals: None,
    };
    // the join nulls the source's (LEFT, FULL) or the target's (RIGHT,
    // FULL) Vars above it, prepjointree.c transform_MERGE_to_join
    // (ponytail: positionally, so the target's in the actions and RETURNING
    // are marked and the source's in the join condition are not, unlike
    // stock; fine while marks don't steer planning)
    if jointype != JoinType::Inner {
        crate::nodes::nullingrels::mark_positional(q, &|v| v.varno != joinrti);
    }
}

/// The rest of `transform_MERGE_to_join` and preprocess_targetlist, after
/// the pull-ups flattened the source ([`merge_join`] made the join): the
/// target list the ModifyTable reads (see [`MergePlan`]).
pub(super) fn transform_merge_to_join(cat: &catalog::CatalogSnapshot, q: &mut Query) -> MergePlan {
    let (_, by_source) = merge_jointype(q);
    let rti = q.merge_target();
    // (with NOT MATCHED BY SOURCE actions the join is an outer one, which
    // the pull-ups keep)
    let source = match &q.jointree.fromlist[..] {
        [JoinNode::Join(j)] if by_source => Some(j.rarg.clone()),
        _ => None,
    };
    let marker = source.and_then(|s| source_marker(q, &s));
    let cond = q.merge_join_condition.take();
    let actions = std::mem::take(&mut q.merge_action_list);
    let join_condition = (by_source && marker.is_none()).then_some(cond).flatten();

    // A table's ctid (preptlist.c preprocess_targetlist: an inheritance
    // parent's row identity comes last, at the expansion), or an expanded
    // view's columns; every other Var the actions and RETURNING read, the
    // source marker, then the view's row marker or the parent's ctid.
    let table = matches!(q.rte(rti).kind, RteKind::Relation { .. });
    let ctid_first = table && !super::is_inh_parent(cat, &q.rte(rti).kind);
    let attrs: Vec<catalog::PgAttribute> = match table {
        true => Vec::new(),
        // an expanded view: the columns of the view's entry
        false => cat.columns(relid_of(q)).to_vec(),
    };
    let mut tl: Vec<TargetEntry> = attrs
        .iter()
        .map(|a| TargetEntry {
            resjunk: true,
            ..junk(
                if a.attisdropped {
                    null_const(UNKNOWN)
                } else {
                    var(rti, a.attnum, a.atttypid, a.atttypmod, a.attcollation)
                },
                a.attnum as usize,
                &a.attname,
            )
        })
        .collect();
    if ctid_first {
        tl.push(junk(var(rti, -1, TID, -1, 0), 1, "ctid"));
    }
    let mut cols: Vec<(usize, i16)> = Vec::new();
    let exprs = actions
        .iter()
        .flat_map(|a| a.qual.iter().chain(a.target_list.iter().map(|t| &t.expr)))
        .chain(q.returning_list.iter().map(|t| &t.expr))
        .chain(join_condition.iter());
    for e in exprs {
        for v in e.vars() {
            let key = (v.varno, v.varattno);
            if v.varlevelsup != 0
                || ((v.varno == rti || v.varno == q.result_relation) && v.varattno > 0)
                || cols.contains(&key)
            {
                continue;
            }
            cols.push(key);
            let mut v = v.clone();
            v.location = Loc(-1);
            tl.push(junk(Expr::Var(v), tl.len() + 1, "?column?"));
        }
    }
    if let Some(m) = &marker {
        tl.push(junk(m.clone(), tl.len() + 1, "?column?"));
    }
    if !ctid_first {
        let ctid = match table {
            false => view_marker(cat, q, rti),
            true => var(rti, -1, TID, -1, 0),
        };
        tl.push(junk(ctid, tl.len() + 1, "ctid"));
    }
    q.target_list = tl;
    // (the view's columns and the source marker, nulled by the join like
    // stock's whole-row Var of the view and source Vars)
    let mk = match &marker {
        Some(Expr::Var(v)) => Some((v.varno, v.varattno)),
        _ => None,
    };
    if !table || mk.is_some() {
        crate::nodes::nullingrels::mark_positional(q, &|v| {
            (!table && v.varno == rti) || Some((v.varno, v.varattno)) == mk
        });
    }
    MergePlan {
        actions,
        cols,
        source_present: marker,
        join_condition,
        target_rti: rti,
        ctid_first,
    }
}
