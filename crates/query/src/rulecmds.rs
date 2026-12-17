//! Rules (src/backend/rewrite/rewriteDefine.c, parse_utilcmd.c
//! `transformRuleStmt`): CREATE [OR REPLACE] RULE (`DefineRule`,
//! `DefineQueryRewrite`, `InsertRule`), DROP RULE, ALTER RULE ... RENAME
//! (`RenameRewriteRule`) and ALTER TABLE ENABLE/DISABLE RULE
//! (`EnableDisableRule`). Firing them is the rewriter's
//! ([`crate::rewrite`]).

use crate::QueryCtx;
use crate::analyze::{Cx, NsItem, ParseState};
use crate::nodes::*;
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, NewRule};
use errors::{PgError, Result, error, sqlstate};
use parser::ast::{self, DropBehavior, Node, ObjectType, Stmt};
use storage::Oid;

const PG_REWRITE: Oid = 2618;
/// `PRS2_OLD_VARNO`, `PRS2_NEW_VARNO`.
pub(crate) const OLD_VARNO: usize = 1;
pub(crate) const NEW_VARNO: usize = 2;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Rule(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::Rule,
        Stmt::Rename(r) => r.rename_type == ObjectType::Rule,
        _ => false,
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let tag = match stmt {
        Stmt::Rule(_) => "CREATE RULE",
        Stmt::Drop(_) => "DROP RULE",
        _ => "ALTER RULE",
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", tag
        ));
    }
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut notices = Vec::new();
    let catalog = match stmt {
        Stmt::Rule(s) => Some(define_rule(&cx, ctx, s)?),
        Stmt::Drop(d) => drop_rules(&cx, ctx, d, &mut notices)?,
        Stmt::Rename(r) => Some(rename_rule(&cx, ctx, r)?),
        _ => unreachable!(),
    };
    ctx.xact.command_counter_increment()?;
    Ok(UtilityResult {
        tag: tag.into(),
        catalog,
        notices,
        rows: None,
    })
}

/// OLD or NEW of a rule on `relid` (`addRangeTableEntryForRelation` with
/// that alias, not inherited): the entry and its namespace item.
pub(crate) fn placeholder(
    cat: &CatalogSnapshot,
    relid: Oid,
    rti: usize,
) -> (RangeTblEntry, NsItem) {
    let name = if rti == OLD_VARNO { "old" } else { "new" };
    let rel = cat.rel(relid).unwrap();
    let attrs = cat.columns(relid);
    let colnames: Vec<String> = attrs
        .iter()
        .map(|a| {
            if a.attisdropped {
                String::new()
            } else {
                a.attname.clone()
            }
        })
        .collect();
    let columns = attrs
        .iter()
        .map(|a| {
            (!a.attisdropped).then(|| {
                crate::analyze::var(rti, a.attnum, a.atttypid, a.atttypmod, a.attcollation)
            })
        })
        .collect::<Vec<_>>()
        .into();
    let eref = Alias {
        aliasname: name.into(),
        colnames: colnames.into(),
    };
    let rte = RangeTblEntry {
        kind: RteKind::Relation {
            relid,
            relkind: rel.relkind,
            inh: false,
        },
        alias: Some(Alias {
            aliasname: name.into(),
            colnames: Default::default(),
        }),
        eref: eref.clone(),
        security_barrier: false,
        security_quals: Vec::new(),
        perm: None,
        tablesample: None,
    };
    let ns = NsItem {
        rtindex: rti,
        names: eref.into(),
        columns,
        rel_visible: true,
        cols_visible: true,
        lateral_only: false,
        lateral_ok: true,
        returning: Default::default(),
        dontexpand: 0,
    };
    (rte, ns)
}

/// `rangeTableEntry_used` at the top level of `q`.
pub(crate) fn rte_used(q: &Query, rti: usize) -> bool {
    fn in_join(n: &JoinNode, rti: usize) -> bool {
        match n {
            JoinNode::Rel(r) => *r == rti,
            JoinNode::Join(j) => j.rtindex == rti || in_join(&j.larg, rti) || in_join(&j.rarg, rti),
        }
    }
    if q.jointree.fromlist.iter().any(|n| in_join(n, rti)) {
        return true;
    }
    let mut used = false;
    walk_query(q, 0, &mut |e, d| {
        used |= matches!(e, Expr::Var(v) if v.varno == rti && v.varlevelsup == d);
        !used
    });
    used
}

/// [`rte_used`] in an expression.
pub(crate) fn expr_uses(e: &Expr, rti: usize) -> bool {
    let mut used = false;
    walk_expr(e, 0, &mut |e, d| {
        used |= matches!(e, Expr::Var(v) if v.varno == rti && v.varlevelsup == d);
        !used
    });
    used
}

/// `getInsertSelectQuery`: the query holding a rule action's OLD and NEW
/// (the SELECT of INSERT ... SELECT), as a path: `None` for `q` itself,
/// else the range table index of the `*SELECT*` entry.
pub(crate) fn insert_select_rti(q: &Query) -> Option<usize> {
    if q.command_type != CmdType::Insert || crate::nodes::out::rule_placeholder(q, 1) {
        return None;
    }
    match q.jointree.fromlist[..] {
        [JoinNode::Rel(r)]
            if matches!(&q.rtable[r - 1].kind, RteKind::Subquery(sq)
            if crate::nodes::out::rule_placeholder(sq, 1)) =>
        {
            Some(r)
        }
        _ => None,
    }
}

pub(crate) fn sub_action(q: &Query) -> &Query {
    match insert_select_rti(q) {
        Some(r) => match &q.rtable[r - 1].kind {
            RteKind::Subquery(sq) => sq,
            _ => unreachable!(),
        },
        None => q,
    }
}

pub(crate) fn sub_action_mut(q: &mut Query) -> &mut Query {
    match insert_select_rti(q) {
        Some(r) => match &mut q.rtable[r - 1].kind {
            RteKind::Subquery(sq) => sq,
            _ => unreachable!(),
        },
        None => q,
    }
}

fn ev_type(e: ast::CmdType) -> u8 {
    match e {
        ast::CmdType::Select => b'1',
        ast::CmdType::Update => b'2',
        ast::CmdType::Insert => b'3',
        _ => b'4',
    }
}

/// `DefineRule`: `transformRuleStmt`, then `DefineQueryRewrite`.
fn define_rule(cx: &Cx, ctx: &QueryCtx, s: &ast::RuleStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let rv = &s.relation;
    let relid = cat
        .range_var_get_relid(
            cx.sp,
            rv.catalogname.as_deref(),
            rv.schemaname.as_deref(),
            &rv.relname,
            false,
        )?
        .unwrap();
    let rel = cat.rel(relid).unwrap().clone();
    let relname = rel.relname.as_str();
    if rel.relkind == b'm' {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "rules on materialized views are not supported"
        ));
    }
    // transformRuleStmt: OLD and NEW, and the WHERE condition over the
    // relevant ones.
    let (old, old_ns) = placeholder(cat, relid, OLD_VARNO);
    let (new, new_ns) = placeholder(cat, relid, NEW_VARNO);
    let old_new = vec![old, new];
    let mut ps = ParseState::new(cx);
    ps.rtable = old_new.clone();
    ps.namespace = match s.event {
        ast::CmdType::Update => vec![old_ns.clone(), new_ns.clone()],
        ast::CmdType::Insert => vec![new_ns.clone()],
        _ => vec![old_ns.clone()],
    };
    let mut qual = ps.transform_where_clause(s.where_clause.as_ref(), "WHERE")?;
    if let Some(q) = &mut qual {
        crate::analyze::collate::assign_expr_collations(cat, q);
    }
    if ps.rtable.len() != 2 {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "rule WHERE condition cannot contain references to other relations"
        ));
    }
    drop(ps);
    let mut actions: Vec<Option<Query>> = Vec::new();
    if s.actions.is_empty() {
        actions.push(None);
    }
    for action in &s.actions {
        let mut sub = ParseState::new(cx);
        sub.rtable = old_new.clone();
        let hidden = |n: &NsItem| NsItem {
            cols_visible: false,
            ..n.clone()
        };
        sub.namespace = vec![hidden(&old_ns), hidden(&new_ns)];
        sub.rule_action = true;
        let mut top = crate::analyze::analyze_in(sub, action)?;
        // parse_utilcmd.c transformRuleStmt
        if top.utility.is_some() && qual.is_some() {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "rules with WHERE conditions can only have SELECT, INSERT, UPDATE, or DELETE actions"
            ));
        }
        let q = sub_action(&top);
        if q.set_operations.is_some() && qual.is_some() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "conditional UNION/INTERSECT/EXCEPT statements are not implemented"
            ));
        }
        let uses = |rti| rte_used(q, rti) || qual.as_ref().is_some_and(|e| expr_uses(e, rti));
        let (has_old, has_new) = (uses(OLD_VARNO), uses(NEW_VARNO));
        match s.event {
            ast::CmdType::Select if has_old => {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "ON SELECT rule cannot use OLD"
                ));
            }
            ast::CmdType::Select if has_new => {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "ON SELECT rule cannot use NEW"
                ));
            }
            ast::CmdType::Insert if has_old => {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "ON INSERT rule cannot use OLD"
                ));
            }
            ast::CmdType::Delete if has_new => {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "ON DELETE rule cannot use NEW"
                ));
            }
            _ => {}
        }
        let cte_uses = |q: &Query, rti| {
            q.cte_list.iter().any(|c| {
                let mut used = false;
                walk_query(&c.query, 1, &mut |e, d| {
                    used |= matches!(e, Expr::Var(v) if v.varno == rti && v.varlevelsup == d);
                    !used
                });
                used
            })
        };
        if cte_uses(&top, OLD_VARNO) || cte_uses(q, OLD_VARNO) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot refer to OLD within WITH query"
            ));
        }
        if cte_uses(&top, NEW_VARNO) || cte_uses(q, NEW_VARNO) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot refer to NEW within WITH query"
            ));
        }
        if has_old || (has_new && s.event == ast::CmdType::Update) {
            sub_action_mut(&mut top)
                .jointree
                .fromlist
                .push(JoinNode::Rel(OLD_VARNO));
        }
        actions.push(Some(top));
    }

    // DefineQueryRewrite
    if !matches!(rel.relkind, b'r' | b'm' | b'v' | b'p') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" cannot have rules", relname
        )
        .detail(crate::tablecmds::relkind_detail(rel.relkind), vec![]));
    }
    if crate::tablecmds::is_system_class(cat, relid)
        && !ctx.guc.guc().bool("allow_system_table_mods")
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog", relname
        ));
    }
    if !crate::aclchk::owns(ctx, rel.relowner) {
        return Err(crate::aclchk::not_owner_error(
            crate::aclchk::relkind_objtype(rel.relkind),
            relname,
        ));
    }
    if s.event == ast::CmdType::Select {
        if !matches!(rel.relkind, b'v' | b'm') {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "relation \"%s\" cannot have ON SELECT rules", relname
            )
            .detail(crate::tablecmds::relkind_detail(rel.relkind), vec![]));
        }
        // ponytail: replacing a view's _RETURN rule through CREATE RULE
        // isn't supported (CREATE OR REPLACE VIEW is).
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "\"%s\" is already a view", relname
        ));
    }
    let mut have_returning = false;
    for q in actions.iter().flatten() {
        if q.returning_list.is_empty() {
            continue;
        }
        if have_returning {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot have multiple RETURNING lists in a rule"
            ));
        }
        have_returning = true;
        if qual.is_some() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "RETURNING lists are not supported in conditional rules"
            ));
        }
        if !s.instead {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "RETURNING lists are not supported in non-INSTEAD rules"
            ));
        }
        check_returning_list(cx, &q.returning_list, relid)?;
    }
    if s.rulename == "_RETURN" {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "non-view rule for \"%s\" must not be named \"%s\"", relname, "_RETURN"
        ));
    }
    let existing = cat
        .rules(relid)
        .into_iter()
        .find(|r| r.rulename == s.rulename);
    if existing.is_some() && !s.replace {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "rule \"%s\" for relation \"%s\" already exists",
            s.rulename.as_str(),
            relname
        ));
    }
    let action = crate::nodes::out::rule_actions_to_string(cat, &actions, &old_new, qual.as_ref());
    let nothing = {
        let mut q = crate::analyze::empty_query(CmdType::Select);
        q.rtable = old_new.clone();
        q
    };
    let qs: Vec<&Query> = actions
        .iter()
        .map(|a| a.as_ref().unwrap_or(&nothing))
        .collect();
    let action_refs = crate::view::queries_references(cat, &qs)?;
    let qual_refs = match &qual {
        Some(e) => crate::view::expr_references_in(cat, e, sub_action(qs[0]))?,
        None => Vec::new(),
    };
    // matches src/backend/rewrite/rewriteDefine.c InsertRule
    crate::aclchk::check_usage_on_types(ctx, cat, &action_refs)?;
    crate::aclchk::check_usage_on_types(ctx, cat, &qual_refs)?;
    let rule = NewRule {
        relid,
        name: s.rulename.clone(),
        ev_type: ev_type(s.event),
        is_instead: s.instead,
        qual: qual
            .as_ref()
            .map_or("<>".into(), crate::nodes::out::node_to_string),
        action,
        action_refs,
        qual_refs,
        replace: existing.map(|r| r.oid),
    };
    Ok(cat.create_rule(ctx.xact, &rule)?.1)
}

/// `checkRuleResultList` for a RETURNING list.
fn check_returning_list(cx: &Cx, tl: &[TargetEntry], relid: Oid) -> Result<()> {
    let attrs = cx.cat.columns(relid);
    let mut i = 0;
    for t in tl.iter().filter(|t| !t.resjunk) {
        i += 1;
        let Some(a) = attrs.get(i - 1) else {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "RETURNING list has too many entries"
            ));
        };
        if a.attisdropped {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot create a RETURNING list for a relation containing dropped columns"
            ));
        }
        let (typ, typmod) = (t.expr.typ(), t.expr.typmod());
        if a.atttypid != typ {
            let f = |t| crate::analyze::format_type_be(cx.cat, cx.sp, t);
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "RETURNING list's entry %d has different type from column \"%s\"",
                i as i32,
                a.attname.as_str()
            )
            .detail(
                "RETURNING list entry has type %s, but column has type %s.",
                errors::args![f(typ), f(a.atttypid)],
            ));
        }
        if a.atttypmod != typmod && a.atttypmod != -1 && typmod != -1 {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "RETURNING list's entry %d has different size from column \"%s\"",
                i as i32,
                a.attname.as_str()
            )
            .detail(
                "RETURNING list entry has size %d, but column has size %d.",
                errors::args![typmod - 4, a.atttypmod - 4],
            ));
        }
    }
    if i != attrs.len() {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "RETURNING list has too few entries"
        ));
    }
    Ok(())
}

fn rangevar(names: &[String]) -> ast::RangeVar {
    let (catalogname, schemaname, relname) = match names {
        [r] => (None, None, r.clone()),
        [s, r] => (None, Some(s.clone()), r.clone()),
        [c, s, r, ..] => (Some(c.clone()), Some(s.clone()), r.clone()),
        [] => (None, None, String::new()),
    };
    ast::RangeVar {
        catalogname,
        schemaname,
        relname,
        inh: true,
        relpersistence: b'p',
        alias: None,
        location: -1,
    }
}

fn relid_of(cx: &Cx, rv: &ast::RangeVar, missing_ok: bool) -> Result<Option<Oid>> {
    cx.cat.range_var_get_relid(
        cx.sp,
        rv.catalogname.as_deref(),
        rv.schemaname.as_deref(),
        &rv.relname,
        missing_ok,
    )
}

/// DROP RULE (`RemoveObjects`, `RemoveRewriteRuleById`).
fn drop_rules(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let skip = |m: &'static str, args: Vec<errors::Arg>| {
        PgError::new(
            errors::Severity::Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            m,
            args,
        )
    };
    let mut roots = Vec::new();
    for obj in &d.objects {
        let names: Vec<String> = match obj {
            Node::List(l) => l
                .iter()
                .filter_map(|n| match n {
                    Node::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
            _ => continue,
        };
        let (rule, relnames) = names.split_last().unwrap();
        let rv = rangevar(relnames);
        if d.missing_ok
            && let Some(s) = &rv.schemaname
            && cat.get_namespace_oid(s, true)?.is_none()
        {
            notices.push(skip(
                "schema \"%s\" does not exist, skipping",
                errors::args![s.as_str()],
            ));
            continue;
        }
        let Some(relid) = relid_of(cx, &rv, d.missing_ok)? else {
            notices.push(skip(
                "relation \"%s\" does not exist, skipping",
                errors::args![relnames.join(".")],
            ));
            continue;
        };
        let rel = cat.rel(relid).unwrap();
        let Some(r) = cat.rules(relid).into_iter().find(|r| r.rulename == *rule) else {
            if d.missing_ok {
                notices.push(skip(
                    "rule \"%s\" for relation \"%s\" does not exist, skipping",
                    errors::args![rule.as_str(), relnames.join(".")],
                ));
                continue;
            }
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "rule \"%s\" for relation \"%s\" does not exist",
                rule.as_str(),
                rel.relname.as_str()
            ));
        };
        if !crate::aclchk::owns(ctx, rel.relowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Rule,
                &rel.relname,
            ));
        }
        if crate::tablecmds::is_system_class(cat, relid)
            && !ctx.guc.guc().bool("allow_system_table_mods")
        {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied: \"%s\" is a system catalog",
                rel.relname.as_str()
            ));
        }
        roots.push((PG_REWRITE, r.oid, 0));
    }
    if roots.is_empty() {
        return Ok(None);
    }
    let cascade = d.behavior == DropBehavior::Cascade;
    crate::typecmds::perform_deletion(cx, ctx, &roots, cascade, notices).map(Some)
}

/// ALTER RULE ... RENAME TO (`RenameRewriteRule`).
fn rename_rule(cx: &Cx, ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let rv = r.relation.as_ref().unwrap();
    let relid = relid_of(cx, rv, false)?.unwrap();
    let rel = cat.rel(relid).unwrap();
    // RangeVarCallbackForRenameRule
    if !matches!(rel.relkind, b'r' | b'v' | b'p') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" cannot have rules",
            rv.relname.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(rel.relkind), vec![]));
    }
    if crate::tablecmds::is_system_class(cat, relid)
        && !ctx.guc.guc().bool("allow_system_table_mods")
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog",
            rv.relname.as_str()
        ));
    }
    if !crate::aclchk::owns(ctx, rel.relowner) {
        return Err(crate::aclchk::not_owner_error(
            crate::aclchk::relkind_objtype(rel.relkind),
            &rv.relname,
        ));
    }
    let sub = r.subname.as_deref().unwrap_or_default();
    let rules = cat.rules(relid);
    let Some(rule) = rules.iter().find(|w| w.rulename == sub) else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "rule \"%s\" for relation \"%s\" does not exist",
            sub,
            rel.relname.as_str()
        ));
    };
    if rules.iter().any(|w| w.rulename == r.newname) {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "rule \"%s\" for relation \"%s\" already exists",
            r.newname.as_str(),
            rel.relname.as_str()
        ));
    }
    if rule.ev_type == b'1' {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "renaming an ON SELECT rule is not allowed"
        ));
    }
    if r.newname == "_RETURN" {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "non-view rule for \"%s\" must not be named \"%s\"",
            rel.relname.as_str(),
            "_RETURN"
        ));
    }
    cat.rename_rule(ctx.xact, rule.oid, &r.newname)
}

/// `EnableDisableRule`: `fires` is `'O'`, `'A'`, `'R'` or `'D'`.
pub(crate) fn enable_disable_rule(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    relid: Oid,
    name: &str,
    fires: u8,
) -> Result<CatalogSnapshot> {
    let rel = cat.rel(relid).unwrap();
    let Some(rule) = cat.rules(relid).into_iter().find(|r| r.rulename == name) else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "rule \"%s\" for relation \"%s\" does not exist",
            name,
            rel.relname.as_str()
        ));
    };
    if !crate::aclchk::owns(ctx, rel.relowner) {
        return Err(crate::aclchk::not_owner_error(
            crate::aclchk::relkind_objtype(rel.relkind),
            &rel.relname,
        ));
    }
    cat.set_rule_enabled(ctx.xact, rule.oid, fires)
}
