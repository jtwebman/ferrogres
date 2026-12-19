//! The rewriter (src/backend/rewrite/rewriteHandler.c), run on an analyzed
//! query before planning. [`query_rewrite`] (`QueryRewrite`) first fires
//! the INSERT/UPDATE/DELETE rules of the target (`RewriteQuery`,
//! `fireRules`, `rewriteRuleAction`): a statement may become several, or
//! none. INSERT/UPDATE/DELETE on a view without INSTEAD rules go to its
//! base table (`rewriteTargetView`), or stay on the view when it has an
//! INSTEAD OF trigger for the command (the old rows then come from the
//! view's query). Then each view in a range table becomes a subquery
//! holding its `_RETURN` rule's action (`fireRIRrules`,
//! `ApplyRetrieveRule`), and simple SQL functions are inlined
//! ([`crate::inline`]; upstream does that in the planner).

use crate::analyze::Cx;
use crate::nodes::read::{level_copy, map_query_vars, map_vars};
use crate::nodes::*;
use crate::rowsecurity::{Rls, RlsEnv};
use crate::rulecmds::{NEW_VARNO, OLD_VARNO};
use catalog::{CatalogSnapshot, SearchPath};
use errors::{Result, error, sqlstate};
use storage::Oid;

/// `QueryRewrite` for one analyzed statement that must stay one
/// statement (in place).
pub(crate) fn rewrite(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    rls: Option<RlsEnv>,
    q: &mut Query,
) -> Result<()> {
    let orig = std::mem::replace(q, crate::analyze::empty_query(CmdType::Select));
    let (mut qs, tag) = query_rewrite(cat, sp, dt, rls, Box::new(orig))?;
    if qs.len() != 1 || tag != Some(0) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "%s is not supported yet", "a statement that rules turn into other statements here"
        ));
    }
    *q = *qs.pop().unwrap();
    Ok(())
}

/// `QueryRewrite`: the queries to run for `q`, in order, and which of
/// them sets the command tag (none: the tag is `q`'s command with no
/// rows). `rls`: the user and `row_security` setting row-level security
/// policies are applied for (`None`: none are).
// (boxed: each query is moved on whole, 960 bytes a copy)
#[allow(clippy::vec_box)]
pub(crate) fn query_rewrite(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    rls: Option<RlsEnv>,
    q: Box<Query>,
) -> Result<(Vec<Box<Query>>, Option<usize>)> {
    query_rewrite_plain(cat, sp, dt, rls, q, true).map(|(qs, tag, _)| (qs, tag))
}

/// [`query_rewrite`], also telling whether the result is just the original
/// query with nothing for [`fire_rir_rules`] to do: no rule actions, views,
/// sublinks or row security brought relations in (SQL-function inlining
/// takes no FROM or sublinks), so `AcquireRewriteLocks` has nothing new to lock.
/// `sublinks` false: `q`'s analysis made none ([`crate::analyze::Opened`]).
#[allow(clippy::vec_box)]
pub(crate) fn query_rewrite_plain(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    rls: Option<RlsEnv>,
    q: Box<Query>,
    sublinks: bool,
) -> Result<(Vec<Box<Query>>, Option<usize>, bool)> {
    let orig_cmd = q.command_type;
    let list = rewrite_query(
        cat,
        sp,
        q,
        Source::Original,
        &mut Vec::new(),
        rls.is_some_and(|e| e.replica),
        rls.is_some_and(|e| e.restrict_view),
    )?;
    let (mut out, mut tag, mut last_instead) = (Vec::new(), None, None);
    let mut all_plain = list.len() == 1;
    for (i, (mut q, src)) in list.into_iter().enumerate() {
        // (a rule action is not the analyzed query)
        let is_plain = plain(cat, &q, sublinks || src != Source::Original);
        all_plain &= is_plain && src == Source::Original;
        if !is_plain {
            let mut r = Rls::new(rls);
            fire_rir_rules(cat, sp, &mut q, &mut Vec::new(), &mut r)?;
            crate::inline::inline_srfs(cat, sp, dt, rls.map(|e| e.user), &mut q, &mut |body| {
                fire_rir_rules(cat, sp, body, &mut Vec::new(), &mut r)
            })?;
            q.has_row_security = r.used;
            q.rls_perms = r.perms;
        }
        crate::generated::expand_virtual(cat, &mut q);
        crate::inline::inline_query(cat, sp, dt, rls.map(|e| e.user), &mut q)?;
        match src {
            Source::Original => tag = Some(i),
            Source::Instead | Source::QualInstead
                if q.command_type == orig_cmd && q.utility.is_none() =>
            {
                last_instead = Some(i)
            }
            _ => {}
        }
        out.push(q);
    }
    Ok((out, tag.or(last_instead), all_plain))
}

/// Nothing for [`fire_rir_rules`] or `inline_srfs` to do in `q` (the
/// common case, checked without walking it more than once): no WITH, no
/// views, subqueries or functions in FROM, no tables with row security
/// and no sublinks (`sublinks` false: the analysis made none, and with
/// no rules on its tables the rewriter brought in none).
fn plain(cat: &CatalogSnapshot, q: &Query, mut sublinks: bool) -> bool {
    if !q.cte_list.is_empty() {
        return false;
    }
    let rels_plain = q.rtable.iter().all(|rte| match rte.kind {
        RteKind::Relation { relid, relkind, .. } => {
            relkind != b'v'
                && (relid < storage::xact::FIRST_NORMAL_OBJECT_ID
                    || cat.rel(relid).is_some_and(|r| {
                        // (a rule's qualification or action may have sublinks)
                        sublinks |= r.relhasrules;
                        !r.relrowsecurity
                    }))
        }
        RteKind::Join { .. } | RteKind::Values { .. } | RteKind::Group { .. } => true,
        _ => false,
    });
    if !rels_plain {
        return false;
    }
    if !sublinks {
        return true;
    }
    let mut sublink = false;
    q.for_each_expr(|e| {
        walk_expr(e, 0, &mut |e, _| {
            sublink |= matches!(e, Expr::SubLink(_));
            !sublink
        })
    });
    !sublink
}

/// BeginCopy's check of what `COPY (INSERT/UPDATE/DELETE ...)` rewrites to.
pub(crate) fn copy_rule_check(cat: &CatalogSnapshot, sp: &SearchPath, q: Query) -> Result<()> {
    let list = rewrite_query(
        cat,
        sp,
        Box::new(q),
        Source::Original,
        &mut Vec::new(),
        false,
        false,
    )?;
    if list.is_empty() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "DO INSTEAD NOTHING rules are not supported for COPY"
        ));
    }
    if list.len() > 1 {
        for (_, s) in &list {
            match s {
                Source::QualInstead => {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "conditional DO INSTEAD rules are not supported for COPY"
                    ));
                }
                Source::NonInstead => {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "DO ALSO rules are not supported for COPY"
                    ));
                }
                _ => {}
            }
        }
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "multi-statement DO INSTEAD rules are not supported for COPY"
        ));
    }
    // (the only utility command a rule can make is NOTIFY)
    if list[0].0.utility.is_some() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "COPY query must not be a utility command"
        ));
    }
    Ok(())
}

/// Where a rewritten query came from (`QuerySource`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    Original,
    Instead,
    QualInstead,
    NonInstead,
}

/// A rule of the target relation (`RewriteRule`).
struct Rule {
    qual: Option<Expr>,
    /// `None`: NOTHING.
    actions: Vec<Option<Query>>,
    instead: bool,
}

/// `matchLocks`: the enabled rules of `relid` for `q`'s command, by
/// name, and whether it has an ON UPDATE rule.
fn match_locks(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    relid: Oid,
    q: &Query,
    replica: bool,
) -> Result<(Vec<Rule>, bool)> {
    let ev = match q.command_type {
        CmdType::Update => b'2',
        CmdType::Insert => b'3',
        CmdType::Delete => b'4',
        _ => 0,
    };
    let mut out = Vec::new();
    let mut has_update = false;
    for r in cat.rules(relid) {
        has_update |= r.ev_type == b'2';
        // matches rewriteHandler.c matchLocks: ENABLE RULE (origin) rules
        // don't fire in a replica session, ENABLE REPLICA ones only there
        if r.ev_type == b'1'
            || match r.ev_enabled {
                b'D' => true,
                b'R' => !replica,
                b'A' => false,
                _ => replica,
            }
        {
            continue;
        }
        if q.command_type == CmdType::Merge {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot execute MERGE on relation \"%s\"",
                cat.rel(relid).map_or("", |r| &r.relname)
            )
            .detail("MERGE is not supported for relations with rules.", vec![]));
        }
        if r.ev_type != ev {
            continue;
        }
        // the actions run as the relation's owner (setRuleCheckAsUser)
        let owner = cat.rel(relid).map_or(0, |r| r.relowner);
        let mut actions = crate::nodes::read::string_to_rule_actions(&r.ev_action)?;
        for a in actions.iter_mut().flatten() {
            expand_whole_row_vars(cat, a, &mut Vec::new(), false);
            complete(cat, sp, a)?;
            crate::aclchk::mark_stored(cat, a, owner);
        }
        let mut qual = match &*r.ev_qual {
            "<>" => None,
            s => Some(crate::nodes::read::string_to_node(s)?),
        };
        if let Some(e) = &mut qual {
            crate::aclchk::mark_sublinks(cat, e, owner);
        }
        out.push(Rule {
            qual,
            actions,
            instead: r.is_instead,
        });
    }
    Ok((out, has_update))
}

/// `RewriteQuery`: fire the INSERT/UPDATE/DELETE rules on `q` (and on the
/// queries they make), auto-update views; the resulting queries in order.
/// `events`: the (relation, command) pairs being rewritten, outermost
/// first.
fn rewrite_query(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    mut q: Box<Query>,
    src: Source,
    events: &mut Vec<(Oid, CmdType)>,
    replica: bool,
    restrict_view: bool,
) -> Result<Vec<(Box<Query>, Source)>> {
    errors::check_stack_depth()?;
    // data-modifying WITH queries first
    for i in 0..q.cte_list.len() {
        if q.cte_list[i].query.command_type == CmdType::Select {
            continue;
        }
        let cq = std::mem::replace(
            &mut q.cte_list[i].query,
            crate::analyze::empty_query(CmdType::Select),
        );
        let mut stuff = rewrite_query(
            cat,
            sp,
            Box::new(cq),
            Source::Original,
            events,
            replica,
            restrict_view,
        )?;
        // matches rewriteHandler.c RewriteQuery
        let msg = match stuff.len() {
            1 if stuff[0].0.utility.is_some() => {
                "DO INSTEAD NOTIFY rules are not supported for data-modifying statements in WITH"
            }
            1 => {
                q.cte_list[i].query = *stuff.pop().unwrap().0;
                continue;
            }
            0 => "DO INSTEAD NOTHING rules are not supported for data-modifying statements in WITH",
            _ if stuff.iter().any(|s| s.1 == Source::QualInstead) => {
                "conditional DO INSTEAD rules are not supported for data-modifying statements in WITH"
            }
            _ if stuff.iter().any(|s| s.1 == Source::NonInstead) => {
                "DO ALSO rules are not supported for data-modifying statements in WITH"
            }
            _ => {
                "multi-statement DO INSTEAD rules are not supported for data-modifying statements in WITH"
            }
        };
        return Err(errors::PgError::new(
            errors::Severity::Error,
            sqlstate::FEATURE_NOT_SUPPORTED,
            msg,
            vec![],
        ));
    }
    // (only row security asks, of a table with it or one a view expands to)
    if q.result_relation > 0
        && q.result_select.is_none()
        && let RteKind::Relation { relid, relkind, .. } = q.rte(q.result_relation).kind
        && (relkind == b'v' || cat.rel(relid).is_none_or(|r| r.relrowsecurity))
    {
        q.result_select = Some(crate::rowsecurity::reads_result(&q));
    }
    values_defaults(cat, sp, &mut q)?;
    // DEFAULTs an auto-updatable view left for its base table
    let defaults_remaining = values_marker_rte(&q);
    let event = q.command_type;
    let has_ctes = !q.cte_list.is_empty();
    let mut instead = false;
    let mut qual_product = None;
    let mut rewritten = Vec::new();
    if event != CmdType::Select && q.result_relation > 0 {
        let rti = q.result_relation;
        let RteKind::Relation { relid, relkind, .. } = q.rtable[rti - 1].kind else {
            unreachable!("result relation is a relation")
        };
        let relname: &str = cat.rel(relid).map_or("", |r| &r.relname);
        let has_returning = !q.returning_list.is_empty();
        let has_on_conflict = q.on_conflict.is_some();
        let (locks, has_update) = match_locks(cat, sp, relid, &q, replica)?;
        let mut returning = false;
        let mut updatable_view = false;
        let mut products = fire_rules(
            cat,
            sp,
            &q,
            rti,
            &locks,
            &mut instead,
            &mut returning,
            &mut qual_product,
        )?;
        let had_products = !products.is_empty();
        if let Some(vi) = defaults_remaining {
            for (pt, _) in &mut products {
                values_rte_to_nulls(pt, vi);
            }
        }
        if !instead && relkind == b'v' && !query_has_instead_trigger(cat, relid, &q) {
            if qual_product.is_some() {
                return Err(not_updatable_q(
                    cat,
                    relid,
                    &q,
                    "Views with conditional DO INSTEAD rules are not automatically updatable.",
                ));
            }
            rewrite_target_view(cat, sp, &mut q, rti, restrict_view)?;
            let pt = std::mem::replace(&mut *q, crate::analyze::empty_query(event));
            if event == CmdType::Insert {
                products.insert(0, (pt, src));
            } else {
                products.push((pt, src));
            }
            instead = true;
            returning = true;
            updatable_view = true;
        }
        if !products.is_empty() {
            if events.contains(&(relid, event)) {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "infinite recursion detected in rules for relation \"%s\"", relname
                ));
            }
            events.push((relid, event));
            for (pt, s) in products {
                let r = rewrite_query(cat, sp, Box::new(pt), s, events, replica, restrict_view);
                match r {
                    Ok(r) => rewritten.extend(r),
                    Err(e) => {
                        events.pop();
                        return Err(e);
                    }
                }
            }
            events.pop();
        }
        if (instead || qual_product.is_some()) && has_returning && !returning {
            let (msg, hint) = match event {
                CmdType::Insert => (
                    "cannot perform INSERT RETURNING on relation \"%s\"",
                    "You need an unconditional ON INSERT DO INSTEAD rule with a RETURNING clause.",
                ),
                CmdType::Update => (
                    "cannot perform UPDATE RETURNING on relation \"%s\"",
                    "You need an unconditional ON UPDATE DO INSTEAD rule with a RETURNING clause.",
                ),
                _ => (
                    "cannot perform DELETE RETURNING on relation \"%s\"",
                    "You need an unconditional ON DELETE DO INSTEAD rule with a RETURNING clause.",
                ),
            };
            return Err(errors::PgError::new(
                errors::Severity::Error,
                sqlstate::FEATURE_NOT_SUPPORTED,
                msg,
                errors::args![relname],
            )
            .hint(hint, vec![]));
        }
        if has_on_conflict && (had_products || has_update) && !updatable_view {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "INSERT with ON CONFLICT clause cannot be used with table that has INSERT or UPDATE rules"
            ));
        }
    }
    // INSERT first, UPDATE and DELETE last (so the rule actions still
    // see the old rows)
    if !instead {
        let q = qual_product.map(Box::new).unwrap_or(q);
        if q.command_type == CmdType::Insert {
            rewritten.insert(0, (q, src));
        } else {
            rewritten.push((q, src));
        }
    }
    if has_ctes && rewritten.len() > 1 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "WITH cannot be used in a query that is rewritten by rules into multiple queries"
        ));
    }
    Ok(rewritten)
}

/// `rewriteTargetListIU` for the INSERT actions of a MERGE on a table:
/// DEFAULT markers, identity columns, defaults for the columns not given,
/// attribute order (the analyzer leaves the list as written).
fn merge_insert_defaults(cat: &CatalogSnapshot, sp: &SearchPath, q: &mut Query) -> Result<()> {
    let RteKind::Relation { relid, relkind, .. } = q.rtable[q.result_relation - 1].kind else {
        return Ok(());
    };
    let cx = Cx {
        cat,
        sp,
        sql: "",
        dt: crate::exec::typeio::default_dt_in(cat.encoding()),
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let attrs = cat.columns(relid);
    // a view's actions are rewritten against its base table
    // (rewrite_target_view); here only the view's own column defaults
    if relkind == b'v' {
        for a in &mut q.merge_action_list {
            if a.command != parser::ast::CmdType::Insert {
                continue;
            }
            for at in attrs.iter().filter(|x| !x.attisdropped) {
                if !a.target_list.iter().any(|t| t.resno == at.attnum)
                    && let Some(e) = cx.column_default_or_domain_null(at)?
                {
                    a.target_list.push(TargetEntry {
                        expr: e,
                        resno: at.attnum,
                        resname: Some(at.attname.clone()),
                        ressortgroupref: 0,
                        resorigtbl: 0,
                        resorigcol: 0,
                        resjunk: false,
                    });
                }
            }
            a.target_list.sort_by_key(|t| t.resno);
        }
        return Ok(());
    }
    for a in &mut q.merge_action_list {
        if a.command != parser::ast::CmdType::Insert {
            continue;
        }
        let mut tq = crate::analyze::empty_query(CmdType::Insert);
        tq.override_ = a.override_;
        tq.target_list = std::mem::take(&mut a.target_list);
        for t in &mut tq.target_list {
            let at = attrs.iter().find(|x| x.attnum == t.resno);
            if let Some(at) = at
                && at.attgenerated == 0
                && at.attidentity == 0
                && matches!(&t.expr, Expr::NextValue(n) if n.seqid == 0)
            {
                t.expr = cx
                    .column_default_or_domain_null(at)?
                    .unwrap_or_else(|| crate::analyze::null_const(at.atttypid));
            }
        }
        crate::analyze::complete_insert(&cx, &mut tq, attrs)?;
        a.target_list = tq.target_list;
    }
    Ok(())
}

/// `rewriteValuesRTE`: DEFAULT markers of an INSERT's multi-row VALUES
/// become the target column's default (or NULL).
fn values_defaults(cat: &CatalogSnapshot, sp: &SearchPath, q: &mut Query) -> Result<()> {
    if q.command_type == CmdType::Merge && q.result_relation > 0 {
        return merge_insert_defaults(cat, sp, q);
    }
    if q.command_type != CmdType::Insert || q.result_relation == 0 {
        return Ok(());
    }
    let RteKind::Relation { relid, relkind, .. } = q.rtable[q.result_relation - 1].kind else {
        return Ok(());
    };
    // an auto-updatable view's markers are resolved against its base table
    // (rewrite_target_view); one with an INSTEAD OF trigger or an
    // unconditional INSTEAD rule gets its own default, else NULL
    if relkind == b'v'
        && !view_has_instead_trigger(cat, relid, CmdType::Insert)
        && !cat
            .rules(relid)
            .iter()
            .any(|r| r.ev_type == b'3' && r.is_instead && &*r.ev_qual == "<>")
    {
        return Ok(());
    }
    let is_marker = |e: &Expr| matches!(e, Expr::NextValue(n) if n.seqid == 0);
    let cx = Cx {
        cat,
        sp,
        sql: "",
        dt: crate::exec::typeio::default_dt_in(cat.encoding()),
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    for r in 0..q.rtable.len() {
        let RteKind::Values { lists, .. } = &q.rtable[r].kind else {
            continue;
        };
        if !lists.iter().flatten().any(is_marker) {
            continue;
        }
        let ncols = lists[0].len();
        let mut repl: Vec<Option<Expr>> = vec![None; ncols];
        for c in 0..ncols {
            if !lists.iter().any(|l| is_marker(&l[c])) {
                continue;
            }
            // the target column fed by this VALUES column
            let at = q.target_list.iter().find(|t| {
                t.expr
                    .vars()
                    .iter()
                    .any(|v| v.varlevelsup == 0 && v.varno == r + 1 && v.varattno as usize == c + 1)
            });
            let Some(a) = at.and_then(|t| cat.attribute(relid, t.resno)) else {
                continue;
            };
            // a generated column's marker stays (its value is computed later)
            if a.attgenerated != 0 {
                continue;
            }
            repl[c] = Some(
                cx.column_default_or_domain_null(a)?
                    .unwrap_or_else(|| crate::analyze::null_const(a.atttypid)),
            );
        }
        let RteKind::Values { lists, .. } = &mut q.rtable[r].kind else {
            unreachable!()
        };
        for l in lists {
            for (e, rep) in l.iter_mut().zip(&repl) {
                if let Some(rep) = rep
                    && is_marker(e)
                {
                    *e = rep.clone();
                }
            }
        }
    }
    Ok(())
}

fn is_default_marker(e: &Expr) -> bool {
    matches!(e, Expr::NextValue(n) if n.seqid == 0)
}

/// The VALUES entry of an INSERT into a view still holding DEFAULT markers
/// after `values_defaults` (left for the base table of an auto-updatable
/// view): the `defaults_remaining` case of RewriteQuery.
fn values_marker_rte(q: &Query) -> Option<usize> {
    if q.command_type != CmdType::Insert || q.result_relation == 0 {
        return None;
    }
    let RteKind::Relation { relkind: b'v', .. } = q.rtable[q.result_relation - 1].kind else {
        return None;
    };
    q.rtable.iter().position(
        |r| matches!(&r.kind, RteKind::Values { lists, .. } if lists.iter().flatten().any(is_default_marker)),
    )
}

/// `rewriteValuesRTEToNulls`: a rule action's copy of the VALUES entry
/// `vi` (in its SELECT part for INSERT ... SELECT) gets NULL for each
/// remaining DEFAULT marker.
fn values_rte_to_nulls(pt: &mut Query, vi: usize) {
    let sub = match pt.jointree.fromlist[..] {
        [JoinNode::Rel(r)] if pt.command_type == CmdType::Insert => {
            matches!(&pt.rtable[r - 1].kind, RteKind::Subquery(sq) if sq.command_type == CmdType::Select)
                .then_some(r)
        }
        _ => None,
    };
    let pt = match sub {
        Some(r) => match &mut pt.rtable[r - 1].kind {
            RteKind::Subquery(sq) => &mut **sq,
            _ => unreachable!(),
        },
        None => pt,
    };
    if let Some(RteKind::Values { lists, .. }) = pt.rtable.get_mut(vi).map(|r| &mut r.kind) {
        for e in lists.iter_mut().flatten() {
            if let Expr::NextValue(n) = e
                && n.seqid == 0
            {
                *e = crate::analyze::null_const(n.type_id);
            }
        }
    }
}

/// `fireRules`: the actions of `locks` adjusted for `q` (whose target is
/// `rti`). Sets `instead` for an unqualified INSTEAD rule, `returning`
/// when an action took over the RETURNING list, and `qual_product` to
/// `q` with the negated qualifications of the qualified INSTEAD rules.
#[allow(clippy::too_many_arguments)]
fn fire_rules(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    q: &Query,
    rti: usize,
    locks: &[Rule],
    instead: &mut bool,
    returning: &mut bool,
    qual_product: &mut Option<Query>,
) -> Result<Vec<(Query, Source)>> {
    let mut out = Vec::new();
    for rule in locks {
        let src = match (rule.instead, &rule.qual) {
            (true, Some(_)) => Source::QualInstead,
            (true, None) => {
                *instead = true;
                Source::Instead
            }
            _ => Source::NonInstead,
        };
        if src == Source::QualInstead && !*instead {
            let qp = qual_product.get_or_insert_with(|| q.clone());
            add_inverted_qual(cat, qp, rule.qual.as_ref().unwrap(), rti);
        }
        for a in rule.actions.iter().flatten() {
            let a = rewrite_rule_action(cat, sp, q, a, rule.qual.as_ref(), rti, returning)?;
            out.push((a, src));
        }
    }
    Ok(out)
}

/// Is `rti` a top-level join tree item of `q`, or read by its quals?
fn jointree_uses(q: &Query, rti: usize) -> bool {
    fn walk(n: &JoinNode, rti: usize) -> bool {
        match n {
            JoinNode::Rel(r) => *r == rti,
            JoinNode::Join(j) => {
                j.rtindex == rti
                    || walk(&j.larg, rti)
                    || walk(&j.rarg, rti)
                    || j.quals
                        .as_ref()
                        .is_some_and(|e| crate::rulecmds::expr_uses(e, rti))
            }
        }
    }
    q.jointree.fromlist.iter().any(|n| walk(n, rti))
        || (q.jointree.quals.as_ref()).is_some_and(|e| crate::rulecmds::expr_uses(e, rti))
}

/// `AddQual`: AND `qual` into `q`'s WHERE.
fn add_qual(q: &mut Query, qual: Expr) {
    q.jointree.quals = Some(match q.jointree.quals.take() {
        None => qual,
        Some(w) => Expr::Bool(BoolExpr {
            boolop: parser::ast::BoolExprType::And,
            args: vec![w, qual],
            location: Loc(-1),
        }),
    });
}

/// `ReplaceVarsFromTargetList`: Vars of `varno` (at the level they are
/// found) become the expression of the target entry with their attnum;
/// those without one become `nomatch`'s (a Var of that entry, or a NULL
/// when `None`).
fn replace_vars_from_tlist(
    varno: usize,
    tl: &[TargetEntry],
    nomatch: Option<usize>,
) -> impl FnMut(&Var, u32) -> Option<Expr> + '_ {
    move |v, d| {
        if v.varno != varno || v.varlevelsup != d {
            return None;
        }
        if let Some(t) = tl.iter().find(|t| t.resno == v.varattno && v.varattno > 0) {
            return Some(level_copy(&t.expr, d));
        }
        Some(match nomatch {
            Some(n) => Expr::Var(Var {
                varno: n,
                ..v.clone()
            }),
            None => Expr::Const(Const {
                consttype: v.vartype,
                consttypmod: v.vartypmod,
                constcollid: v.varcollid,
                constlen: -2,
                value: None,
                location: Loc(-1),
            }),
        })
    }
}

/// `get_generated_columns` for a rule: an entry per generated column of
/// `q`'s target `rti`, its expression over the NEW row (`new_varno`)
/// rewritten with `q`'s target list, so `NEW.gen_col` sees the value the
/// column will get (rewriteHandler.c rewriteRuleAction).
fn generated_entries(
    cat: &CatalogSnapshot,
    q: &Query,
    rti: usize,
    new_varno: usize,
    nomatch: Option<usize>,
) -> Vec<TargetEntry> {
    let Some(RteKind::Relation { relid, .. }) = q.rtable.get(rti.wrapping_sub(1)).map(|r| &r.kind)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for a in cat.attributes(*relid) {
        if a.attgenerated == 0 || a.attisdropped || a.attnum <= 0 {
            continue;
        }
        let Some(d) = cat.attrdef(*relid, a.attnum) else {
            continue;
        };
        let Ok(mut e) = crate::nodes::read::string_to_node(&d.adbin) else {
            continue;
        };
        map_vars(&mut e, 0, &mut |v, d| {
            (v.varno == 1 && v.varlevelsup == d).then(|| {
                Expr::Var(Var {
                    varno: new_varno,
                    ..v.clone()
                })
            })
        });
        map_vars(
            &mut e,
            0,
            &mut replace_vars_from_tlist(new_varno, &q.target_list, nomatch),
        );
        out.push(TargetEntry {
            expr: e,
            resno: a.attnum,
            resname: None,
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        });
    }
    out
}

/// What a RETURNING OLD/NEW Var `v` (`d` levels up) becomes when replaced
/// by `e` (`ReplaceVarFromTargetList`): `e`'s references to `result_rel`
/// read the same OLD/NEW row, and anything but a plain column of it is NULL
/// when that row doesn't exist.
fn with_returning(mut e: Expr, v: &Var, result_rel: usize, d: u32) -> Expr {
    if v.varreturningtype == ReturningType::Default {
        return e;
    }
    map_vars(&mut e, d, &mut |x, dd| {
        (x.varno == result_rel && x.varlevelsup == dd).then(|| {
            Expr::Var(Var {
                varreturningtype: v.varreturningtype,
                ..x.clone()
            })
        })
    });
    if !matches!(&e, Expr::Var(x) if x.varno == result_rel && x.varlevelsup == d) {
        e = Expr::Returning(Box::new(ReturningExpr {
            retlevelsup: d,
            retold: v.varreturningtype == ReturningType::Old,
            retexpr: e,
        }));
    }
    e
}

/// `CopyAndAddInvertedQual`: `qual IS NOT TRUE` over `q`'s own target
/// list (NEW) and target (OLD), ANDed into its WHERE.
fn add_inverted_qual(cat: &CatalogSnapshot, q: &mut Query, qual: &Expr, rti: usize) {
    let mut qual = qual.clone();
    map_vars(&mut qual, 0, &mut |v, d| {
        (v.varno == OLD_VARNO && v.varlevelsup == d).then(|| {
            Expr::Var(Var {
                varno: rti,
                ..v.clone()
            })
        })
    });
    if matches!(q.command_type, CmdType::Insert | CmdType::Update) {
        let nomatch = (q.command_type == CmdType::Update).then_some(rti);
        let mut tl = generated_entries(cat, q, rti, NEW_VARNO, nomatch);
        tl.extend(q.target_list.iter().cloned());
        map_vars(
            &mut qual,
            0,
            &mut replace_vars_from_tlist(NEW_VARNO, &tl, nomatch),
        );
    }
    add_qual(
        q,
        Expr::BooleanTest(BooleanTest {
            arg: Box::new(qual),
            booltesttype: parser::ast::BoolTestType::IsNotTrue,
            location: Loc(-1),
        }),
    );
}

/// Map every range table index of `q`'s own level (Vars, the join tree,
/// the result relation, set operation leaves) through `f`; `f` gives
/// `None` to leave one alone.
fn map_rtindexes(q: &mut Query, f: &dyn Fn(usize) -> Option<usize>) {
    map_query_vars(q, 0, &mut |v, d| {
        if v.varlevelsup != d || v.varno >= SETOP_VARNO {
            return None;
        }
        // (the outer joins nulling it renumbered too)
        let nulling = NullingRels(
            v.varnullingrels
                .iter()
                .map(|&r| f(r).unwrap_or(r))
                .collect(),
        );
        let n = f(v.varno);
        (n.is_some() || nulling.0 != v.varnullingrels.0).then(|| {
            Expr::Var(Var {
                varno: n.unwrap_or(v.varno),
                varnullingrels: nulling,
                ..v.clone()
            })
        })
    });
    fn join(n: &mut JoinNode, f: &dyn Fn(usize) -> Option<usize>) {
        match n {
            JoinNode::Rel(r) => *r = f(*r).unwrap_or(*r),
            JoinNode::Join(j) => {
                j.rtindex = f(j.rtindex).unwrap_or(j.rtindex);
                join(&mut j.larg, f);
                join(&mut j.rarg, f);
            }
        }
    }
    for n in &mut q.jointree.fromlist {
        join(n, f);
    }
    if q.result_relation > 0 {
        q.result_relation = f(q.result_relation).unwrap_or(q.result_relation);
    }
    if let Some(oc) = &mut q.on_conflict
        && oc.excl_rel_index > 0
    {
        oc.excl_rel_index = f(oc.excl_rel_index).unwrap_or(oc.excl_rel_index);
    }
    for l in &mut q.lateral {
        *l = f(*l).unwrap_or(*l);
    }
    // (rowMarks: OffsetVarNodes / ChangeVarNodes adjust them too)
    for m in &mut q.row_marks {
        m.rti = f(m.rti).unwrap_or(m.rti);
    }
    for l in &mut q.locked {
        *l = f(*l).unwrap_or(*l);
    }
    fn setop(c: &mut SetOpChild, f: &dyn Fn(usize) -> Option<usize>) {
        match c {
            SetOpChild::Leaf(r) => *r = f(*r).unwrap_or(*r),
            SetOpChild::Op(o) => {
                setop(&mut o.larg, f);
                setop(&mut o.rarg, f);
            }
        }
    }
    if let Some(op) = &mut q.set_operations {
        setop(&mut op.larg, f);
        setop(&mut op.rarg, f);
    }
}

/// `rewriteRuleAction`: rule action `action` (qualification `qual`) for
/// query `q` whose target is `rti`: `q`'s range table, join tree, WHERE
/// and WITH merged in, OLD and NEW replaced by the target and `q`'s new
/// values, and the RETURNING list taken over.
fn rewrite_rule_action(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    q: &Query,
    action: &Query,
    qual: Option<&Expr>,
    rti: usize,
    returning: &mut bool,
) -> Result<Query> {
    let mut action = action.clone();
    // a utility action (NOTIFY) reads nothing of q: it runs as it is
    if action.utility.is_some() {
        return Ok(action);
    }
    let rt_length = q.rtable.len();
    let new_varno = NEW_VARNO + rt_length;
    let event = q.command_type;
    let is_sub = crate::rulecmds::insert_select_rti(&action).is_some();
    let old = OLD_VARNO + rt_length;
    let fix = |n: usize| -> usize {
        match n + rt_length {
            o if o == old => rti,
            o => o,
        }
    };
    let mut qual = qual.cloned();
    if let Some(e) = &mut qual {
        map_vars(e, 0, &mut |v, d| {
            (v.varlevelsup == d && v.varno < SETOP_VARNO).then(|| {
                Expr::Var(Var {
                    varno: fix(v.varno),
                    ..v.clone()
                })
            })
        });
    }
    {
        let sub = crate::rulecmds::sub_action_mut(&mut action);
        map_rtindexes(sub, &|n| Some(fix(n)));
        let tail = std::mem::take(&mut sub.rtable);
        sub.rtable = q.rtable.clone();
        sub.rtable.extend(tail);
        // q's join tree, without the target unless the qualifications
        // need it and the action doesn't join it already
        let keeporig = !jointree_uses(sub, rti)
            && (qual
                .as_ref()
                .is_some_and(|e| crate::rulecmds::expr_uses(e, rti))
                || (q.jointree.quals.as_ref()).is_some_and(|e| crate::rulecmds::expr_uses(e, rti)));
        let mut newjoin = q.jointree.fromlist.clone();
        if !keeporig
            && let Some(i) = newjoin
                .iter()
                .position(|n| matches!(n, JoinNode::Rel(r) if *r == rti))
        {
            newjoin.remove(i);
        }
        if !newjoin.is_empty() {
            if sub.set_operations.is_some() {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "conditional UNION/INTERSECT/EXCEPT statements are not implemented"
                ));
            }
            newjoin.append(&mut sub.jointree.fromlist);
            sub.jointree.fromlist = newjoin;
        }
        // VALUES reading OLD/NEW runs per row of the rest (LATERAL)
        let rtable = &sub.rtable;
        let lateral = |n: &JoinNode| {
            let JoinNode::Rel(r) = n else {
                return false;
            };
            match &rtable[r - 1].kind {
                RteKind::Values { lists, .. } => (lists.iter().flatten())
                    .any(|e| e.vars().iter().any(|v| v.varlevelsup == 0 && v.varno != *r)),
                RteKind::Subquery(sq) => {
                    let mut found = false;
                    walk_query(sq, 1, &mut |e, d| {
                        found |= matches!(e, Expr::Var(v) if v.varlevelsup == d);
                        !found
                    });
                    found
                }
                _ => false,
            }
        };
        let (late, mut from): (Vec<JoinNode>, Vec<JoinNode>) =
            std::mem::take(&mut sub.jointree.fromlist)
                .into_iter()
                .partition(|n| lateral(n));
        from.extend(late);
        sub.jointree.fromlist = from;
        if !q.cte_list.is_empty() {
            for c in &q.cte_list {
                if sub.cte_list.iter().any(|c2| c2.ctename == c.ctename) {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "WITH query name \"%s\" appears in both a rule action and the query being rewritten",
                        c.ctename.as_str()
                    ));
                }
            }
            sub.cte_list.extend(q.cte_list.iter().cloned());
            if is_sub
                && q.cte_list
                    .iter()
                    .any(|c| c.query.command_type != CmdType::Select)
            {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "INSERT ... SELECT rule actions are not supported for queries having data-modifying statements in WITH"
                ));
            }
        }
        if let Some(e) = qual {
            add_qual(sub, e);
        }
        if let Some(e) = q.jointree.quals.clone() {
            add_qual(sub, e);
        }
        if matches!(event, CmdType::Insert | CmdType::Update) {
            let nomatch = (event == CmdType::Update).then_some(rti);
            let mut tl = generated_entries(cat, q, rti, new_varno, nomatch);
            tl.extend(q.target_list.iter().cloned());
            let mut f = replace_vars_from_tlist(new_varno, &tl, nomatch);
            map_query_vars(sub, 0, &mut f);
        }
    }
    // the triggering query must have a RETURNING clause too
    if action
        .on_conflict
        .as_ref()
        .is_some_and(|oc| oc.action == crate::nodes::OnConflictKind::Select)
        && (action.returning_list.is_empty() || q.returning_list.is_empty())
    {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "ON CONFLICT DO SELECT requires a RETURNING clause"
        )
        .detail(
            "A rule action is INSERT ... ON CONFLICT DO SELECT, which requires a RETURNING clause.",
            vec![],
        ));
    }
    if q.returning_list.is_empty() {
        action.returning_list.clear();
    } else if !action.returning_list.is_empty() {
        if *returning {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot have RETURNING lists in multiple rules"
            ));
        }
        *returning = true;
        let mut ret = q.returning_list.clone();
        let rr = action.result_relation;
        let mut missing = None;
        for t in &mut ret {
            map_vars(&mut t.expr, 0, &mut |v, d| {
                if v.varno != q.result_relation || v.varlevelsup != d {
                    return None;
                }
                match action.returning_list.iter().find(|r| r.resno == v.varattno) {
                    Some(r) => Some(with_returning(level_copy(&r.expr, d), v, rr, d)),
                    None => {
                        missing.get_or_insert(v.varattno);
                        None
                    }
                }
            });
        }
        if let Some(a) = missing {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "could not find replacement targetlist entry for attno %d", a as i32
            ));
        }
        action.returning_list = ret;
        // the triggering query's names for OLD and NEW
        action.returning_old_alias = q.returning_old_alias.clone();
        action.returning_new_alias = q.returning_new_alias.clone();
    }
    complete_target_list(cat, sp, &mut action)?;
    Ok(action)
}

/// `rewriteTargetListIU` for a rule's action (stored as written): INSERT
/// gets defaults and attribute order, UPDATE and DELETE the whole row
/// and its ctid.
fn complete_target_list(cat: &CatalogSnapshot, sp: &SearchPath, q: &mut Query) -> Result<()> {
    let rr = q.result_relation;
    let Some(RteKind::Relation { relid, .. }) = q.rtable.get(rr.wrapping_sub(1)).map(|r| &r.kind)
    else {
        return Ok(());
    };
    let attrs = cat.columns(*relid);
    match q.command_type {
        CmdType::Insert => {
            let cx = Cx {
                cat,
                sp,
                sql: "",
                dt: crate::exec::typeio::default_dt_in(cat.encoding()),
                params: None,
                warnings: Default::default(),
                opened: Default::default(),
            };
            crate::analyze::complete_insert(&cx, q, attrs)?;
        }
        CmdType::Update => {
            crate::analyze::merge_matched(&mut q.target_list)?;
            let set = (q.target_list.iter())
                .filter(|t| !t.resjunk)
                .map(|t| (t.resno, t.expr.clone()))
                .collect();
            let junk = (q.target_list.iter())
                .filter(|t| t.resjunk)
                .map(|t| t.expr.clone())
                .collect();
            q.target_list = crate::analyze::whole_row_junk(rr, attrs, set, junk, &q.returning_list);
        }
        CmdType::Delete => {
            q.target_list = crate::analyze::whole_row(rr, attrs, Vec::new(), &q.returning_list)
        }
        _ => {}
    }
    Ok(())
}

/// `fireRIRrules`: expand the views `q` and the queries nested in it read.
/// `active`: the views being expanded (`activeRIRs`).
fn fire_rir_rules(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    q: &mut Query,
    active: &mut Vec<Oid>,
    rls: &mut Rls,
) -> Result<()> {
    errors::check_stack_depth()?;
    // Expand SEARCH and CYCLE (fireRIRrules does it first thing).
    for c in &mut q.cte_list {
        if c.search_clause.is_some() || c.cycle_clause.is_some() {
            *c = crate::searchcycle::rewrite_search_and_cycle(cat, c)?;
            c.search_clause = None;
            c.cycle_clause = None;
        }
    }
    // A view target left by the rewriter has INSTEAD OF triggers.
    let mut instead = false;
    if q.result_relation > 0
        && let RteKind::Relation {
            relkind: b'v',
            relid,
            ..
        } = q.rtable[q.result_relation - 1].kind
        && query_has_instead_trigger(cat, relid, q)
    {
        instead_target(cat, q);
        instead = true;
    }
    for i in 0..q.rtable.len() {
        if instead && i + 1 == q.result_relation {
            continue;
        }
        match &mut q.rtable[i].kind {
            RteKind::Subquery(sq) => fire_rir_rules(cat, sp, sq, active, rls)?,
            RteKind::Relation {
                relid,
                relkind: b'v',
                ..
            } => {
                let relid = *relid;
                // a rule action's OLD/NEW that nothing reads any more
                if i + 1 != q.result_relation
                    && i + 1 != q.merge_target()
                    && !crate::rulecmds::rte_used(q, i + 1)
                {
                    continue;
                }
                if active.contains(&relid) {
                    return Err(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "infinite recursion detected in rules for relation \"%s\"",
                        cat.rel(relid).map_or("", |r| &r.relname)
                    ));
                }
                check_view_restricted(
                    rls.env.is_some_and(|e| e.restrict_view),
                    relid,
                    cat.rel(relid).map_or("", |r| &r.relname),
                )?;
                let mut view = view_query(cat, sp, relid)?;
                let mark = (q.row_marks.iter())
                    .find(|m| m.rti == i + 1)
                    .map(|m| (m.strength, m.wait));
                if q.locked.contains(&(i + 1)) || mark.is_some() {
                    let mark = mark.or(q
                        .pushed_lock
                        .map(|st| (st, parser::ast::LockWaitPolicy::Block)));
                    if let Some((st, wait)) = mark {
                        // planner.c preprocess_rowmarks: CheckSelectLocking
                        crate::analyze::lock_subquery(&view, st, true)?;
                        view.pushed_lock = Some(st);
                        // ApplyRetrieveRule's markQueryForLocking: the
                        // view's relations get (pushed-down) row marks
                        crate::analyze::push_row_marks(&mut view, st, wait);
                    }
                    mark_for_locking(&mut view);
                }
                active.push(relid);
                // the view's relations are checked as its owner
                // (setRuleCheckAsUser when the relcache loads the rule)
                let outer = rls.check_as;
                rls.check_as = view_check_as(cat, relid);
                let r = fire_rir_rules(cat, sp, &mut view, active, rls);
                rls.check_as = outer;
                active.pop();
                r?;
                q.rtable[i].kind = RteKind::Subquery(Box::new(view));
                q.rtable[i].security_barrier = security_view(cat, relid);
            }
            _ => {}
        }
    }
    for c in &mut q.cte_list {
        fire_rir_rules(cat, sp, &mut c.query, active, rls)?;
    }
    // fireRIRonSubLink
    let mut res = Ok(());
    for e in q.exprs_mut() {
        sublinks_mut(e, &mut |s| {
            if res.is_ok() {
                res = fire_rir_rules(cat, sp, s, active, rls);
            }
        });
    }
    res?;
    crate::rowsecurity::apply(cat, sp, q, active, rls, &mut |s, active, rls| {
        fire_rir_rules(cat, sp, s, active, rls)
    })
}

/// `markQueryForLocking`: SELECT ... FOR UPDATE/SHARE of a view locks the
/// relations of its query (which then need `ACL_SELECT_FOR_UPDATE`).
fn mark_for_locking(q: &mut Query) {
    fn walk(q: &mut Query, n: &JoinNode) {
        let pushed = q.pushed_lock;
        match n {
            JoinNode::Rel(r) => match &mut q.rtable[r - 1].kind {
                RteKind::Relation { .. } => {
                    if !q.locked.contains(r) {
                        q.locked.push(*r);
                    }
                    if let Some(p) = q.rtable[r - 1].perm.as_mut().map(std::sync::Arc::make_mut) {
                        p.required |= catalog::ACL_UPDATE;
                    }
                }
                RteKind::Subquery(sq) => {
                    sq.pushed_lock = pushed;
                    mark_for_locking(sq)
                }
                _ => {}
            },
            JoinNode::Join(j) => {
                walk(q, &j.larg);
                walk(q, &j.rarg);
            }
        }
    }
    for n in q.jointree.fromlist.clone() {
        walk(q, &n);
    }
}

/// The `checkAsUser` of the relations a view reads: its owner, unless it
/// is `security_invoker` (0: the current user).
pub(crate) fn view_check_as(cat: &CatalogSnapshot, view: Oid) -> Oid {
    let Some(r) = cat.rel(view) else { return 0 };
    let invoker = (r.reloptions.as_ref())
        .is_some_and(|o| o.iter().any(|x| reloption_true(x, "security_invoker")));
    if invoker { 0 } else { r.relowner }
}

/// A stored expression over relation `relid` (range table index 1, a
/// policy's) made ready like a stored query ([`view_query`]): whole-row
/// Vars expanded, sublinks completed.
pub(crate) fn complete_rel_expr(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    relid: Oid,
    e: &mut Expr,
) -> Result<()> {
    let mut q = crate::analyze::empty_query(CmdType::Select);
    let Some(rel) = cat.rel(relid) else {
        return Ok(());
    };
    q.rtable.push(RangeTblEntry::new(
        RteKind::Relation {
            relid,
            relkind: rel.relkind,
            inh: false,
        },
        None,
        Alias {
            aliasname: rel.relname.clone(),
            colnames: Default::default(),
        },
    ));
    let mut stack = vec![row_templates(cat, &q)];
    expand_expr(cat, e, &mut stack, false);
    let cx = Cx {
        cat,
        sp,
        sql: "",
        dt: crate::exec::typeio::default_dt_in(cat.encoding()),
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut res = Ok(());
    complete_expr(&cx, e, &mut res);
    res
}

/// Call `f` on the subquery of each SubLink in `e` (not below them).
pub(crate) fn sublinks_mut(e: &mut Expr, f: &mut dyn FnMut(&mut Query)) {
    if let Expr::SubLink(s) = e {
        f(&mut s.subselect);
    }
    for c in e.children_mut() {
        sublinks_mut(c, f);
    }
}

/// rewriteHandler.c: "Check if the expansion of non-system views are restricted".
fn check_view_restricted(restrict: bool, relid: Oid, name: &str) -> Result<()> {
    if restrict && relid >= storage::xact::FIRST_NORMAL_OBJECT_ID {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "access to non-system view \"%s\" is restricted", name
        ));
    }
    Ok(())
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
    expand_whole_row_vars(cat, &mut q, &mut Vec::new(), true);
    complete(cat, sp, &mut q)?;
    crate::aclchk::mark_stored(cat, &mut q, view_check_as(cat, relid));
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
        dt: crate::exec::typeio::default_dt_in(cat.encoding()),
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    complete_query(&cx, q)
}

fn complete_query(cx: &Cx, q: &mut Query) -> Result<()> {
    errors::check_stack_depth()?;
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            complete_query(cx, sq)?;
        }
    }
    for c in &mut q.cte_list {
        complete_query(cx, &mut c.query)?;
    }
    let mut res = Ok(());
    q.for_each_expr_mut(|e| {
        complete_expr(cx, e, &mut res);
    });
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
        if s.sub_link_type == SubLinkType::Array && cx.array_type(s.typ) != 0 {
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
/// `view_has_instead_trigger` for `q`: for MERGE, a trigger for every
/// data-modifying action (true if there are none).
fn query_has_instead_trigger(cat: &CatalogSnapshot, view: Oid, q: &Query) -> bool {
    use parser::ast::CmdType as C;
    if q.command_type != CmdType::Merge {
        return view_has_instead_trigger(cat, view, q.command_type);
    }
    q.merge_action_list.iter().all(|a| match a.command {
        C::Insert => view_has_instead_trigger(cat, view, CmdType::Insert),
        C::Update => view_has_instead_trigger(cat, view, CmdType::Update),
        C::Delete => view_has_instead_trigger(cat, view, CmdType::Delete),
        _ => true,
    })
}

fn view_has_instead_trigger(cat: &CatalogSnapshot, view: Oid, cmd: CmdType) -> bool {
    use parser::ast::{TRIGGER_TYPE_INSTEAD as I, TRIGGER_TYPE_ROW as R};
    let ev = crate::trigger::event_of(cmd);
    (cat.triggers(view).iter()).any(|t| t.tgtype & (R | I | ev) == R | I | ev)
}

/// The result relation stays a view with INSTEAD OF triggers
/// (`ApplyRetrieveRule` for it): UPDATE and DELETE read the view through a
/// new range table entry; the target list keeps UPDATE's SET columns and
/// the old row, the view's whole row (`wholerow`), replaces the ctid
/// (preptlist.c preprocess_targetlist; ExecGetUpdateNewTuple puts the SET
/// values over the old row).
fn instead_target(cat: &CatalogSnapshot, q: &mut Query) {
    if q.command_type == CmdType::Insert {
        return;
    }
    let rti = q.result_relation;
    if q.command_type == CmdType::Merge {
        // ExecMerge reads the expanded view (merge_target_relation) and
        // writes through an unexpanded copy; RETURNING reads the new rows.
        let rte = q.rtable[rti - 1].clone();
        q.rtable.push(rte);
        let new = q.rtable.len();
        q.merge_target_relation = rti;
        q.result_relation = new;
        let to_new = |e: &mut Expr| {
            map_vars(e, 0, &mut |v, d| {
                (v.varno == rti && v.varlevelsup == d).then(|| {
                    Expr::Var(Var {
                        varno: new,
                        ..v.clone()
                    })
                })
            })
        };
        (q.returning_list.iter_mut().map(|t| &mut t.expr)).for_each(to_new);
        // check options of the views above are over the written row
        (q.with_check_options
            .iter_mut()
            .filter_map(|w| w.qual.as_mut()))
        .for_each(to_new);
        return;
    }
    let RteKind::Relation { relid: view, .. } = q.rtable[rti - 1].kind else {
        unreachable!()
    };
    // the copy is the target; the original entry is expanded and read
    let rte = q.rtable[rti - 1].clone();
    q.rtable.push(rte);
    let new = q.rtable.len();
    q.result_relation = new;
    // RETURNING (and the check options of views above) read the row the
    // trigger returned, as the view's.
    let to_new = |e: &mut Expr| {
        map_vars(e, 0, &mut |v, d| {
            (v.varno == rti && v.varlevelsup == d).then(|| {
                Expr::Var(Var {
                    varno: new,
                    ..v.clone()
                })
            })
        })
    };
    (q.returning_list.iter_mut().map(|t| &mut t.expr)).for_each(to_new);
    (q.with_check_options
        .iter_mut()
        .filter_map(|w| w.qual.as_mut()))
    .for_each(to_new);
    // (the columns whole_row_junk filled in as copies have no location)
    let plain = |t: &TargetEntry| {
        matches!(&t.expr, Expr::Var(v) if v.varno == rti && v.varlevelsup == 0
            && v.varattno == t.resno && v.location.0 < 0)
    };
    let delete = q.command_type == CmdType::Delete;
    q.target_list.retain(|t| t.resjunk || !(delete || plain(t)));
    let row = Expr::Row(RowExpr {
        args: (cat.columns(view).iter())
            .map(|a| crate::analyze::var(rti, a.attnum, a.atttypid, a.atttypmod, a.attcollation))
            .collect(),
        row_typeid: cat.rel(view).map_or(0, |r| r.reltype),
        row_format: parser::ast::CoercionForm::ImplicitCast,
        colnames: Vec::new(),
        wholerow: Syn(rti, 0, 0),
        location: Loc(-1),
    });
    let ctid = (q.target_list.iter())
        .position(|t| t.resjunk && t.resname.as_deref() == Some("ctid"))
        .expect("the row identity");
    q.target_list[ctid].expr = row;
    q.target_list[ctid].resname = Some("wholerow".into());
}

/// Is reloption item `item` (`name=value`) boolean option `name`, set?
pub(crate) fn reloption_true(item: &str, name: &str) -> bool {
    item.split_once('=')
        .is_some_and(|(n, v)| n == name && crate::utility::guc_bool(v) == Some(true))
}

/// `RelationIsSecurityView`.
fn security_view(cat: &CatalogSnapshot, relid: Oid) -> bool {
    (cat.rel(relid).and_then(|r| r.reloptions.as_ref()))
        .is_some_and(|o| o.iter().any(|x| reloption_true(x, "security_barrier")))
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

/// [`not_updatable`] for `q`; MERGE names the first action without an
/// INSTEAD OF trigger (`error_view_not_updatable`).
fn not_updatable_q(cat: &CatalogSnapshot, relid: Oid, q: &Query, why: &str) -> errors::PgError {
    use parser::ast::CmdType as C;
    if q.command_type != CmdType::Merge {
        return not_updatable(cat, relid, q.command_type, why);
    }
    let name = cat.rel(relid).map_or("", |r| &r.relname);
    for a in &q.merge_action_list {
        let (cmd, e) = match a.command {
            C::Insert => (
                CmdType::Insert,
                error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "cannot insert into view \"%s\"", name
                )
                .hint(
                    "To enable inserting into the view using MERGE, provide an INSTEAD OF INSERT trigger.",
                    vec![],
                ),
            ),
            C::Update => (
                CmdType::Update,
                error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "cannot update view \"%s\"", name
                )
                .hint(
                    "To enable updating the view using MERGE, provide an INSTEAD OF UPDATE trigger.",
                    vec![],
                ),
            ),
            C::Delete => (
                CmdType::Delete,
                error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "cannot delete from view \"%s\"", name
                )
                .hint(
                    "To enable deleting from the view using MERGE, provide an INSTEAD OF DELETE trigger.",
                    vec![],
                ),
            ),
            _ => continue,
        };
        if !view_has_instead_trigger(cat, relid, cmd) {
            return e.detail("%s", vec![errors::Arg::from(why)]);
        }
    }
    // only DO NOTHING actions get here via a conditional-rule refusal
    not_updatable(cat, relid, CmdType::Delete, why)
}

/// `rewriteTargetView`: an INSERT/UPDATE/DELETE whose target `rti` is an
/// automatically updatable view now targets the view's base relation
/// (appended to the range table); the view's columns become the
/// expressions it computes them with, and UPDATE/DELETE get its WHERE.
fn rewrite_target_view(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    q: &mut Query,
    rti: usize,
    restrict_view: bool,
) -> Result<()> {
    let RteKind::Relation { relid: view, .. } = q.rtable[rti - 1].kind else {
        unreachable!("view target is a relation")
    };
    let vname = cat.rel(view).map_or("", |r| &r.relname).to_string();
    check_view_restricted(restrict_view, view, &vname)?;
    let vq = view_query(cat, sp, view)?;
    use parser::ast::CmdType as C;
    let merge = q.command_type == CmdType::Merge;
    let merge_iu = merge
        && q.merge_action_list
            .iter()
            .any(|a| matches!(a.command, C::Insert | C::Update));
    if let Some(why) = crate::view::not_auto_updatable(&vq, merge_iu) {
        return Err(not_updatable_q(cat, view, q, why));
    }
    let [JoinNode::Rel(b)] = vq.jointree.fromlist[..] else {
        unreachable!("checked by not_auto_updatable")
    };
    q.rtable.push(vq.rtable[b - 1].clone());
    let new = q.rtable.len();
    let RteKind::Relation {
        relid: base, inh, ..
    } = &mut q.rtable[new - 1].kind
    else {
        unreachable!()
    };
    // rewriteHandler.c rewriteTargetView: INSERTs never inherit.
    if q.command_type == CmdType::Insert {
        *inh = false;
    }
    let base = *base;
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
    // The base relation needs what the view entry needs, checked as the
    // view's owner (unless security_invoker), for the base columns under
    // the view columns written; it keeps the SELECT columns the view
    // reads. The view's own entry stays checked as before.
    if let Some(vp) = q.rtable[rti - 1].perm.as_deref().cloned()
        && let Some(p) = q.rtable[new - 1]
            .perm
            .as_mut()
            .map(std::sync::Arc::make_mut)
    {
        // adjust_view_column_set
        let map = |cols: &crate::aclchk::Cols| {
            let mut out = crate::aclchk::Cols::default();
            for c in cols.iter() {
                if c == 0 {
                    out.extend((1..=vcols.len() as i16).filter_map(|a| base_col(a).ok()));
                } else if let Ok(a) = base_col(c) {
                    out.insert(a);
                }
            }
            out
        };
        p.check_as = view_check_as(cat, view);
        p.required = vp.required;
        p.inserted = map(&vp.inserted);
        p.updated = map(&vp.updated);
    }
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
        CmdType::Merge => (q.merge_action_list.iter())
            .filter(|a| matches!(a.command, C::Insert | C::Update))
            .flat_map(|a| a.target_list.iter().map(|t| (t.resno, t.expr.clone())))
            .collect(),
        _ => Vec::new(),
    };
    // `SET col = col` leaves no target entry to tell it from an unchanged
    // column, but the view's updatedCols has it.
    let updated_cols: Vec<i16> = match (q.command_type, q.rtable[rti - 1].perm.as_deref()) {
        (CmdType::Update, Some(vp)) => vp.updated.iter().filter(|&a| a > 0).collect(),
        _ => Vec::new(),
    };
    let conflict_set: Vec<i16> = (q.on_conflict.iter())
        .filter(|oc| oc.action == OnConflictKind::Update)
        .flat_map(|oc| oc.set.iter().map(|s| s.0))
        .collect();
    for attno in assigned
        .iter()
        .map(|a| a.0)
        .chain(updated_cols.iter().copied())
        .chain(conflict_set.iter().copied())
    {
        let attno = &attno;
        if let Err(why) = base_col(*attno) {
            let col = vcols[*attno as usize - 1].resname.as_deref().unwrap_or("");
            return Err(if q.command_type == CmdType::Insert {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot insert into column \"%s\" of view \"%s\"", col, &vname
                )
            } else if merge {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot merge into column \"%s\" of view \"%s\"", col, &vname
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
    // mixing auto-update and trigger-update actions isn't supported
    if merge
        && q.merge_action_list.iter().any(|a| {
            let c = match a.command {
                C::Insert => CmdType::Insert,
                C::Update => CmdType::Update,
                C::Delete => CmdType::Delete,
                _ => return false,
            };
            view_has_instead_trigger(cat, view, c)
        })
    {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot merge into view \"%s\"", &vname
        )
        .detail(
            "MERGE is not supported for views with INSTEAD OF triggers for some actions but not all.",
            vec![],
        )
        .hint(
            "To enable merging into the view, either provide a full set of INSTEAD OF triggers or drop the existing INSTEAD OF triggers.",
            vec![],
        ));
    }
    // The view entry's barrier quals (from views above it) now apply to
    // the base relation.
    q.rtable[new - 1].security_quals = std::mem::take(&mut q.rtable[rti - 1].security_quals);
    // ReplaceVarsFromTargetList over the whole query.
    let mut subst = |v: &Var, d: u32| -> Option<Expr> {
        if v.varno != rti || v.varlevelsup != d {
            return None;
        }
        Some(match exprs.get((v.varattno as usize).wrapping_sub(1)) {
            Some(e) if v.varattno > 0 => with_returning(level_copy(e, d), v, new, d),
            _ => Expr::Var(Var {
                varno: new,
                ..v.clone()
            }),
        })
    };
    map_query_vars(q, 0, &mut subst);
    // INSERT ... ON CONFLICT: EXCLUDED becomes the base relation's, its
    // columns the view's expressions over it.
    if let Some(excl) = q.on_conflict.as_ref().map(|oc| oc.excl_rel_index)
        && excl > 0
    {
        let base_kind = q.rtable[new - 1].kind.clone();
        q.rtable[excl - 1].kind = base_kind;
        q.rtable[excl - 1].eref.colnames = q.rtable[new - 1].eref.colnames.clone();
        if let RteKind::Relation { inh, .. } = &mut q.rtable[excl - 1].kind {
            *inh = false;
        }
        let mut subst_excl = |v: &Var, d: u32| -> Option<Expr> {
            if v.varno != excl || v.varlevelsup != d {
                return None;
            }
            Some(match exprs.get((v.varattno as usize).wrapping_sub(1)) {
                Some(e) if v.varattno > 0 => {
                    let mut e = e.clone();
                    map_vars(&mut e, 0, &mut |x, dd| {
                        (x.varno == new && x.varlevelsup == dd).then(|| {
                            Expr::Var(Var {
                                varno: excl,
                                ..x.clone()
                            })
                        })
                    });
                    level_copy(&e, d)
                }
                _ => Expr::Var(Var {
                    varno: excl,
                    ..v.clone()
                }),
            })
        };
        map_query_vars(q, 0, &mut subst_excl);
    }
    if let Some(oc) = &mut q.on_conflict {
        for s in &mut oc.set {
            s.0 = base_col(s.0).unwrap_or(s.0);
        }
    }
    let assigned: Vec<(i16, Expr)> = (assigned.into_iter())
        .map(|(a, mut e)| {
            map_vars(&mut e, 0, &mut subst);
            (base_col(a).unwrap_or(a), e)
        })
        .collect();
    // process_matched_tle: two view columns over one base column
    for (i, (a, _)) in assigned.iter().enumerate() {
        if !merge && assigned[..i].iter().any(|(b, _)| b == a) {
            let name = cat.attribute(base, *a).map_or("", |a| a.attname.as_str());
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "multiple assignments to same column \"%s\"", name
            ));
        }
    }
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
        // A security barrier view's quals go in front of existing barrier
        // quals (from an outer level of security barrier view), so they
        // run first; a plain view's go after the WHERE (AddQual).
        if security_view(cat, view) {
            q.rtable[new - 1].security_quals.insert(0, vqual);
        } else if merge {
            // the target's own restriction: rows outside the view don't
            // exist for the MERGE join (transform_MERGE_to_join)
            q.rtable[new - 1].security_quals.push(vqual);
        } else {
            q.jointree.quals = Some(match q.jointree.quals.take() {
                None => vqual,
                Some(w) => Expr::Bool(BoolExpr {
                    boolop: parser::ast::BoolExprType::And,
                    args: vec![w, vqual],
                    location: Loc(-1),
                }),
            });
        }
    }
    // The target list over the base relation (rewriteTargetListIU).
    let attrs = cat.columns(base);
    let cx = Cx {
        cat,
        sp,
        sql: "",
        dt: crate::exec::typeio::default_dt_in(cat.encoding()),
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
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
    if merge {
        for a in &mut q.merge_action_list {
            if matches!(a.command, C::Insert | C::Update) {
                let given: Vec<(i16, Expr)> = (a.target_list.drain(..))
                    .map(|t| (base_col(t.resno).unwrap_or(t.resno), t.expr))
                    .collect();
                for (i, (c, _)) in given.iter().enumerate() {
                    if given[..i].iter().any(|(b, _)| b == c) {
                        let name = cat.attribute(base, *c).map_or("", |a| a.attname.as_str());
                        return Err(error!(
                            sqlstate::SYNTAX_ERROR,
                            "multiple assignments to same column \"%s\"", name
                        ));
                    }
                }
                let insert = a.command == C::Insert;
                for at in attrs {
                    let mut e = given.iter().find(|g| g.0 == at.attnum).map(|g| g.1.clone());
                    if matches!(&e, Some(Expr::NextValue(n)) if n.seqid == 0) {
                        e = Some(if at.attgenerated != 0 {
                            Expr::NextValue(NextValueExpr {
                                seqid: 0,
                                type_id: at.atttypid,
                            })
                        } else {
                            cx.column_default_or_domain_null(at)?
                                .unwrap_or_else(|| crate::analyze::null_const(at.atttypid))
                        });
                    }
                    let e = match e {
                        Some(e) => Some(crate::analyze::identity_assigned(
                            cat,
                            at,
                            insert,
                            a.override_,
                            e,
                        )?),
                        None if insert && !at.attisdropped => {
                            cx.column_default_or_domain_null(at)?
                        }
                        None => None,
                    };
                    if let Some(e) = e {
                        a.target_list.push(entry(at, e));
                    }
                }
            }
        }
    }
    let mut tl = Vec::new();
    for a in attrs.iter().filter(|_| !merge) {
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
    if !matches!(q.command_type, CmdType::Insert | CmdType::Merge) {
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
        // then RETURNING's columns of the other relations (whole_row_junk)
        for v in crate::analyze::returning_extras(new, q.returning_list.iter().map(|t| &t.expr)) {
            let n = tl.len() as i16 + 1;
            tl.push(TargetEntry {
                expr: Expr::Var(v),
                resno: n,
                resname: None,
                ressortgroupref: 0,
                resorigtbl: 0,
                resorigcol: 0,
                resjunk: true,
            });
        }
        // (a foreign base table's old row, as the analyzer reads it)
        crate::analyze::foreign_wholerow(cat, base, new, q.command_type, &mut tl);
    }
    q.target_list = tl;
    q.result_relation = new;
    q.result_check_as = view_check_as(cat, view);
    // WITH CHECK OPTION (this view's, or a CASCADED one of a view above),
    // checked innermost first. INSERT ... ON CONFLICT DO SELECT/UPDATE also
    // gets the view's quals as a check on the existing row, view option or
    // not (rewriteTargetView: WCO_VIEW_CONFLICT_CHECK, prepended first so a
    // real check option stays at the head).
    if matches!(q.command_type, CmdType::Insert | CmdType::Update) || merge_iu {
        let opt = |o: &str| {
            cat.rel(view)
                .and_then(|r| r.reloptions.as_ref())
                .is_some_and(|ro| ro.iter().any(|x| x.eq_ignore_ascii_case(o)))
        };
        let mut cascaded = opt("check_option=cascaded");
        let mut has_wco = cascaded || opt("check_option=local");
        if q.with_check_options.first().is_some_and(|w| w.cascaded) {
            has_wco = true;
            cascaded = true;
        }
        let do_conflict_check = q
            .on_conflict
            .as_ref()
            .is_some_and(|oc| matches!(oc.action, OnConflictKind::Update | OnConflictKind::Select));
        let vqual = vq.jointree.quals.as_ref().map(to_new);
        if (has_wco || do_conflict_check) && (cascaded || vqual.is_some()) {
            if do_conflict_check && vqual.is_some() {
                q.with_check_options.insert(
                    0,
                    WithCheckOption {
                        kind: WcoKind::ViewConflictCheck,
                        relname: vname.clone(),
                        polname: None,
                        qual: vqual.clone(),
                        cascaded: false,
                    },
                );
            }
            if has_wco {
                q.with_check_options.insert(
                    0,
                    WithCheckOption {
                        kind: WcoKind::ViewCheck,
                        relname: vname.clone(),
                        polname: None,
                        qual: vqual,
                        cascaded,
                    },
                );
            }
        }
    }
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
    triggers: bool,
) -> Result<i32> {
    const ALL_EVENTS: i32 = (1 << 2) | (1 << 3) | (1 << 4);
    let Some(rel) = cat.rel(reloid) else {
        return Ok(0);
    };
    if outer.contains(&reloid) {
        return Ok(0);
    }
    if matches!(rel.relkind, b'r' | b'p') {
        return Ok(ALL_EVENTS);
    }
    // unconditional DO INSTEAD rules (ev_type is the CmdType number)
    let mut rules = 0;
    for r in cat.rules(reloid) {
        if r.is_instead && &*r.ev_qual == "<>" {
            rules |= (1 << (r.ev_type - b'0')) & ALL_EVENTS;
        }
    }
    if rules == ALL_EVENTS {
        return Ok(rules);
    }
    if triggers {
        use crate::trigger::{DELETE, INSERT, UPDATE};
        for (ev, bit) in [(INSERT, 1 << 3), (UPDATE, 1 << 2), (DELETE, 1 << 4)] {
            let ty = parser::ast::TRIGGER_TYPE_ROW | parser::ast::TRIGGER_TYPE_INSTEAD | ev;
            if cat.triggers(reloid).iter().any(|t| t.tgtype & ty == ty) {
                rules |= bit;
            }
        }
        if rules == ALL_EVENTS {
            return Ok(rules);
        }
    }
    if rel.relkind != b'v' {
        return Ok(rules);
    }
    let vq = view_query(cat, sp, reloid)?;
    if crate::view::not_auto_updatable(&vq, false).is_some() {
        return Ok(rules);
    }
    let [JoinNode::Rel(b)] = vq.jointree.fromlist[..] else {
        return Ok(rules);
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
        let r = relation_is_updatable(cat, sp, relid, outer, Some(&base_cols), triggers);
        outer.pop();
        events &= r?;
    }
    Ok(events | rules)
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
            varnullingrels: Default::default(),
            varlevelsup: 0,
            varreturningtype: Default::default(),
            varsyn: Default::default(),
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
/// the row templates of the enclosing query levels, outermost first;
/// `mark` records the whole-row Var in the row (`RowExpr::wholerow`).
fn expand_whole_row_vars(
    cat: &CatalogSnapshot,
    q: &mut Query,
    stack: &mut Vec<RowTemplates>,
    mark: bool,
) {
    stack.push(row_templates(cat, q));
    q.for_each_expr_mut(|e| {
        expand_expr(cat, e, stack, mark);
    });
    for rte in &mut q.rtable {
        match &mut rte.kind {
            RteKind::Subquery(sq) => expand_whole_row_vars(cat, sq, stack, mark),
            // a table's column names of the day (columns added, renamed
            // since the tree was stored), as EXPLAIN shows them (ruleutils.c
            // set_relation_column_names reads the relation, not eref)
            RteKind::Relation { relid, .. } => {
                let aliases = rte.alias.as_ref().map_or(&[][..], |a| &a.colnames[..]);
                let mut next = aliases.iter();
                rte.eref.colnames = (cat.columns(*relid).iter())
                    .map(|a| match a.attisdropped {
                        true => String::new(),
                        false => next.next().unwrap_or(&a.attname).clone(),
                    })
                    .collect::<Vec<_>>()
                    .into();
            }
            _ => {}
        }
    }
    for c in &mut q.cte_list {
        expand_whole_row_vars(cat, &mut c.query, stack, mark);
    }
    stack.pop();
}

fn expand_expr(cat: &CatalogSnapshot, e: &mut Expr, stack: &mut Vec<RowTemplates>, mark: bool) {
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
            // marked for the planner (plan::wholerow) in a view; a rule
            // action's or policy's Vars get renumbered without it
            wholerow: if mark {
                Syn(v.varno, 0, v.varlevelsup)
            } else {
                Syn::default()
            },
            location: Loc(-1),
        });
        return;
    }
    if let Expr::SubLink(s) = e {
        expand_whole_row_vars(cat, &mut s.subselect, stack, mark);
    }
    for c in e.children_mut() {
        expand_expr(cat, c, stack, mark);
    }
}
