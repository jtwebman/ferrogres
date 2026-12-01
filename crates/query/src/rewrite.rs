//! The rewriter (src/backend/rewrite/rewriteHandler.c), run on an analyzed
//! query before planning: each view in a range table becomes a subquery
//! holding its `_RETURN` rule's action (`fireRIRrules`,
//! `ApplyRetrieveRule`), then simple SQL functions are inlined
//! ([`crate::inline`]; upstream does that in the planner).
//!
//! Not here yet: rules other than a view's `_RETURN` (`CREATE RULE`), and
//! INSERT/UPDATE/DELETE on a view (`rewriteTargetView`).

use crate::analyze::Cx;
use crate::nodes::*;
use catalog::{CatalogSnapshot, SearchPath};
use errors::{Result, error, sqlstate};
use storage::Oid;

/// `QueryRewrite` for one analyzed statement (in place).
pub(crate) fn rewrite(cat: &CatalogSnapshot, sp: &SearchPath, q: &mut Query) -> Result<()> {
    fire_rir_rules(cat, sp, q, &mut Vec::new())?;
    crate::inline::inline_query(cat, sp, q)
}

/// `fireRIRrules`: expand the views `q` and the queries nested in it read.
/// `active`: the views being expanded (`activeRIRs`).
fn fire_rir_rules(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    q: &mut Query,
    active: &mut Vec<Oid>,
) -> Result<()> {
    for i in 0..q.rtable.len() {
        match &mut q.rtable[i].kind {
            RteKind::Subquery(sq) => fire_rir_rules(cat, sp, sq, active)?,
            RteKind::Relation {
                relid,
                relkind: b'v',
                ..
            } => {
                let relid = *relid;
                if i + 1 == q.result_relation {
                    return Err(not_updatable(cat, relid, q.command_type));
                }
                if active.contains(&relid) {
                    return Err(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "infinite recursion detected in rules for relation \"%s\"",
                        cat.rel(relid).map_or("", |r| &r.relname)
                    ));
                }
                let mut view = view_query(cat, sp, relid)?;
                active.push(relid);
                let r = fire_rir_rules(cat, sp, &mut view, active);
                active.pop();
                r?;
                q.rtable[i].kind = RteKind::Subquery(Box::new(view));
            }
            _ => {}
        }
    }
    for c in &mut q.cte_list {
        fire_rir_rules(cat, sp, &mut c.query, active)?;
    }
    // fireRIRonSubLink
    let mut res = Ok(());
    for e in q.exprs_mut() {
        sublinks_mut(e, &mut |s| {
            if res.is_ok() {
                res = fire_rir_rules(cat, sp, s, active);
            }
        });
    }
    res
}

/// Call `f` on the subquery of each SubLink in `e` (not below them).
fn sublinks_mut(e: &mut Expr, f: &mut dyn FnMut(&mut Query)) {
    if let Expr::SubLink(s) = e {
        f(&mut s.subselect);
    }
    for c in e.children_mut() {
        sublinks_mut(c, f);
    }
}

/// The query of view `relid`: its ON SELECT rule's action.
pub(crate) fn view_query(cat: &CatalogSnapshot, sp: &SearchPath, relid: Oid) -> Result<Query> {
    let rule = cat
        .rules(relid)
        .into_iter()
        .find(|r| r.ev_type == b'1')
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "could not find ON SELECT rule for view \"%s\"",
                cat.rel(relid).map_or("", |r| &r.relname)
            )
        })?;
    let mut qs = crate::nodes::read::string_to_queries(&rule.ev_action)?;
    if qs.len() != 1 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "expected just one rule action"
        ));
    }
    let mut q = qs.pop().unwrap();
    complete(cat, sp, &mut q)?;
    Ok(q)
}

/// Fill in what a stored query tree leaves to the planner and we keep
/// from analysis: the array type of ARRAY sublinks, and each set
/// operation child's coercions to the column types (`generate_setop_tlist`).
pub(crate) fn complete(cat: &CatalogSnapshot, sp: &SearchPath, q: &mut Query) -> Result<()> {
    let cx = Cx {
        cat,
        sp,
        sql: "",
        dt: crate::exec::typeio::default_dt(),
        params: None,
    };
    complete_query(&cx, q)
}

fn complete_query(cx: &Cx, q: &mut Query) -> Result<()> {
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            complete_query(cx, sq)?;
        }
    }
    for c in &mut q.cte_list {
        complete_query(cx, &mut c.query)?;
    }
    let mut res = Ok(());
    for e in q.exprs_mut() {
        complete_expr(cx, e, &mut res);
    }
    res?;
    if let Some(mut op) = q.set_operations.take() {
        let r = setop_tlists(cx, &q.rtable, &mut op);
        q.set_operations = Some(op);
        r?;
    }
    Ok(())
}

fn complete_expr(cx: &Cx, e: &mut Expr, res: &mut Result<()>) {
    if let Expr::SubLink(s) = e {
        if res.is_ok() {
            *res = complete_query(cx, &mut s.subselect);
        }
        // get_promoted_array_type
        if s.sub_link_type == SubLinkType::Array && cx.cat.element_type(s.typ) == 0 {
            s.typ = cx.array_type(s.typ);
        }
    }
    for c in e.children_mut() {
        complete_expr(cx, c, res);
    }
}

/// Output column types of a set operation child.
fn setop_child_cols(rtable: &[RangeTblEntry], c: &SetOpChild) -> Vec<(Oid, i32, Oid)> {
    match c {
        SetOpChild::Op(op) => (0..op.col_types.len())
            .map(|i| (op.col_types[i], op.col_typmods[i], op.col_collations[i]))
            .collect(),
        SetOpChild::Leaf(rti) => match &rtable[rti - 1].kind {
            RteKind::Subquery(sq) => sq
                .target_list
                .iter()
                .filter(|t| !t.resjunk)
                .map(|t| (t.expr.typ(), t.expr.typmod(), t.expr.collation()))
                .collect(),
            _ => Vec::new(),
        },
    }
}

fn setop_tlists(cx: &Cx, rtable: &[RangeTblEntry], op: &mut SetOperationStmt) -> Result<()> {
    for c in [&mut op.larg, &mut op.rarg] {
        if let SetOpChild::Op(sub) = c {
            setop_tlists(cx, rtable, sub)?;
        }
    }
    if !op.larg_tlist.is_empty() {
        return Ok(());
    }
    for side in 0..2 {
        let child = if side == 0 { &op.larg } else { &op.rarg };
        let mut tl = Vec::new();
        for (i, (t, m, c)) in setop_child_cols(rtable, child).into_iter().enumerate() {
            let v = crate::analyze::var(SETOP_VARNO, i as i16 + 1, t, m, c);
            let want = op.col_types.get(i).copied().unwrap_or(t);
            tl.push(if t == want {
                v
            } else {
                cx.coerce_to_common_type(v, want, "UNION/INTERSECT/EXCEPT")?
            });
        }
        if side == 0 {
            op.larg_tlist = tl;
        } else {
            op.rarg_tlist = tl;
        }
    }
    Ok(())
}

/// The error for INSERT/UPDATE/DELETE on a view (until `rewriteTargetView`).
fn not_updatable(cat: &CatalogSnapshot, relid: Oid, cmd: CmdType) -> errors::PgError {
    let name = cat.rel(relid).map_or("", |r| &r.relname);
    // ponytail: auto-updatable views aren't done; every view gets the
    // generic error.
    let e = match cmd {
        CmdType::Insert => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot insert into view \"%s\"", name
        ),
        CmdType::Update => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot update view \"%s\"", name
        ),
        _ => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot delete from view \"%s\"", name
        ),
    };
    e
}
