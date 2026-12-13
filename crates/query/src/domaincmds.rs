//! CREATE DOMAIN and ALTER DOMAIN: the analysis side of
//! src/backend/commands/typecmds.c (`DefineDomain`, `AlterDomainDefault`,
//! `AlterDomainNotNull`, `AlterDomainAddConstraint`,
//! `AlterDomainDropConstraint`, `AlterDomainValidateConstraint`,
//! `domainAddCheckConstraint`, `validateDomain*Constraint`); the rows are
//! written by `catalog::typecmds::domain`. DROP DOMAIN goes through
//! `typecmds::drop_types`.
//!
//! Not here: ALTER DOMAIN RENAME / OWNER / SET SCHEMA, and the check that a
//! container type (composite, array, range) holding the domain is stored
//! nowhere when a constraint is added (`find_composite_type_dependencies`).

use crate::QueryCtx;
use crate::analyze::collate::try_assign_expr_collations;
use crate::analyze::{Cx, ParamHooks, ParseState, not_supported};
use crate::nodes::out::node_to_string;
use crate::nodes::read::string_to_node;
use crate::nodes::{CoerceToDomainValue, Expr, Loc, Plan, Var};
use crate::typecmds::{make_room, perform_deletion};
use catalog::{CatalogSnapshot, DomainDef};
use errors::{PgError, Result, error, sqlstate};
use parser::ast::{self, AlterDomainType, ConstrType, DropBehavior, Node};
use storage::Oid;

const PG_CONSTRAINT: Oid = 2606;

/// `replace_domain_constraint_value`: `VALUE` is the domain's value.
struct ValueHook(CoerceToDomainValue);

impl ParamHooks for ValueHook {
    fn pre_column_ref(&self, _cx: &Cx, cref: &ast::ColumnRef) -> Result<Option<Expr>> {
        Ok(match cref.fields.as_slice() {
            [ast::ColumnField::String(s)] if s == "value" => {
                Some(Expr::CoerceToDomainValue(CoerceToDomainValue {
                    location: Loc(cref.location),
                    ..self.0.clone()
                }))
            }
            _ => None,
        })
    }
    fn post_column_ref(
        &self,
        _cx: &Cx,
        _cref: &ast::ColumnRef,
        _found: Option<&Expr>,
    ) -> Result<Option<Expr>> {
        Ok(None)
    }
    fn param_ref(&self, _cx: &Cx, _number: i32, _location: i32) -> Result<Option<Expr>> {
        Ok(None)
    }
}

/// An error from a `make_parsestate(NULL)` parse state has no position.
fn no_position(mut e: PgError) -> PgError {
    e.position = None;
    e
}

/// `deparse_expression(expr, NIL, false, false)`.
fn deparse(ctx: &QueryCtx, cat: &CatalogSnapshot, e: &Expr) -> String {
    let io = crate::exec::typeio::IoCx {
        cat,
        sp: ctx.search_path,
        cfg: ctx.output,
        dt: ctx.dt,
        env: None,
    };
    let p = crate::ruleutils::Pretty {
        paren: false,
        indent: false,
        schema: false,
    };
    crate::ruleutils::deparse_expression(&io, e, 0, p)
}

/// `cookDefault` for a domain's default; `None` for a NULL (no default):
/// the text and `nodeToString` forms, and what the expression uses.
#[allow(clippy::type_complexity)]
fn cook_domain_default(
    cx: &Cx,
    ctx: &QueryCtx,
    raw: &Node,
    name: &str,
    base: Oid,
    basemod: i32,
) -> Result<Option<((String, String), Vec<(Oid, Oid, i32)>)>> {
    let mut ps = ParseState::new(cx);
    let Some(e) = crate::utility::cook_default(&mut ps, raw, name, base, basemod)? else {
        return Ok(None);
    };
    let deps = crate::utility::expr_references(cx.cat, &e)?;
    // matches src/backend/commands/typecmds.c DefineDomain / AlterDomainDefault
    crate::aclchk::check_usage_on_types(ctx, cx.cat, &deps)?;
    Ok(Some(((deparse(ctx, cx.cat, &e), node_to_string(&e)), deps)))
}

/// `domainAddCheckConstraint`: the new CHECK constraint; returns its
/// `conbin` and the catalog.
#[allow(clippy::too_many_arguments)]
pub(crate) fn add_check(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    domain: Oid,
    (base, basemod): (Oid, i32),
    c: &ast::Constraint,
    domain_name: &str,
    is_readd: bool,
) -> Result<(String, CatalogSnapshot)> {
    let ns = cat.typ(domain).map_or(0, |t| t.typnamespace);
    let name = match &c.conname {
        Some(n) => {
            name_unused(cat, domain, n, domain_name)?;
            n.clone()
        }
        None => cat.choose_constraint_name(domain_name, "", "check", ns, &[]),
    };
    let hook = ValueHook(CoerceToDomainValue {
        type_id: base,
        type_mod: basemod,
        collation: cat.typ(base).map_or(0, |t| t.typcollation),
        location: Loc(-1),
    });
    // make_parsestate(NULL): errors carry no position
    let cx2 = Cx {
        params: Some(&hook),
        sql: "",
        ..cx.with_cat(cat)
    };
    let mut ps = ParseState::new(&cx2);
    let raw = c.raw_expr.as_ref().expect("CHECK expression");
    let e = ps
        .with_kind(crate::analyze::ExprKind::CheckConstraint, |ps| {
            ps.transform_expr(raw)
        })
        .map_err(no_position)?;
    let mut e = cx2.coerce_to_boolean(e, "CHECK").map_err(no_position)?;
    try_assign_expr_collations(cx, &mut e)?;
    if !e.vars().is_empty() {
        return Err(error!(
            sqlstate::INVALID_COLUMN_REFERENCE,
            "cannot use table references in domain check constraint"
        ));
    }
    let conbin = node_to_string(&e);
    let deps = crate::utility::expr_references(cat, &e)?;
    // matches src/backend/commands/typecmds.c domainAddCheckConstraint
    if !is_readd {
        crate::aclchk::check_usage_on_types(ctx, cat, &deps)?;
    }
    let (_, cat) = cat.add_domain_constraint(
        ctx.xact,
        domain,
        &name,
        b'c',
        Some(&conbin),
        &deps,
        !c.skip_validation,
    )?;
    Ok((conbin, cat))
}

fn name_unused(cat: &CatalogSnapshot, domain: Oid, name: &str, domain_name: &str) -> Result<()> {
    if cat
        .rows
        .constraint
        .iter()
        .any(|k| k.contypid == domain && k.conname == name)
    {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "constraint \"%s\" for domain \"%s\" already exists", name, domain_name
        ));
    }
    Ok(())
}

/// `domainAddNotNullConstraint`.
fn add_not_null(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    domain: Oid,
    c: &ast::Constraint,
    domain_name: &str,
) -> Result<CatalogSnapshot> {
    let ns = cat.typ(domain).map_or(0, |t| t.typnamespace);
    let name = match &c.conname {
        Some(n) => {
            name_unused(cat, domain, n, domain_name)?;
            n.clone()
        }
        None => cat.choose_constraint_name(domain_name, "", "not_null", ns, &[]),
    };
    Ok(cat
        .add_domain_constraint(ctx.xact, domain, &name, b'n', None, &[], !c.skip_validation)?
        .1)
}

/// CREATE DOMAIN (`DefineDomain`).
pub(crate) fn create_domain(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreateDomainStmt,
) -> Result<CatalogSnapshot> {
    let mut made = None;
    let (ns, name) =
        crate::typecmds::type_creation_namespace_temp(cx, ctx, &s.domainname, &mut made)?;
    let cx = &cx.with_cat(made.as_ref().unwrap_or(cx.cat));
    if !ctx.superuser
        && ctx.session.temp_namespace(ctx.xact) != Some(ns)
        && !cx.cat.object_aclcheck(
            catalog::PG_NAMESPACE_RELID,
            ns,
            ctx.role,
            catalog::ACL_CREATE,
        )
    {
        let n = cx.cat.namespace(ns).map_or("", |n| n.nspname.as_str());
        return Err(crate::aclchk::aclcheck_error(ast::ObjectType::Schema, n));
    }
    let moved = make_room(cx.cat, ctx, &name, ns)?;
    let cat = moved.as_ref().unwrap_or(cx.cat);
    if cat.typ_by_name(&name, ns).is_some_and(|t| t.typisdefined) {
        return Err(crate::typecmds::already_exists(&name));
    }
    let cx = &cx.with_cat(cat);
    let ps = ParseState::new(cx);
    let tn = &s.type_name;
    let (base, basemod) = ps.typename_type_id_and_mod(tn)?;
    let bt = cat.typ(base).expect("base type").clone();
    if !matches!(bt.typtype, b'b' | b'c' | b'd' | b'e' | b'r' | b'm') {
        return Err(ps.pos(
            error!(
                sqlstate::DATATYPE_MISMATCH,
                "\"%s\" is not a valid base type for a domain",
                crate::funccmds::type_name_to_string(tn)
            ),
            tn.location,
        ));
    }
    crate::aclchk::check_type_usage(ctx, cat, base)?;
    let domaincoll = match &s.coll_clause {
        Some(c) => crate::indexcmds::collation_oid(cat, cx.sp, &c.collname)?,
        None => bt.typcollation,
    };
    if domaincoll != 0 && bt.typcollation == 0 {
        return Err(ps.pos(
            error!(
                sqlstate::DATATYPE_MISMATCH,
                "collations are not supported by type %s",
                cx.format_type(base)
            ),
            tn.location,
        ));
    }
    let mut default = match (&bt.typdefault, &bt.typdefaultbin) {
        (Some(t), Some(b)) => Some((t.clone(), b.clone())),
        _ => None,
    };
    let mut default_deps = Vec::new();
    if let Some((_, b)) = &default {
        default_deps = crate::utility::expr_references(cat, &string_to_node(b)?)?;
    }
    let (mut saw_default, mut not_null, mut null_defined) = (false, false, false);
    for c in &s.constraints {
        let at = |e: PgError| ps.pos(e, c.location);
        match c.contype {
            ConstrType::Default => {
                if saw_default {
                    return Err(at(error!(
                        sqlstate::SYNTAX_ERROR,
                        "multiple default expressions"
                    )));
                }
                saw_default = true;
                match &c.raw_expr {
                    Some(raw) => match cook_domain_default(cx, ctx, raw, &name, base, basemod)? {
                        Some((d, deps)) => {
                            default = Some(d);
                            default_deps = deps;
                        }
                        None => {
                            default = None;
                            default_deps.clear();
                        }
                    },
                    None => {
                        default = None;
                        default_deps.clear();
                    }
                }
            }
            ConstrType::NotNull => {
                if null_defined {
                    return Err(at(if !not_null {
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "conflicting NULL/NOT NULL constraints"
                        )
                    } else {
                        error!(
                            sqlstate::INVALID_OBJECT_DEFINITION,
                            "redundant NOT NULL constraint definition"
                        )
                    }));
                }
                if c.is_no_inherit {
                    return Err(at(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "not-null constraints for domains cannot be marked NO INHERIT"
                    )));
                }
                not_null = true;
                null_defined = true;
            }
            ConstrType::Null => {
                if null_defined && not_null {
                    return Err(at(error!(
                        sqlstate::SYNTAX_ERROR,
                        "conflicting NULL/NOT NULL constraints"
                    )));
                }
                not_null = false;
                null_defined = true;
            }
            ConstrType::Check => {
                if c.is_no_inherit {
                    return Err(at(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "check constraints for domains cannot be marked NO INHERIT"
                    )));
                }
            }
            ConstrType::Unique => {
                return Err(at(error!(
                    sqlstate::SYNTAX_ERROR,
                    "unique constraints not possible for domains"
                )));
            }
            ConstrType::Primary => {
                return Err(at(error!(
                    sqlstate::SYNTAX_ERROR,
                    "primary key constraints not possible for domains"
                )));
            }
            ConstrType::Exclusion => {
                return Err(at(error!(
                    sqlstate::SYNTAX_ERROR,
                    "exclusion constraints not possible for domains"
                )));
            }
            ConstrType::Foreign => {
                return Err(at(error!(
                    sqlstate::SYNTAX_ERROR,
                    "foreign key constraints not possible for domains"
                )));
            }
            ConstrType::AttrDeferrable
            | ConstrType::AttrNotDeferrable
            | ConstrType::AttrDeferred
            | ConstrType::AttrImmediate => {
                return Err(at(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "specifying constraint deferrability not supported for domains"
                )));
            }
            ConstrType::Generated | ConstrType::Identity => {
                return Err(at(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "specifying GENERATED not supported for domains"
                )));
            }
            ConstrType::AttrEnforced | ConstrType::AttrNotEnforced => {
                return Err(at(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "specifying constraint enforceability not supported for domains"
                )));
            }
        }
    }
    let def = DomainDef {
        name: name.clone(),
        namespace: ns,
        owner: ctx.role,
        base,
        basemod,
        ndims: tn.array_bounds.len() as i32,
        collation: domaincoll,
        notnull: not_null,
        default,
        default_deps,
    };
    let (id, mut cat) = cat.create_domain(ctx.xact, &def)?;
    ctx.xact.command_counter_increment()?;
    for c in &s.constraints {
        match c.contype {
            ConstrType::Check => {
                cat = add_check(cx, ctx, &cat, id, (base, basemod), c, &name, false)?.1;
            }
            ConstrType::NotNull => cat = add_not_null(ctx, &cat, id, c, &name)?,
            _ => continue,
        }
        ctx.xact.command_counter_increment()?;
    }
    Ok(cat)
}

/// `checkDomainOwner` after `typenameTypeId`.
fn lookup_domain(cx: &Cx, ctx: &QueryCtx, names: &[String]) -> Result<Oid> {
    let n: Vec<&str> = names.iter().map(String::as_str).collect();
    let id = cx.cat.typename_type_id(cx.sp, &n, false)?;
    let t = cx.cat.typ(id).expect("type");
    if t.typtype != b'd' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "%s is not a domain",
            cx.format_type(id)
        ));
    }
    if !ctx.superuser && t.typowner != ctx.role {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of type %s",
            cx.format_type(id)
        ));
    }
    Ok(id)
}

/// `find_composite_type_dependencies` for a domain: no table may store the
/// domain inside a composite, array or range column.
fn check_containers(cat: &CatalogSnapshot, domain: Oid, io: &Cx) -> Result<()> {
    let mut direct = vec![domain];
    loop {
        let more: Vec<Oid> = (cat.rows.typ.iter())
            .filter(|t| {
                t.typtype == b'd' && direct.contains(&t.typbasetype) && !direct.contains(&t.oid)
            })
            .map(|t| t.oid)
            .collect();
        if more.is_empty() {
            break;
        }
        direct.extend(more);
    }
    let mut inside = direct.clone();
    loop {
        let mut more: Vec<Oid> = Vec::new();
        for t in &cat.rows.typ {
            if inside.contains(&t.oid) {
                continue;
            }
            let holds = match t.typtype {
                b'c' => (cat.columns(t.typrelid).iter())
                    .any(|a| !a.attisdropped && inside.contains(&a.atttypid)),
                b'r' => cat
                    .rows
                    .range
                    .iter()
                    .any(|r| r.rngtypid == t.oid && inside.contains(&r.rngsubtype)),
                b'm' => cat
                    .rows
                    .range
                    .iter()
                    .any(|r| r.rngmultitypid == t.oid && inside.contains(&r.rngsubtype)),
                b'd' => inside.contains(&t.typbasetype),
                _ => {
                    let e = cat.element_type(t.oid);
                    e != 0 && inside.contains(&e)
                }
            };
            if holds {
                more.push(t.oid);
            }
        }
        if more.is_empty() {
            break;
        }
        inside.extend(more);
    }
    for r in &cat.rows.class {
        if !matches!(r.relkind, b'r' | b'm') {
            continue;
        }
        if let Some(a) = (cat.columns(r.oid).iter()).find(|a| {
            a.attnum > 0
                && !a.attisdropped
                && inside.contains(&a.atttypid)
                && !direct.contains(&a.atttypid)
        }) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot alter type \"%s\" because column \"%s.%s\" uses it",
                io.format_type(domain),
                &r.relname,
                &a.attname
            ));
        }
    }
    Ok(())
}

/// `get_rels_with_domain`: the tables with columns of the domain or a
/// domain derived from it, and those columns.
fn rels_with_domain(cat: &CatalogSnapshot, domain: Oid) -> Vec<(Oid, Vec<i16>)> {
    let mut set = vec![domain];
    loop {
        let more: Vec<Oid> = (cat.rows.typ.iter())
            .filter(|t| t.typtype == b'd' && set.contains(&t.typbasetype) && !set.contains(&t.oid))
            .map(|t| t.oid)
            .collect();
        if more.is_empty() {
            break;
        }
        set.extend(more);
    }
    let mut out = Vec::new();
    for r in &cat.rows.class {
        if !matches!(r.relkind, b'r' | b'm') {
            continue;
        }
        let atts: Vec<i16> = (cat.columns(r.oid).iter())
            .filter(|a| a.attnum > 0 && !a.attisdropped && set.contains(&a.atttypid))
            .map(|a| a.attnum)
            .collect();
        if !atts.is_empty() {
            out.push((r.oid, atts));
        }
    }
    out
}

fn column_error(cat: &CatalogSnapshot, relid: Oid, attnum: i16, mut e: PgError) -> PgError {
    let rel = cat.rel(relid);
    e.schema = rel
        .and_then(|r| cat.namespace(r.relnamespace))
        .map(|n| n.nspname.clone());
    e.table = rel.map(|r| r.relname.clone());
    e.column = cat.attribute(relid, attnum).map(|a| a.attname.clone());
    e
}

fn subst_value(e: &mut Expr, v: &Var) {
    if matches!(e, Expr::CoerceToDomainValue(_)) {
        *e = Expr::Var(v.clone());
        return;
    }
    for c in e.children_mut() {
        subst_value(c, v);
    }
}

/// `validateDomainNotNullConstraint` and `validateDomainCheckConstraint`
/// (`conbin`: `None` for NOT NULL) over every table holding the domain.
pub(crate) fn validate_domain(
    cx: &Cx,
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    domain: Oid,
    conbin: Option<&str>,
) -> Result<()> {
    check_containers(cat, domain, cx)?;
    let expr = conbin.map(string_to_node).transpose()?;
    let base = cat.typ(domain).map_or(0, |t| t.typbasetype);
    for (relid, atts) in rels_with_domain(cat, domain) {
        // get_rels_with_domain: ShareLock waits for in-progress writers; the
        // scan below takes its snapshot after the lock is granted.
        crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::SHARE)?;
        let cols = (cat.columns(relid).iter())
            .filter(|a| !a.attisdropped && a.attnum > 0)
            .map(|a| a.attnum)
            .collect();
        let tlist: Vec<Expr> = atts
            .iter()
            .map(|&a| {
                let v = Var {
                    varno: 1,
                    varattno: a,
                    vartype: base,
                    vartypmod: -1,
                    varcollid: 0,
                    varnullingrels: Default::default(),
                    varlevelsup: 0,
                    varreturningtype: Default::default(),
                    varsyn: Default::default(),
                    location: Loc(-1),
                };
                match &expr {
                    Some(e) => {
                        let mut e = e.clone();
                        subst_value(&mut e, &v);
                        e
                    }
                    None => Expr::Var(v),
                }
            })
            .collect();
        let plan = Plan::Result {
            tlist,
            qual: Vec::new(),
            child: Some(Box::new(Plan::SeqScan {
                parallel: 0,
                scanrelid: 1,
                relid,
                cols,
                qual: Vec::new(),
                sample: None,
                fdw: None,
            })),
        };
        let relname = cat
            .rel(relid)
            .map_or("", |r| r.relname.as_str())
            .to_string();
        for row in crate::tablecmds::run_plan(cat, ctx, plan)? {
            for (v, &att) in row.iter().zip(&atts) {
                let colname = || {
                    cat.attribute(relid, att)
                        .map_or(String::new(), |a| a.attname.clone())
                };
                let bad = match &expr {
                    Some(_) => v.as_ref().is_some_and(|d| !d.as_bool()),
                    None => v.is_none(),
                };
                if bad {
                    let e = if expr.is_some() {
                        error!(
                            sqlstate::CHECK_VIOLATION,
                            "column \"%s\" of table \"%s\" contains values that violate the new constraint",
                            colname(),
                            &relname
                        )
                    } else {
                        error!(
                            sqlstate::NOT_NULL_VIOLATION,
                            "column \"%s\" of table \"%s\" contains null values",
                            colname(),
                            &relname
                        )
                    };
                    return Err(column_error(cat, relid, att, e));
                }
            }
        }
    }
    Ok(())
}

/// ALTER DOMAIN.
pub(crate) fn alter_domain(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::AlterDomainStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let id = lookup_domain(cx, ctx, &s.type_name)?;
    let t = cat.typ(id).expect("domain").clone();
    let tname = s.type_name.join(".");
    match s.subtype {
        AlterDomainType::AlterDefault => {
            let mut default = None;
            let mut deps = Vec::new();
            let cx0 = Cx {
                sql: "",
                ..cx.with_cat(cat)
            };
            if let Some(raw) = &s.def
                && let Some((d, dp)) =
                    cook_domain_default(&cx0, ctx, raw, &t.typname, t.typbasetype, t.typtypmod)
                        .map_err(no_position)?
            {
                default = Some(d);
                deps = dp;
            }
            let snap = cat.set_domain_default(ctx.xact, id, default, &deps)?;
            ctx.xact.command_counter_increment()?;
            Ok(Some(snap))
        }
        AlterDomainType::SetNotNull | AlterDomainType::DropNotNull => {
            let notnull = s.subtype == AlterDomainType::SetNotNull;
            if t.typnotnull == notnull {
                return Ok(None);
            }
            let snap = if notnull {
                let c = ast::Constraint {
                    contype: ConstrType::NotNull,
                    initially_valid: true,
                    location: -1,
                    ..Default::default()
                };
                let snap = add_not_null(ctx, cat, id, &c, &t.typname)?;
                validate_domain(cx, &snap, ctx, id, None)?;
                snap
            } else {
                let con = cat
                    .rows
                    .constraint
                    .iter()
                    .find(|k| k.contypid == id && k.contype == b'n')
                    .ok_or_else(|| {
                        error!(
                            sqlstate::INTERNAL_ERROR,
                            "could not find not-null constraint on domain \"%s\"", &t.typname
                        )
                    })?
                    .oid;
                perform_deletion(cx, ctx, &[(PG_CONSTRAINT, con, 0)], false, notices)?
            };
            ctx.xact.command_counter_increment()?;
            let snap = snap.set_domain_notnull(ctx.xact, id, notnull)?;
            ctx.xact.command_counter_increment()?;
            Ok(Some(snap))
        }
        AlterDomainType::AddConstraint => {
            let Some(Node::Constraint(c)) = &s.def else {
                return Err(not_supported("this ALTER DOMAIN ADD"));
            };
            match c.contype {
                ConstrType::Check => {
                    let (conbin, snap) = add_check(
                        cx,
                        ctx,
                        cat,
                        id,
                        (t.typbasetype, t.typtypmod),
                        c,
                        &t.typname,
                        false,
                    )?;
                    ctx.xact.command_counter_increment()?;
                    if !c.skip_validation {
                        validate_domain(cx, &snap, ctx, id, Some(&conbin))?;
                    }
                    Ok(Some(snap))
                }
                ConstrType::NotNull => {
                    if t.typnotnull {
                        return Ok(None);
                    }
                    let snap = add_not_null(ctx, cat, id, c, &t.typname)?;
                    ctx.xact.command_counter_increment()?;
                    if !c.skip_validation {
                        validate_domain(cx, &snap, ctx, id, None)?;
                    }
                    let snap = snap.set_domain_notnull(ctx.xact, id, true)?;
                    ctx.xact.command_counter_increment()?;
                    Ok(Some(snap))
                }
                _ => Err(not_supported("this ALTER DOMAIN ADD")),
            }
        }
        AlterDomainType::DropConstraint => {
            let cname = s.name.as_deref().unwrap_or_default();
            let Some(con) = (cat.rows.constraint.iter())
                .find(|k| k.contypid == id && k.conname == cname)
                .cloned()
            else {
                if !s.missing_ok {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "constraint \"%s\" of domain \"%s\" does not exist", cname, &tname
                    ));
                }
                notices.push(errors::report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "constraint \"%s\" of domain \"%s\" does not exist, skipping",
                    cname,
                    &tname
                ));
                return Ok(None);
            };
            let mut snap = perform_deletion(
                cx,
                ctx,
                &[(PG_CONSTRAINT, con.oid, 0)],
                s.behavior == DropBehavior::Cascade,
                notices,
            )?;
            if con.contype == b'n' {
                snap = snap.set_domain_notnull(ctx.xact, id, false)?;
                ctx.xact.command_counter_increment()?;
            }
            Ok(Some(snap))
        }
        AlterDomainType::ValidateConstraint => {
            let cname = s.name.as_deref().unwrap_or_default();
            let Some(con) = (cat.rows.constraint.iter())
                .find(|k| k.contypid == id && k.conname == cname)
                .cloned()
            else {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "constraint \"%s\" of domain \"%s\" does not exist", cname, &tname
                ));
            };
            if con.contype != b'c' {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "constraint \"%s\" of domain \"%s\" is not a check constraint", cname, &tname
                ));
            }
            if con.convalidated {
                return Ok(None);
            }
            validate_domain(cx, cat, ctx, id, con.conbin.as_deref())?;
            let snap = cat.validate_constraint(ctx.xact, con.oid)?;
            ctx.xact.command_counter_increment()?;
            Ok(Some(snap))
        }
    }
}

/// ALTER TYPE / ALTER DOMAIN ... RENAME TO, ALTER DOMAIN ... RENAME
/// CONSTRAINT (`RenameType`, `RenameConstraint`).
pub(crate) fn rename(cx: &Cx, ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let names: Vec<String> = match &r.object {
        Some(Node::List(l)) => l
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        Some(Node::TypeName(t)) => t.names.clone(),
        _ => return Err(not_supported("this ALTER TYPE")),
    };
    if r.rename_type == ast::ObjectType::Domconstraint {
        let id = lookup_domain(cx, ctx, &names)?;
        let old = r.subname.as_deref().unwrap_or_default();
        let Some(con) = (cat.rows.constraint.iter()).find(|k| k.contypid == id && k.conname == old)
        else {
            return Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "constraint \"%s\" for domain %s does not exist",
                old,
                cx.format_type(id)
            ));
        };
        name_unused_fmt(cx, cat, id, &r.newname)?;
        let snap = cat.rename_constraint(ctx.xact, con.oid, &r.newname)?;
        ctx.xact.command_counter_increment()?;
        return Ok(snap);
    }
    let n: Vec<&str> = names.iter().map(String::as_str).collect();
    let id = cat.typename_type_id(cx.sp, &n, false)?;
    let t = cat.typ(id).expect("type");
    if !ctx.superuser && t.typowner != ctx.role {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of type %s",
            cx.format_type(id)
        ));
    }
    if r.rename_type == ast::ObjectType::Domain && t.typtype != b'd' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "%s is not a domain",
            cx.format_type(id)
        ));
    }
    if t.typtype == b'c' && cat.rel(t.typrelid).is_some_and(|r| r.relkind != b'c') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "%s is a table's row type",
            cx.format_type(id)
        )
        .hint("Use %s instead.", vec![errors::Arg::from("ALTER TABLE")]));
    }
    if cat.element_type(id) != 0 {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot alter array type %s",
            cx.format_type(id)
        )
        .hint(
            "You can alter type %s, which will alter the array type as well.",
            vec![errors::Arg::from(cx.format_type(cat.element_type(id)))],
        ));
    }
    let snap = if t.typtype == b'c' {
        cat.rename_relation(ctx.xact, t.typrelid, &r.newname)?
    } else {
        cat.rename_type(ctx.xact, id, &r.newname)?
    };
    ctx.xact.command_counter_increment()?;
    Ok(snap)
}

/// `RenameConstraintById`'s check for a domain.
fn name_unused_fmt(cx: &Cx, cat: &CatalogSnapshot, domain: Oid, name: &str) -> Result<()> {
    if cat
        .rows
        .constraint
        .iter()
        .any(|k| k.contypid == domain && k.conname == name)
    {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "constraint \"%s\" for domain %s already exists",
            name,
            cx.format_type(domain)
        ));
    }
    Ok(())
}
