//! Row-level security policies (src/backend/commands/policy.c): CREATE
//! POLICY, ALTER POLICY, ALTER POLICY ... RENAME and DROP POLICY. Applying
//! them is the rewriter's ([`crate::rowsecurity`]).

use crate::QueryCtx;
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::{Cx, ExprKind, ParseState};
use crate::nodes::Expr;
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, NewPolicy, PG_POLICY};
use errors::{PgError, Result, error, sqlstate};
use parser::ast::{self, DropBehavior, Node, ObjectType, RoleSpecType, Stmt};
use storage::Oid;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreatePolicy(_) | Stmt::AlterPolicy(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::Policy,
        Stmt::Rename(r) => r.rename_type == ObjectType::Policy,
        _ => false,
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let tag = match stmt {
        Stmt::CreatePolicy(_) => "CREATE POLICY",
        Stmt::Drop(_) => "DROP POLICY",
        _ => "ALTER POLICY",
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
        Stmt::CreatePolicy(s) => Some(create_policy(&cx, ctx, s, &mut notices)?),
        Stmt::AlterPolicy(s) => Some(alter_policy(&cx, ctx, s, &mut notices)?),
        Stmt::Drop(d) => drop_policies(&cx, ctx, d, &mut notices)?,
        Stmt::Rename(r) => Some(rename_policy(&cx, ctx, r)?),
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

/// `RangeVarGetRelidExtended` with `RangeVarCallbackForPolicy`.
fn policy_table(cx: &Cx, ctx: &QueryCtx, rv: &ast::RangeVar) -> Result<Oid> {
    let cat = cx.cat;
    let relid = cat
        .range_var_get_relid(
            cx.sp,
            rv.catalogname.as_deref(),
            rv.schemaname.as_deref(),
            &rv.relname,
            false,
        )?
        .unwrap();
    let rel = cat.rel(relid).unwrap();
    if !crate::aclchk::owns(ctx, rel.relowner) {
        return Err(crate::aclchk::not_owner_error(
            crate::aclchk::relkind_objtype(rel.relkind),
            &rv.relname,
        ));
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
    if !matches!(rel.relkind, b'r' | b'p') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a table",
            rv.relname.as_str()
        ));
    }
    Ok(relid)
}

/// `parse_policy_command`.
fn policy_command(name: &str) -> u8 {
    match name {
        "select" => b'r',
        "insert" => b'a',
        "update" => b'w',
        "delete" => b'd',
        _ => b'*',
    }
}

/// `policy_role_list_to_array`: 0 is PUBLIC.
fn role_list(
    cx: &Cx,
    ctx: &QueryCtx,
    roles: &[ast::RoleSpec],
    notices: &mut Vec<PgError>,
) -> Result<Vec<Oid>> {
    if roles.is_empty() {
        return Ok(vec![0]);
    }
    let mut out = Vec::new();
    for r in roles {
        if r.roletype == RoleSpecType::Public {
            if roles.len() != 1 {
                notices.push(
                    PgError::new(
                        errors::Severity::Warning,
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "ignoring specified roles other than PUBLIC",
                        vec![],
                    )
                    .hint("All roles are members of the PUBLIC role.", vec![]),
                );
            }
            return Ok(vec![0]);
        }
        out.push(crate::tablecmds::role_oid(cx.cat, ctx, r)?);
    }
    Ok(out)
}

/// `transformWhereClause(EXPR_KIND_POLICY)` over the table (range table
/// index 1), and what the expression uses (`recordDependencyOnExpr`).
/// A cooked policy expression and what it uses.
type Cooked = (Expr, Vec<(Oid, Oid, i32)>);

fn cook(cx: &Cx, ctx: &QueryCtx, relid: Oid, raw: &Node) -> Result<Cooked> {
    let cat = cx.cat;
    let mut ps = ParseState::new(cx);
    let ns = ps.add_relation(&crate::constraints::rangevar_of(cat, relid))?;
    ps.namespace.push(ns);
    // no source text: errors carry no position
    let unplaced = |mut e: PgError| {
        e.position = None;
        e
    };
    let e = (ps.with_kind(ExprKind::Policy, |ps| ps.transform_expr(raw))).map_err(unplaced)?;
    let mut e = cx.coerce_to_boolean(e, "POLICY").map_err(unplaced)?;
    assign_expr_collations(cat, &mut e);
    let refs = stored_refs(cat, relid, &e)?;
    // matches src/backend/commands/policy.c CreatePolicy / AlterPolicy
    crate::aclchk::check_usage_on_types(ctx, cat, &refs)?;
    Ok((e, refs))
}

/// What a stored policy expression over `relid` uses.
pub(crate) fn stored_refs(
    cat: &CatalogSnapshot,
    relid: Oid,
    e: &Expr,
) -> Result<Vec<(Oid, Oid, i32)>> {
    let mut q = crate::analyze::empty_query(crate::nodes::CmdType::Select);
    let rv = crate::constraints::rangevar_of(cat, relid);
    let rel = cat.rel(relid).unwrap();
    q.rtable.push(crate::nodes::RangeTblEntry::new(
        crate::nodes::RteKind::Relation {
            relid,
            relkind: rel.relkind,
            inh: false,
        },
        None,
        crate::nodes::Alias {
            aliasname: rv.relname,
            colnames: Default::default(),
        },
    ));
    crate::view::expr_references_in(cat, e, &q)
}

/// `CreatePolicy`.
fn create_policy(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreatePolicyStmt,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let cmd = policy_command(&s.cmd_name);
    if matches!(cmd, b'r' | b'd') && s.with_check.is_some() {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "WITH CHECK cannot be applied to SELECT or DELETE"
        ));
    }
    if cmd == b'a' && s.qual.is_some() {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "only WITH CHECK expression allowed for INSERT"
        ));
    }
    let roles = role_list(cx, ctx, &s.roles, notices)?;
    let relid = policy_table(cx, ctx, &s.table)?;
    let cat = cx.cat;
    let mut refs = Vec::new();
    let mut cook_opt = |n: &Option<Node>| -> Result<Option<String>> {
        let Some(raw) = n else { return Ok(None) };
        let (e, r) = cook(cx, ctx, relid, raw)?;
        refs.extend(r);
        Ok(Some(crate::nodes::out::node_to_string_cat(cat, &e)))
    };
    let qual = cook_opt(&s.qual)?;
    let with_check = cook_opt(&s.with_check)?;
    let relname = &cat.rel(relid).unwrap().relname;
    if cat
        .policies(relid)
        .iter()
        .any(|p| p.polname == s.policy_name)
    {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "policy \"%s\" for table \"%s\" already exists",
            s.policy_name.as_str(),
            relname.as_str()
        ));
    }
    let p = NewPolicy {
        relid,
        name: s.policy_name.clone(),
        cmd,
        permissive: s.permissive,
        roles,
        qual,
        with_check,
        refs,
    };
    Ok(cat.store_policy(ctx.xact, &p, None)?.1)
}

/// `AlterPolicy`.
fn alter_policy(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::AlterPolicyStmt,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let roles = match s.roles.is_empty() {
        true => None,
        false => Some(role_list(cx, ctx, &s.roles, notices)?),
    };
    let relid = policy_table(cx, ctx, &s.table)?;
    let cat = cx.cat;
    let cooked = |n: &Option<Node>| n.as_ref().map(|raw| cook(cx, ctx, relid, raw)).transpose();
    let qual = cooked(&s.qual)?;
    let with_check = cooked(&s.with_check)?;
    let relname = &cat.rel(relid).unwrap().relname;
    let Some(pol) = cat
        .policies(relid)
        .into_iter()
        .find(|p| p.polname == s.policy_name)
    else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "policy \"%s\" for table \"%s\" does not exist",
            s.policy_name.as_str(),
            relname.as_str()
        ));
    };
    if matches!(pol.polcmd, b'r' | b'd') && s.with_check.is_some() {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "only USING expression allowed for SELECT, DELETE"
        ));
    }
    if pol.polcmd == b'a' && s.qual.is_some() {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "only WITH CHECK expression allowed for INSERT"
        ));
    }
    // the expressions not given stay, and so do their dependencies
    let mut refs = Vec::new();
    let mut keep =
        |new: Option<Cooked>, old: &Option<std::sync::Arc<str>>| -> Result<Option<String>> {
            match (new, old) {
                (Some((e, r)), _) => {
                    refs.extend(r);
                    Ok(Some(crate::nodes::out::node_to_string_cat(cat, &e)))
                }
                (None, Some(s)) => {
                    let e = crate::nodes::read::string_to_node(s)?;
                    refs.extend(stored_refs(cat, relid, &e)?);
                    Ok(Some(s.to_string()))
                }
                (None, None) => Ok(None),
            }
        };
    let qual = keep(qual, &pol.polqual)?;
    let with_check = keep(with_check, &pol.polwithcheck)?;
    let p = NewPolicy {
        relid,
        name: pol.polname.clone(),
        cmd: pol.polcmd,
        permissive: pol.polpermissive,
        roles: roles.unwrap_or_else(|| pol.polroles.clone()),
        qual,
        with_check,
        refs,
    };
    Ok(cat.store_policy(ctx.xact, &p, Some(pol.oid))?.1)
}

/// ALTER POLICY ... RENAME TO (`rename_policy`).
fn rename_policy(cx: &Cx, ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let relid = policy_table(cx, ctx, r.relation.as_ref().unwrap())?;
    let relname = &cat.rel(relid).unwrap().relname;
    let pols = cat.policies(relid);
    if pols.iter().any(|p| p.polname == r.newname) {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "policy \"%s\" for table \"%s\" already exists",
            r.newname.as_str(),
            relname.as_str()
        ));
    }
    let sub = r.subname.as_deref().unwrap_or_default();
    let Some(p) = pols.iter().find(|p| p.polname == sub) else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "policy \"%s\" for table \"%s\" does not exist",
            sub,
            relname.as_str()
        ));
    };
    cat.rename_policy(ctx.xact, p.oid, &r.newname)
}

/// DROP POLICY (`RemoveObjects`, `RemovePolicyById`).
fn drop_policies(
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
        let Node::List(l) = obj else { continue };
        let names: Vec<String> = (l.iter())
            .filter_map(|n| match n {
                Node::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect();
        let (pol, relnames) = names.split_last().unwrap();
        let (schema, relname) = match relnames {
            [r] => (None, r.as_str()),
            [.., s, r] => (Some(s.as_str()), r.as_str()),
            [] => (None, ""),
        };
        if d.missing_ok
            && let Some(s) = schema
            && cat.get_namespace_oid(s, true)?.is_none()
        {
            notices.push(skip(
                "schema \"%s\" does not exist, skipping",
                errors::args![s],
            ));
            continue;
        }
        let Some(relid) = cat.range_var_get_relid(cx.sp, None, schema, relname, d.missing_ok)?
        else {
            notices.push(skip(
                "relation \"%s\" does not exist, skipping",
                errors::args![relnames.join(".")],
            ));
            continue;
        };
        let rel = cat.rel(relid).unwrap();
        let Some(p) = cat.policies(relid).into_iter().find(|p| p.polname == *pol) else {
            if d.missing_ok {
                notices.push(skip(
                    "policy \"%s\" for relation \"%s\" does not exist, skipping",
                    errors::args![pol.as_str(), relnames.join(".")],
                ));
                continue;
            }
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "policy \"%s\" for table \"%s\" does not exist",
                pol.as_str(),
                rel.relname.as_str()
            ));
        };
        if !crate::aclchk::owns(ctx, rel.relowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Policy,
                &rel.relname,
            ));
        }
        roots.push((PG_POLICY, p.oid, 0));
    }
    if roots.is_empty() {
        return Ok(None);
    }
    let cascade = d.behavior == DropBehavior::Cascade;
    crate::typecmds::perform_deletion(cx, ctx, &roots, cascade, notices).map(Some)
}
