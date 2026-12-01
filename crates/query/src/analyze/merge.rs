//! MERGE: src/backend/parser/parse_merge.c `transformMergeStmt` (and the
//! defaults of rewriteHandler.c `rewriteTargetListIU` for INSERT actions).
//!
//! The query's join tree holds only the source; the planner joins the
//! target to it (`crate::plan`, prepjointree.c `transform_MERGE_to_join`).
//!
//! Not here: views as the target, RETURNING `old`/`new`.

use super::{
    Cx, ExprKind, ParseState, collate, empty_query, identity, modify, not_supported, null_const,
};
use crate::exec::typeio::oid::UNKNOWN;
use crate::nodes::{CmdType, FromExpr, MergeAction, Query, RteKind, TargetEntry};
use errors::{Result, error, sqlstate};
use parser::ast::{self, CmdType as Cmd, MergeMatchKind};

fn te(expr: crate::nodes::Expr, resno: i16, name: &str) -> TargetEntry {
    TargetEntry {
        expr,
        resno,
        resname: Some(name.to_string()),
        ressortgroupref: 0,
        resorigtbl: 0,
        resorigcol: 0,
        resjunk: false,
    }
}

/// `transformMergeStmt`.
pub(crate) fn transform_merge_stmt(cx: &Cx, stmt: &ast::MergeStmt) -> Result<Query> {
    let mut ps = ParseState::new(cx);
    let mut q = empty_query(CmdType::Merge);
    if let Some(w) = &stmt.with_clause {
        if w.recursive {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "WITH RECURSIVE is not supported for MERGE statement"
            ));
        }
        ps.transform_with_clause(w)?;
    }
    // Unreachable WHEN clauses.
    let mut terminal = [false; 3];
    for w in &stmt.merge_when_clauses {
        let k = w.match_kind as usize;
        if terminal[k] {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "unreachable WHEN clause specified after unconditional WHEN clause"
            ));
        }
        terminal[k] |= w.condition.is_none();
    }

    // setTargetTable: in the range table, not yet in the namespace.
    let target = ps.add_relation(&stmt.relation)?;
    let rti = target.rtindex;
    let RteKind::Relation { relid, relkind, .. } = ps.rtable[rti - 1].kind else {
        unreachable!()
    };
    let rel = cx.cat.rel(relid).unwrap();
    if !matches!(relkind, b'r' | b'p' | b'v') {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot execute MERGE on relation \"%s\"", &rel.relname
        )
        .detail(crate::tablecmds::relkind_detail(relkind), vec![]));
    }
    if relkind == b'v' {
        return Err(not_supported("MERGE on views"));
    }
    let relname = rel.relname.clone();
    let attrs = cx.cat.columns(relid).to_vec();

    // The source.
    ps.transform_from_clause(std::slice::from_ref(&stmt.source_relation))?;
    let source_rti = ps.rtable.len();
    if let Some(s) = ps.namespace.iter().find(|n| n.rtindex == source_rti)
        && s.names.aliasname == target.names.aliasname
    {
        return Err(error!(
            sqlstate::DUPLICATE_ALIAS,
            "name \"%s\" specified more than once", &target.names.aliasname
        )
        .detail(
            "The name is used both as MERGE target table and data source.",
            vec![],
        ));
    }

    // The join condition sees both.
    ps.namespace.push(target.clone());
    let mut cond = ps.with_kind(ExprKind::JoinOn, |ps| {
        ps.transform_expr(&stmt.join_condition)
    })?;
    collate::assign_expr_collations(cx.cat, &mut cond);
    q.merge_join_condition = Some(cond);
    q.returning_list = ps.transform_returning_kind(
        stmt.returning_clause.as_ref(),
        rti,
        ExprKind::MergeReturning,
    )?;

    for w in &stmt.merge_when_clauses {
        // setNamespaceForMergeWhen
        let (see_target, see_source) = match w.match_kind {
            MergeMatchKind::Matched => (true, true),
            MergeMatchKind::NotMatchedBySource => (true, false),
            MergeMatchKind::NotMatchedByTarget => (false, true),
        };
        for n in &mut ps.namespace {
            let v = if n.rtindex == rti {
                see_target
            } else if n.rtindex == source_rti {
                see_source
            } else {
                continue;
            };
            n.rel_visible = v;
            n.cols_visible = v;
        }
        let mut qual = ps.transform_where_clause(w.condition.as_ref(), "WHEN")?;
        let mut tl: Vec<TargetEntry> = Vec::new();
        match w.command_type {
            Cmd::Insert => {
                let icolumns = ps.check_insert_targets(&w.target_list, &relname, &attrs)?;
                let exprs = if w.values.is_empty() {
                    Vec::new()
                } else {
                    let l = ps.insert_values(&w.values, true, &icolumns, &w.target_list, &attrs)?;
                    ps.transform_insert_row(l, &w.target_list, &icolumns, &attrs, false)?
                };
                for (e, (name, attnum, _)) in exprs.into_iter().zip(&icolumns) {
                    // process_matched_tle
                    if let Some(t) = tl.iter_mut().find(|t| t.resno == *attnum) {
                        let prior = std::mem::replace(&mut t.expr, null_const(UNKNOWN));
                        t.expr = modify::merge_assignment(prior, e, name)?;
                        continue;
                    }
                    tl.push(te(e, *attnum, name));
                }
                // rewriteTargetListIU
                let mut tq = empty_query(CmdType::Insert);
                tq.target_list = tl;
                identity::apply_insert(cx.cat, &mut tq, &attrs, w.override_)?;
                tl = tq.target_list;
                for a in attrs.iter().filter(|a| !a.attisdropped) {
                    if !tl.iter().any(|t| t.resno == a.attnum)
                        && let Some(e) = cx.column_default_or_domain_null(a)?
                    {
                        tl.push(te(e, a.attnum, &a.attname));
                    }
                }
                tl.sort_by_key(|t| t.resno);
            }
            Cmd::Update => {
                let set = ps.transform_update_set(
                    &w.target_list,
                    rti,
                    &relname,
                    &target.names.aliasname,
                    &attrs,
                )?;
                if let Some(a) = attrs.iter().find(|a| a.attgenerated != 0) {
                    return Err(modify::default_not_supported(&a.attname));
                }
                for (n, e) in set {
                    tl.push(te(e, n, &attrs[n as usize - 1].attname));
                }
            }
            _ => {}
        }
        if let Some(e) = &mut qual {
            collate::assign_expr_collations(cx.cat, e);
        }
        for t in &mut tl {
            collate::assign_expr_collations(cx.cat, &mut t.expr);
        }
        q.merge_action_list.push(MergeAction {
            match_kind: w.match_kind,
            command: w.command_type,
            override_: w.override_,
            qual,
            target_list: tl,
        });
    }
    q.result_relation = rti;
    q.cte_list = ps.take_cte_list();
    q.rtable = ps.rtable;
    q.jointree = FromExpr {
        fromlist: ps.joinlist,
        quals: None,
    };
    collate::assign_query_collations(cx.cat, &mut q);
    Ok(q)
}
