//! The rewriter (src/backend/rewrite/rewriteHandler.c), run on an analyzed
//! query before planning: each view in a range table becomes a subquery
//! holding its `_RETURN` rule's action (`fireRIRrules`,
//! `ApplyRetrieveRule`), then simple SQL functions are inlined
//! ([`crate::inline`]; upstream does that in the planner).
//!
//! INSERT/UPDATE/DELETE on a view go to its base table
//! (`rewriteTargetView`), or stay on the view when it has an INSTEAD OF
//! trigger for the command (the old rows then come from the view's query).
//!
//! Not here yet: rules other than a view's `_RETURN` (`CREATE RULE`).

use crate::analyze::Cx;
use crate::nodes::*;
use catalog::{CatalogSnapshot, SearchPath};
use errors::{Result, error, sqlstate};
use storage::Oid;

/// `QueryRewrite` for one analyzed statement (in place).
pub(crate) fn rewrite(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    q: &mut Query,
) -> Result<()> {
    fire_rir_rules(cat, sp, q, &mut Vec::new())?;
    crate::generated::expand_virtual(cat, q);
    crate::inline::inline_query(cat, sp, dt, q)
}

/// `fireRIRrules`: expand the views `q` and the queries nested in it read.
/// `active`: the views being expanded (`activeRIRs`).
fn fire_rir_rules(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    q: &mut Query,
    active: &mut Vec<Oid>,
) -> Result<()> {
    // RewriteQuery's view targets, base views first.
    let mut instead = false;
    while q.result_relation > 0
        && let RteKind::Relation {
            relkind: b'v',
            relid,
            ..
        } = q.rtable[q.result_relation - 1].kind
    {
        if view_has_instead_trigger(cat, relid, q.command_type) {
            instead_target(cat, q);
            instead = true;
            break;
        }
        let r = q.result_relation;
        rewrite_target_view(cat, sp, q, r)?;
    }
    for i in 0..q.rtable.len() {
        if instead && i + 1 == q.result_relation {
            continue;
        }
        match &mut q.rtable[i].kind {
            RteKind::Subquery(sq) => fire_rir_rules(cat, sp, sq, active)?,
            RteKind::Relation {
                relid,
                relkind: b'v',
                ..
            } => {
                let relid = *relid;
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
    expand_whole_row_vars(cat, &mut q, &mut Vec::new());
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
        warnings: Default::default(),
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

/// `view_has_instead_trigger`.
fn view_has_instead_trigger(cat: &CatalogSnapshot, view: Oid, cmd: CmdType) -> bool {
    use parser::ast::{TRIGGER_TYPE_INSTEAD as I, TRIGGER_TYPE_ROW as R};
    let ev = crate::trigger::event_of(cmd);
    (cat.triggers(view).iter()).any(|t| t.tgtype & (R | I | ev) == R | I | ev)
}

/// The result relation stays a view with INSTEAD OF triggers
/// (`ApplyRetrieveRule` for it): UPDATE and DELETE read the view through a
/// new range table entry, and the old row's columns replace the ctid as
/// the junk columns at the end of the target list.
fn instead_target(cat: &CatalogSnapshot, q: &mut Query) {
    use crate::nodes::read::map_query_vars;
    if q.command_type == CmdType::Insert {
        return;
    }
    let rti = q.result_relation;
    let RteKind::Relation { relid: view, .. } = q.rtable[rti - 1].kind else {
        unreachable!()
    };
    let mut rte = q.rtable[rti - 1].clone();
    rte.alias = None;
    q.rtable.push(rte);
    let new = q.rtable.len();
    // RETURNING reads the row the trigger returned, as the view's.
    let returning = std::mem::take(&mut q.returning_list);
    map_query_vars(q, 0, &mut |v, d| {
        (v.varno == rti && v.varlevelsup == d).then(|| {
            Expr::Var(Var {
                varno: new,
                ..v.clone()
            })
        })
    });
    q.returning_list = returning;
    fn retarget(n: &mut JoinNode, from: usize, to: usize) {
        match n {
            JoinNode::Rel(r) if *r == from => *r = to,
            JoinNode::Join(j) => {
                retarget(&mut j.larg, from, to);
                retarget(&mut j.rarg, from, to);
            }
            _ => {}
        }
    }
    for n in &mut q.jointree.fromlist {
        retarget(n, rti, new);
    }
    q.target_list
        .retain(|t| !(t.resjunk && t.resname.as_deref() == Some("ctid")));
    for a in cat.columns(view) {
        let resno = q.target_list.len() as i16 + 1;
        q.target_list.push(TargetEntry {
            expr: crate::analyze::var(new, a.attnum, a.atttypid, a.atttypmod, a.attcollation),
            resno,
            resname: Some("wholerow".into()),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        });
    }
}

/// `error_view_not_updatable`.
fn not_updatable(cat: &CatalogSnapshot, relid: Oid, cmd: CmdType, why: &str) -> errors::PgError {
    let name = cat.rel(relid).map_or("", |r| &r.relname);
    let e = match cmd {
        CmdType::Insert => error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot insert into view \"%s\"", name
        )
        .hint(
            "To enable inserting into the view, provide an INSTEAD OF INSERT trigger or an unconditional ON INSERT DO INSTEAD rule.",
            vec![],
        ),
        CmdType::Update => error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot update view \"%s\"", name
        )
        .hint(
            "To enable updating the view, provide an INSTEAD OF UPDATE trigger or an unconditional ON UPDATE DO INSTEAD rule.",
            vec![],
        ),
        _ => error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot delete from view \"%s\"", name
        )
        .hint(
            "To enable deleting from the view, provide an INSTEAD OF DELETE trigger or an unconditional ON DELETE DO INSTEAD rule.",
            vec![],
        ),
    };
    e.detail("%s", vec![errors::Arg::from(why)])
}

/// `rewriteTargetView`: an INSERT/UPDATE/DELETE whose target `rti` is an
/// automatically updatable view now targets the view's base relation
/// (appended to the range table); the view's columns become the
/// expressions it computes them with, and UPDATE/DELETE get its WHERE.
// ponytail: WITH CHECK OPTION isn't enforced (needs the executor's
// WithCheckOption); security_barrier is ignored.
fn rewrite_target_view(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    q: &mut Query,
    rti: usize,
) -> Result<()> {
    use crate::nodes::read::{level_copy, map_query_vars, map_vars};
    let RteKind::Relation { relid: view, .. } = q.rtable[rti - 1].kind else {
        unreachable!("view target is a relation")
    };
    let vname = cat.rel(view).map_or("", |r| &r.relname).to_string();
    let vq = view_query(cat, sp, view)?;
    if let Some(why) = crate::view::not_auto_updatable(&vq, false) {
        return Err(not_updatable(cat, view, q.command_type, why));
    }
    let [JoinNode::Rel(b)] = vq.jointree.fromlist[..] else {
        unreachable!("checked by not_auto_updatable")
    };
    q.rtable.push(vq.rtable[b - 1].clone());
    let new = q.rtable.len();
    let RteKind::Relation { relid: base, .. } = q.rtable[new - 1].kind else {
        unreachable!()
    };
    // The view's columns over the new entry.
    let to_new = |e: &Expr| {
        let mut e = e.clone();
        map_vars(&mut e, 0, &mut |v, d| {
            (v.varno == b && v.varlevelsup == d).then(|| {
                Expr::Var(Var {
                    varno: new,
                    ..v.clone()
                })
            })
        });
        e
    };
    let vcols: Vec<&TargetEntry> = vq.target_list.iter().filter(|t| !t.resjunk).collect();
    let exprs: Vec<Expr> = vcols.iter().map(|t| to_new(&t.expr)).collect();
    let base_col = |attno: i16| -> std::result::Result<i16, &'static str> {
        let t = vcols.get(attno as usize - 1).ok_or("")?;
        match &t.expr {
            Expr::Var(v) if v.varno == b && v.varlevelsup == 0 && v.varattno > 0 => Ok(v.varattno),
            _ => Err(crate::view::col_updatable(b, t).unwrap_or("")),
        }
    };
    // The view columns a command assigns, checked updatable.
    let assigned: Vec<(i16, Expr)> = match q.command_type {
        CmdType::Insert => q
            .target_list
            .iter()
            .map(|t| (t.resno, t.expr.clone()))
            .collect(),
        CmdType::Update => (q.target_list.iter())
            .filter(|t| {
                !t.resjunk
                    && !matches!(&t.expr, Expr::Var(v)
                        if v.varno == rti && v.varlevelsup == 0 && v.varattno == t.resno)
            })
            .map(|t| (t.resno, t.expr.clone()))
            .collect(),
        _ => Vec::new(),
    };
    for (attno, _) in &assigned {
        if let Err(why) = base_col(*attno) {
            let col = vcols[*attno as usize - 1].resname.as_deref().unwrap_or("");
            return Err(if q.command_type == CmdType::Insert {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot insert into column \"%s\" of view \"%s\"", col, &vname
                )
            } else {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot update column \"%s\" of view \"%s\"", col, &vname
                )
            }
            .detail("%s", vec![errors::Arg::from(why)]));
        }
    }
    // ReplaceVarsFromTargetList over the whole query.
    let mut subst = |v: &Var, d: u32| -> Option<Expr> {
        if v.varno != rti || v.varlevelsup != d {
            return None;
        }
        Some(match exprs.get((v.varattno as usize).wrapping_sub(1)) {
            Some(e) if v.varattno > 0 => level_copy(e, d),
            _ => Expr::Var(Var {
                varno: new,
                ..v.clone()
            }),
        })
    };
    map_query_vars(q, 0, &mut subst);
    let assigned: Vec<(i16, Expr)> = (assigned.into_iter())
        .map(|(a, mut e)| {
            map_vars(&mut e, 0, &mut subst);
            (base_col(a).unwrap_or(a), e)
        })
        .collect();
    fn retarget(n: &mut JoinNode, from: usize, to: usize) {
        match n {
            JoinNode::Rel(r) if *r == from => *r = to,
            JoinNode::Join(j) => {
                retarget(&mut j.larg, from, to);
                retarget(&mut j.rarg, from, to);
            }
            _ => {}
        }
    }
    for n in &mut q.jointree.fromlist {
        retarget(n, rti, new);
    }
    if q.command_type != CmdType::Insert
        && let Some(vqual) = &vq.jointree.quals
    {
        let vqual = to_new(vqual);
        q.jointree.quals = Some(match q.jointree.quals.take() {
            None => vqual,
            Some(w) => Expr::Bool(BoolExpr {
                boolop: parser::ast::BoolExprType::And,
                args: vec![w, vqual],
                location: Loc(-1),
            }),
        });
    }
    // The target list over the base relation (rewriteTargetListIU).
    let attrs = cat.columns(base).to_vec();
    let cx = Cx {
        cat,
        sp,
        sql: "",
        dt: crate::exec::typeio::default_dt(),
        params: None,
        warnings: Default::default(),
    };
    let entry = |a: &catalog::PgAttribute, expr: Expr| TargetEntry {
        expr,
        resno: a.attnum,
        resname: Some(a.attname.clone()),
        ressortgroupref: 0,
        resorigtbl: 0,
        resorigcol: 0,
        resjunk: false,
    };
    let mut tl = Vec::new();
    for a in &attrs {
        let mut given = assigned
            .iter()
            .find(|s| s.0 == a.attnum)
            .map(|s| s.1.clone());
        // DEFAULT written for a view column without a default of its own:
        // the base column's default (or generation) applies.
        let marker = match &given {
            Some(Expr::NextValue(n)) => n.seqid == 0,
            // a multi-row VALUES column of nothing but DEFAULTs
            Some(Expr::Var(v)) => matches!(
                q.rtable.get(v.varno.wrapping_sub(1)).map(|r| &r.kind),
                Some(RteKind::Values { lists, .. }) if lists.iter().all(|l| matches!(
                    l.get(v.varattno as usize - 1),
                    Some(Expr::NextValue(n)) if n.seqid == 0))
            ),
            _ => false,
        };
        if marker {
            // (a generated column stays a marker: its value is computed later)
            given = Some(if a.attgenerated != 0 {
                Expr::NextValue(NextValueExpr {
                    seqid: 0,
                    type_id: a.atttypid,
                })
            } else {
                cx.column_default_or_domain_null(a)?
                    .unwrap_or_else(|| crate::analyze::null_const(a.atttypid))
            });
        }
        let e = match (q.command_type, given) {
            (cmd, Some(e)) => Some(crate::analyze::identity_assigned(
                cat,
                a,
                cmd == CmdType::Insert,
                q.override_,
                e,
            )?),
            (CmdType::Insert, None) if !a.attisdropped => cx.column_default_or_domain_null(a)?,
            (CmdType::Insert, None) => None,
            (_, None) if a.attisdropped => Some(crate::analyze::null_const(
                crate::exec::typeio::oid::UNKNOWN,
            )),
            (_, None) if a.attgenerated == b'v' => Some(crate::analyze::null_const(a.atttypid)),
            (_, None) => Some(crate::analyze::var(
                new,
                a.attnum,
                a.atttypid,
                a.atttypmod,
                a.attcollation,
            )),
        };
        if let Some(e) = e {
            tl.push(entry(a, e));
        }
    }
    if q.command_type != CmdType::Insert {
        let n = tl.len() as i16 + 1;
        tl.push(TargetEntry {
            expr: crate::analyze::var(new, -1, 27, -1, 0),
            resno: n,
            resname: Some("ctid".into()),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        });
    }
    q.target_list = tl;
    q.result_relation = new;
    // The view's own entry stays (Vars no longer point at it) but isn't
    // read any more.
    q.rtable[rti - 1].kind = RteKind::Values {
        lists: Vec::new(),
        coltypes: Vec::new(),
        coltypmods: Vec::new(),
    };
    Ok(())
}

/// `relation_is_updatable`: the `1 << CmdType` bits of the commands
/// `reloid` supports (no rules other than views' `_RETURN`, no triggers,
/// no foreign tables yet). `cols`: only these columns (attnums) count.
pub(crate) fn relation_is_updatable(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    reloid: Oid,
    outer: &mut Vec<Oid>,
    cols: Option<&[i16]>,
) -> Result<i32> {
    const ALL_EVENTS: i32 = (1 << 2) | (1 << 3) | (1 << 4);
    let Some(rel) = cat.rel(reloid) else {
        return Ok(0);
    };
    if outer.contains(&reloid) {
        return Ok(0);
    }
    match rel.relkind {
        b'r' | b'p' => return Ok(ALL_EVENTS),
        b'v' => {}
        _ => return Ok(0),
    }
    let vq = view_query(cat, sp, reloid)?;
    if crate::view::not_auto_updatable(&vq, false).is_some() {
        return Ok(0);
    }
    let [JoinNode::Rel(b)] = vq.jointree.fromlist[..] else {
        return Ok(0);
    };
    // view_cols_are_auto_updatable, as (view attnum, base attnum).
    let mut updatable: Vec<(i16, i16)> = Vec::new();
    for t in vq.target_list.iter().filter(|t| !t.resjunk) {
        if crate::view::col_updatable(b, t).is_none()
            && let Expr::Var(v) = &t.expr
            && cols.is_none_or(|c| c.contains(&t.resno))
        {
            updatable.push((t.resno, v.varattno));
        }
    }
    let mut events = if updatable.is_empty() {
        1 << 4
    } else {
        ALL_EVENTS
    };
    if let RteKind::Relation {
        relid,
        relkind: b'v',
        ..
    } = vq.rtable[b - 1].kind
    {
        let base_cols: Vec<i16> = updatable.iter().map(|c| c.1).collect();
        outer.push(reloid);
        let r = relation_is_updatable(cat, sp, relid, outer, Some(&base_cols));
        outer.pop();
        events &= r?;
    }
    Ok(events)
}

/// What a whole-row reference to each range table entry becomes: the row
/// type and a column Var per output column (`None`: not supported).
type RowTemplates = Vec<Option<(Oid, Vec<String>, Vec<Expr>)>>;

fn row_templates(cat: &CatalogSnapshot, q: &Query) -> RowTemplates {
    let var = |varno, varattno, vartype, vartypmod, varcollid| {
        Expr::Var(Var {
            varno,
            varattno,
            vartype,
            vartypmod,
            varcollid,
            varlevelsup: 0,
            location: Loc(-1),
        })
    };
    q.rtable
        .iter()
        .enumerate()
        .map(|(i, rte)| match &rte.kind {
            RteKind::Relation { relid, .. } => {
                let reltype = cat.rel(*relid)?.reltype;
                let cols = cat.columns(*relid);
                let args = cols
                    .iter()
                    .map(|a| {
                        if a.attisdropped {
                            crate::analyze::null_const(types::typoid::INT4)
                        } else {
                            var(i + 1, a.attnum, a.atttypid, a.atttypmod, a.attcollation)
                        }
                    })
                    .collect();
                Some((reltype, Vec::new(), args))
            }
            RteKind::Subquery(sq) => {
                let tl: Vec<_> = sq.target_list.iter().filter(|t| !t.resjunk).collect();
                let names = tl
                    .iter()
                    .map(|t| t.resname.clone().unwrap_or_default())
                    .collect();
                let args = tl
                    .iter()
                    .map(|t| {
                        var(
                            i + 1,
                            t.resno,
                            t.expr.typ(),
                            t.expr.typmod(),
                            t.expr.collation(),
                        )
                    })
                    .collect();
                Some((catalog::pseudo::RECORD, names, args))
            }
            _ => None,
        })
        .collect()
}

/// Replace the whole-row Vars (`varattno` 0) a stored tree may hold with
/// `ROW(columns)` (see `whole_row_expr` in the analyzer). `stack` holds
/// the row templates of the enclosing query levels, outermost first.
fn expand_whole_row_vars(cat: &CatalogSnapshot, q: &mut Query, stack: &mut Vec<RowTemplates>) {
    stack.push(row_templates(cat, q));
    for e in q.exprs_mut() {
        expand_expr(cat, e, stack);
    }
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            expand_whole_row_vars(cat, sq, stack);
        }
    }
    for c in &mut q.cte_list {
        expand_whole_row_vars(cat, &mut c.query, stack);
    }
    stack.pop();
}

fn expand_expr(cat: &CatalogSnapshot, e: &mut Expr, stack: &mut Vec<RowTemplates>) {
    if let Expr::Var(v) = e
        && v.varattno == 0
        && (v.varlevelsup as usize) < stack.len()
        && let Some(Some((typ, names, args))) =
            stack[stack.len() - 1 - v.varlevelsup as usize].get(v.varno - 1)
    {
        let mut args = args.clone();
        for a in &mut args {
            if let Expr::Var(x) = a {
                x.varlevelsup = v.varlevelsup;
            }
        }
        *e = Expr::Row(RowExpr {
            args,
            row_typeid: *typ,
            row_format: parser::ast::CoercionForm::ImplicitCast,
            colnames: names.clone(),
            location: Loc(-1),
        });
        return;
    }
    if let Expr::SubLink(s) = e {
        expand_whole_row_vars(cat, &mut s.subselect, stack);
    }
    for c in e.children_mut() {
        expand_expr(cat, c, stack);
    }
}
