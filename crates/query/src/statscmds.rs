//! Extended statistics objects (src/backend/commands/statscmds.c, and
//! alter.c for RENAME / OWNER TO / SET SCHEMA): CREATE STATISTICS, ALTER
//! STATISTICS, DROP STATISTICS. The rows are written by
//! `catalog::statext`.

use crate::QueryCtx;
use crate::analyze::collate::try_assign_expr_collations;
use crate::analyze::{Cx, ExprKind, ParseState};
use crate::nodes::Expr;
use crate::opcmds::{check_schema_create, name_list, names_of, schema_missing, skip};
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, NewStatExt, PG_STATISTIC_EXT};
use errors::{Msg, PgError, Result, args, error, sqlstate};
use parser::ast::{self, DropBehavior, Node, ObjectType, Stmt};
use storage::Oid;
use types::Datum;

const PG_CLASS: Oid = 1259;
const PG_TYPE: Oid = 1247;
const STATS_MAX_DIMENSIONS: usize = 8;
const MAX_STATISTICS_TARGET: i32 = 10000;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateStats(_) | Stmt::AlterStats(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::StatisticExt,
        Stmt::Rename(r) => r.rename_type == ObjectType::StatisticExt,
        Stmt::AlterOwner(a) => a.object_type == ObjectType::StatisticExt,
        Stmt::AlterObjectSchema(a) => a.object_type == ObjectType::StatisticExt,
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::CreateStats(_) => "CREATE STATISTICS",
        Stmt::Drop(_) => "DROP STATISTICS",
        _ => "ALTER STATISTICS",
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            tag(stmt)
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
        Stmt::CreateStats(s) => create_statistics(&cx, ctx, s, &mut notices)?,
        Stmt::AlterStats(s) => alter_statistics(&cx, ctx, s, &mut notices)?,
        Stmt::Drop(d) => drop_statistics(&cx, ctx, d, &mut notices)?,
        Stmt::Rename(r) => Some(rename(&cx, ctx, r)?),
        Stmt::AlterOwner(a) => Some(alter_owner(&cx, ctx, a)?),
        Stmt::AlterObjectSchema(a) => alter_schema(&cx, ctx, a, &mut notices)?,
        _ => unreachable!(),
    };
    ctx.xact.command_counter_increment()?;
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

/// `get_statistics_object_oid`.
pub(crate) fn lookup(cx: &Cx, names: &[String], missing_ok: bool) -> Result<Option<Oid>> {
    let cat = cx.cat;
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let (schema, name) = cat.deconstruct_qualified_name(&refs)?;
    let mut found = None;
    match schema {
        Some(s) => {
            if let Some(ns) = cat.lookup_explicit_namespace(cx.sp, s, missing_ok)? {
                found = cat.statext_by_name(name, ns).map(|r| r.oid);
            }
        }
        None => {
            for &ns in &cx.sp.path {
                if Some(ns) == cx.sp.temp {
                    continue;
                }
                if let Some(r) = cat.statext_by_name(name, ns) {
                    found = Some(r.oid);
                    break;
                }
            }
        }
    }
    if found.is_none() && !missing_ok {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "statistics object \"%s\" does not exist",
            name_list(names)
        ));
    }
    Ok(found)
}

fn q(s: &str) -> String {
    String::from_utf8_lossy(&types::quote_identifier(s.as_bytes())).into_owned()
}

/// `getObjectDescription` of a statistics object.
pub(crate) fn describe(cx: &Cx, obj: Oid) -> Msg {
    let Some(s) = cx.cat.statext(obj) else {
        return Msg {
            id: "statistics object %u",
            args: args![obj],
        };
    };
    let visible = lookup(cx, std::slice::from_ref(&s.stxname), true)
        .ok()
        .flatten()
        == Some(obj);
    let shown = if visible {
        q(&s.stxname)
    } else {
        let nsp = (cx.cat.namespace(s.stxnamespace)).map_or("", |n| n.nspname.as_str());
        format!("{}.{}", q(nsp), q(&s.stxname))
    };
    Msg {
        id: "statistics object %s",
        args: args![shown],
    }
}

/// `ChooseExtendedStatisticName`.
fn choose_name(cat: &CatalogSnapshot, name1: &str, name2: &str, label: &str, ns: Oid) -> String {
    let mut pass = 0;
    let mut modlabel = label.to_string();
    loop {
        let n = catalog::make_object_name(name1, name2, &modlabel, cat.encoding());
        if cat.statext_by_name(&n, ns).is_none() {
            return n;
        }
        pass += 1;
        modlabel = format!("{label}{pass}");
    }
}

/// `ChooseExtendedStatisticNameAddition`.
fn name_addition(exprs: &[ast::StatsElem]) -> String {
    let mut buf = String::new();
    for e in exprs {
        if !buf.is_empty() {
            buf.push('_');
        }
        buf.push_str(e.name.as_deref().unwrap_or("expr"));
        if buf.len() >= 64 {
            break;
        }
    }
    buf
}

type Refs = Vec<((Oid, Oid, i32), u8)>;

/// What an expression list over `relid` uses: its own columns (auto) and
/// the rest (normal), sorted (`recordDependencyOnSingleRelExpr`).
fn expr_refs(cat: &CatalogSnapshot, relid: Oid, exprs: &[Expr]) -> Result<Refs> {
    let mut out = Vec::new();
    for e in exprs {
        for r in crate::utility::expr_references(cat, e)? {
            out.push((r, b'n'));
        }
        // the result type (recordDependencyOnSingleRelExpr)
        out.push(((PG_TYPE, e.typ(), 0), b'n'));
        for v in e.vars() {
            out.push(((PG_CLASS, relid, v.varattno as i32), b'a'));
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// `CheckAttributeType` with no flags: pseudo-types, a collatable type
/// without a collation, and what composites, arrays and ranges contain.
/// `attname` is None for an expression.
fn check_attr_type(
    cx: &Cx,
    attname: Option<&str>,
    typid: Oid,
    collation: Oid,
    depth: usize,
) -> Result<()> {
    let cat = cx.cat;
    let Some(t) = cat.typ(typid) else {
        return Ok(());
    };
    if depth > 32 {
        return Ok(());
    }
    if t.typtype == b'p' {
        let shown = cx.format_type(typid);
        return Err(match attname {
            Some(n) => error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "column \"%s\" has pseudo-type %s", n, shown
            ),
            None => error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "expression has pseudo-type %s", shown
            ),
        });
    }
    let collatable = t.typcollation != 0;
    if collatable && collation == 0 {
        return Err(match attname {
            Some(n) => error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "no collation was derived for column \"%s\" with collatable type %s",
                n,
                t.typname.as_str()
            ),
            None => error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "no collation was derived for expression with collatable type %s",
                t.typname.as_str()
            ),
        }
        .hint(
            "Use the COLLATE clause to set the collation explicitly.",
            vec![],
        ));
    }
    if t.typtype == b'c' {
        for a in cat
            .attributes(t.typrelid)
            .iter()
            .filter(|a| a.attnum > 0 && !a.attisdropped)
        {
            check_attr_type(cx, Some(&a.attname), a.atttypid, a.attcollation, depth + 1)?;
        }
    } else if t.typtype == b'b' && t.typelem != 0 && t.typlen == -1 {
        check_attr_type(cx, attname, t.typelem, collation, depth + 1)?;
    }
    Ok(())
}

/// A whole-row reference (analyzed as the table's row type ROW(...), where
/// stock has a Var with attribute 0).
fn has_whole_row(e: &Expr, reltype: Oid) -> bool {
    if let Expr::Row(r) = e
        && reltype != 0
        && r.row_typeid == reltype
        && r.row_format == parser::ast::CoercionForm::ImplicitCast
    {
        return true;
    }
    e.children().into_iter().any(|c| has_whole_row(c, reltype))
}

/// One resolved element of the column list.
enum Elem {
    Col(i16),
    Expr(Expr),
}

/// `CreateStatistics` (with `transformStatsStmt` and the utility.c
/// checks).
fn create_statistics(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreateStatsStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    create_statistics_as(cx, ctx, s, notices, None, None)
}

/// [`create_statistics`] with the statement's expressions already
/// transformed (`transformed`: a LIKE clause's clone) and/or a given owner
/// (a rebuild after ALTER COLUMN TYPE).
pub(crate) fn create_statistics_as(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreateStatsStmt,
    notices: &mut Vec<PgError>,
    cooked_in: Option<Vec<Option<Expr>>>,
    owner: Option<Oid>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    if s.relations.len() != 1 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only a single relation is allowed in CREATE STATISTICS"
        ));
    }
    let ast::TableRef::RangeVar(rv) = &s.relations[0] else {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "CREATE STATISTICS only supports relation names in the FROM clause"
        ));
    };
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
    // transformStatsStmt: the expressions
    let mut ps = ParseState::new(cx);
    let nsi = ps.add_relation(&crate::constraints::rangevar_of(cat, relid))?;
    ps.namespace.push(nsi);
    let mut elems: Vec<(&ast::StatsElem, Option<Expr>)> = Vec::new();
    for (i, e) in s.exprs.iter().enumerate() {
        let cooked = match &e.expr {
            _ if cooked_in.is_some() => cooked_in.as_ref().unwrap()[i].clone(),
            Some(raw) => {
                let mut x = ps.with_kind(ExprKind::StatsExpression, |ps| ps.transform_expr(raw))?;
                try_assign_expr_collations(cx, &mut x)?;
                Some(x)
            }
            None => None,
        };
        elems.push((e, cooked));
    }
    // CreateStatistics
    if !matches!(rel.relkind, b'r' | b'm' | b'f' | b'p') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot define statistics for relation \"%s\"",
            rel.relname.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(rel.relkind), vec![]));
    }
    if !crate::aclchk::owns(ctx, rel.relowner) {
        return Err(crate::aclchk::not_owner_error(
            crate::aclchk::relkind_objtype(rel.relkind),
            &rel.relname,
        ));
    }
    if crate::tablecmds::is_system_class(cat, relid) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog",
            rel.relname.as_str()
        ));
    }
    let mut made: Option<CatalogSnapshot> = None;
    let (namespace, name) = if s.defnames.is_empty() {
        let ns = rel.relnamespace;
        (
            ns,
            choose_name(cat, &rel.relname, &name_addition(&s.exprs), "stat", ns),
        )
    } else {
        let refs: Vec<&str> = s.defnames.iter().map(String::as_str).collect();
        let (schema, nm) = cat.deconstruct_qualified_name(&refs)?;
        let ns = match schema {
            Some("pg_temp") => crate::utility::access_temp(cx, ctx, &mut made)?,
            Some(sch) => cat.lookup_explicit_namespace(cx.sp, sch, false)?.unwrap(),
            None if cx.sp.temp_creation_pending => crate::utility::access_temp(cx, ctx, &mut made)?,
            None => cx.sp.creation.ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_SCHEMA,
                    "no schema has been selected to create in"
                )
            })?,
        };
        (ns, nm.to_string())
    };
    // a rebuild skips the check (matches tablecmds.c ATExecAddStatistics:
    // check_rights is !is_rebuild)
    if owner.is_none() {
        check_schema_create(made.as_ref().unwrap_or(cat), ctx, namespace)?;
    }
    if cat.statext_by_name(&name, namespace).is_some() {
        if s.if_not_exists {
            notices.push(PgError::new(
                errors::Severity::Notice,
                sqlstate::DUPLICATE_OBJECT,
                "statistics object \"%s\" already exists, skipping",
                args![name],
            ));
            return Ok(None);
        }
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "statistics object \"%s\" already exists",
            name.as_str()
        ));
    }
    let numcols = s.exprs.len();
    if numcols > STATS_MAX_DIMENSIONS {
        return Err(error!(
            sqlstate::TOO_MANY_COLUMNS,
            "cannot have more than %d columns in statistics", STATS_MAX_DIMENSIONS as i32
        ));
    }
    let lt_opr = |t: Oid| crate::analyze::sort_group_ops(cat, t).map(|o| o.0);
    let mut resolved: Vec<Elem> = Vec::new();
    for (selem, cooked) in elems {
        let col = if let Some(attname) = &selem.name {
            let a = cat
                .attribute_by_name(relid, attname)
                .filter(|a| !a.attisdropped)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "column \"%s\" does not exist",
                        attname.as_str()
                    )
                })?;
            Some((a.attnum, a.atttypid))
        } else {
            match cooked.as_ref().unwrap() {
                Expr::Var(v) => Some((v.varattno, v.vartype)),
                _ => None,
            }
        };
        match col {
            Some((n, typid)) => {
                if n <= 0 {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "statistics creation on system columns is not supported"
                    ));
                }
                let a = cat.attribute(relid, n).unwrap();
                if numcols > 1 && lt_opr(typid)? == 0 {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot create multivariate statistics on column \"%s\"",
                        a.attname.as_str()
                    )
                    .detail(
                        "The type %s has no default btree operator class.",
                        args![cx.format_type(typid)],
                    ));
                }
                if a.attgenerated == b'v' {
                    resolved.push(Elem::Expr(Expr::Var(crate::nodes::Var {
                        varno: 1,
                        varattno: n,
                        vartype: a.atttypid,
                        vartypmod: a.atttypmod,
                        varcollid: a.attcollation,
                        varnullingrels: Default::default(),
                        varlevelsup: 0,
                        varreturningtype: Default::default(),
                        varsyn: Default::default(),
                        location: crate::nodes::Loc(-1),
                    })));
                } else {
                    resolved.push(Elem::Col(n));
                }
            }
            None => {
                let e = cooked.unwrap();
                if e.vars().iter().any(|v| v.varattno <= 0) || has_whole_row(&e, rel.reltype) {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "statistics creation on system columns is not supported"
                    ));
                }
                check_attr_type(cx, None, e.typ(), e.collation(), 0)?;
                if numcols > 1 && lt_opr(e.typ())? == 0 {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cannot create multivariate statistics on this expression"
                    )
                    .detail(
                        "The type %s has no default btree operator class.",
                        args![cx.format_type(e.typ())],
                    ));
                }
                resolved.push(Elem::Expr(e));
            }
        }
    }
    let mut attnums: Vec<i16> = Vec::new();
    let mut stxexprs: Vec<Expr> = Vec::new();
    for r in resolved {
        match r {
            Elem::Col(n) => attnums.push(n),
            Elem::Expr(e) => stxexprs.push(e),
        }
    }
    if numcols < 2 && stxexprs.len() != 1 {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "cannot create extended statistics on a single non-virtual column"
        )
        .detail(
            "Univariate statistics are already built for each individual non-virtual table column.",
            vec![],
        ));
    }
    if numcols == 1 && !s.stat_types.is_empty() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot specify statistics kinds when building univariate statistics"
        ));
    }
    let (mut nd, mut dep, mut mcv, mut requested) = (false, false, false, false);
    for t in &s.stat_types {
        match t.as_str() {
            "ndistinct" => nd = true,
            "dependencies" => dep = true,
            "mcv" => mcv = true,
            _ => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "unrecognized statistics kind \"%s\"",
                    t.as_str()
                ));
            }
        }
        requested = true;
    }
    if !requested && numcols >= 2 {
        (nd, dep, mcv) = (true, true, true);
    }
    attnums.sort_unstable();
    if attnums.windows(2).any(|w| w[0] == w[1]) {
        return Err(error!(
            sqlstate::DUPLICATE_COLUMN,
            "duplicate column name in statistics definition"
        ));
    }
    for (i, e) in stxexprs.iter().enumerate() {
        if stxexprs.iter().enumerate().any(|(j, f)| i != j && e == f) {
            return Err(error!(
                sqlstate::DUPLICATE_COLUMN,
                "duplicate expression in statistics definition"
            ));
        }
    }
    let mut kinds = Vec::new();
    for (on, k) in [
        (nd, b'd'),
        (dep, b'f'),
        (mcv, b'm'),
        (!stxexprs.is_empty(), b'e'),
    ] {
        if on {
            kinds.push(k);
        }
    }
    let n = NewStatExt {
        relid,
        name,
        namespace,
        owner: owner.unwrap_or(ctx.role),
        keys: attnums,
        kinds,
        exprs: (!stxexprs.is_empty()).then(|| crate::nodes::out::list_to_string(&stxexprs)),
        expr_refs: expr_refs(cat, relid, &stxexprs)?,
    };
    let (id, snap) = made.as_ref().unwrap_or(cat).store_statext(ctx.xact, &n)?;
    if let Some(c) = &s.stxcomment {
        snap.set_comment(ctx.xact, PG_STATISTIC_EXT, id, 0, Some(c))?;
    }
    Ok(Some(snap))
}

/// A statistics object `ALTER COLUMN TYPE` has to rebuild
/// (`changedStatisticsOids`/`Defs`/`Owners`).
#[derive(Clone)]
pub(crate) struct Rebuild {
    pub oid: Oid,
    pub def: String,
    pub owner: Oid,
    pub comment: Option<String>,
}

/// `RememberStatisticsForRebuilding` for every statistics object of
/// `relid` that uses column `attnum`: their definitions, taken before the
/// column's type changes.
pub(crate) fn remember_for_rebuild(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    attnum: i16,
    known: &mut Vec<Rebuild>,
) -> Result<()> {
    for st in cat.statexts_of(relid) {
        if known.iter().any(|k| k.oid == st.oid) {
            continue;
        }
        let uses = st.stxkeys.contains(&attnum)
            || match &st.stxexprs {
                Some(e) => crate::nodes::read::string_to_list(e)?.iter().any(|e| {
                    e.vars()
                        .iter()
                        .any(|v| v.varattno == attnum || v.varattno == 0)
                }),
                None => false,
            };
        if !uses {
            continue;
        }
        let io = crate::tablecmds::ddl_io(cat, ctx);
        let def = crate::ruleutils::get_statisticsobjdef(&io, st.oid, false)?.unwrap_or_default();
        known.push(Rebuild {
            oid: st.oid,
            def,
            owner: st.stxowner,
            comment: cat.get_comment(ctx.xact, PG_STATISTIC_EXT, st.oid, 0)?,
        });
    }
    Ok(())
}

/// The drop half of `ATPostAlterTypeCleanup` for statistics objects.
pub(crate) fn drop_for_rebuild(
    cx: &Cx,
    ctx: &QueryCtx,
    items: &[Rebuild],
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let roots: Vec<_> = items.iter().map(|r| (PG_STATISTIC_EXT, r.oid, 0)).collect();
    crate::typecmds::perform_deletion(cx, ctx, &roots, false, notices)
}

/// `ATPostAlterTypeParse` and `ATExecAddStatistics`: run the remembered
/// definition again, as its original owner, keeping its comment.
pub(crate) fn recreate(
    cx: &Cx,
    ctx: &QueryCtx,
    r: &Rebuild,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let raws = parser::raw_parser(&r.def, Default::default(), &mut Vec::new())?;
    let Some(Stmt::CreateStats(s)) = raws.into_iter().next().map(|r| r.stmt) else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unexpected statement type"
        ));
    };
    let mut s = s;
    s.stxcomment = r.comment.clone();
    create_statistics_as(cx, ctx, &s, notices, None, Some(r.owner))
}

/// `AlterStatistics`.
fn alter_statistics(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::AlterStatsStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let target = match &s.stxstattarget {
        Some(Node::Integer(v)) if *v != -1 => Some(*v),
        _ => None,
    };
    let mut newtarget = 0;
    if let Some(t) = target {
        newtarget = t;
        if t < 0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "statistics target %d is too low", t
            ));
        } else if t > MAX_STATISTICS_TARGET {
            newtarget = MAX_STATISTICS_TARGET;
            notices.push(PgError::new(
                errors::Severity::Warning,
                sqlstate::INVALID_PARAMETER_VALUE,
                "lowering statistics target to %d",
                args![newtarget],
            ));
        }
    }
    let Some(id) = lookup(cx, &s.defnames, s.missing_ok)? else {
        notices.push(match s.defnames.as_slice() {
            [sch, n] | [_, sch, n] => skip(
                "statistics object \"%s.%s\" does not exist, skipping",
                args![sch.clone(), n.clone()],
            ),
            _ => skip(
                "statistics object \"%s\" does not exist, skipping",
                args![name_list(&s.defnames)],
            ),
        });
        return Ok(None);
    };
    let st = cat.statext(id).unwrap();
    if !crate::aclchk::owns(ctx, st.stxowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::StatisticExt,
            &name_list(&s.defnames),
        ));
    }
    cat.set_statext_target(ctx.xact, id, target.map(|_| newtarget as i16))
        .map(Some)
}

/// ALTER ... IF EXISTS on a missing statistics object.
fn missing_notice(cx: &Cx, names: &[String]) -> PgError {
    if let Some(sch) = schema_missing(cx, names) {
        return skip("schema \"%s\" does not exist, skipping", args![sch]);
    }
    match names {
        [s, n] | [_, s, n] => skip(
            "statistics object \"%s.%s\" does not exist, skipping",
            args![s.clone(), n.clone()],
        ),
        _ => skip(
            "statistics object \"%s\" does not exist, skipping",
            args![name_list(names)],
        ),
    }
}

/// DROP STATISTICS (`RemoveObjects`).
fn drop_statistics(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let mut roots = Vec::new();
    for obj in &d.objects {
        let names = names_of(obj);
        let Some(id) = lookup(cx, &names, d.missing_ok)? else {
            notices.push(match schema_missing(cx, &names) {
                Some(s) => skip("schema \"%s\" does not exist, skipping", args![s]),
                None => skip(
                    "statistics object \"%s\" does not exist, skipping",
                    args![name_list(&names)],
                ),
            });
            continue;
        };
        let st = cx.cat.statext(id).unwrap();
        if !crate::aclchk::owns(ctx, st.stxowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::StatisticExt,
                &name_list(&names),
            ));
        }
        let r = (PG_STATISTIC_EXT, id, 0);
        if !roots.contains(&r) {
            roots.push(r);
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    let cascade = d.behavior == DropBehavior::Cascade;
    crate::typecmds::perform_deletion(cx, ctx, &roots, cascade, notices).map(Some)
}

fn name_datum(s: &str) -> Option<Datum> {
    Some(Datum::from_bytes(types::name_padded(s)))
}

fn already_exists(cx: &Cx, name: &str, ns: Oid) -> PgError {
    let nsp = cx.cat.namespace(ns).map_or("", |n| n.nspname.as_str());
    error!(
        sqlstate::DUPLICATE_OBJECT,
        "statistics object \"%s\" already exists in schema \"%s\"", name, nsp
    )
}

fn rename(cx: &Cx, ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let names = names_of(r.object.as_ref().unwrap());
    let id = lookup(cx, &names, false)?.unwrap();
    let st = cx.cat.statext(id).unwrap();
    if !crate::aclchk::owns(ctx, st.stxowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::StatisticExt,
            &st.stxname,
        ));
    }
    check_schema_create(cx.cat, ctx, st.stxnamespace)?;
    if (cx.cat)
        .statext_by_name(&r.newname, st.stxnamespace)
        .is_some()
    {
        return Err(already_exists(cx, &r.newname, st.stxnamespace));
    }
    cx.cat
        .alter_statext(ctx.xact, id, &vec![("stxname", name_datum(&r.newname))])
}

fn alter_owner(cx: &Cx, ctx: &QueryCtx, a: &ast::AlterOwnerStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let new = match a.newowner.roletype {
        ast::RoleSpecType::CString => {
            let n = a.newowner.rolename.as_deref().unwrap_or_default();
            cat.authid_by_name(n).map(|r| r.oid).ok_or_else(|| {
                error!(sqlstate::UNDEFINED_OBJECT, "role \"%s\" does not exist", n)
            })?
        }
        ast::RoleSpecType::Public => {
            return Err(error!(
                sqlstate::RESERVED_NAME,
                "role name \"%s\" is reserved", "public"
            ));
        }
        _ => ctx.role,
    };
    let names = names_of(a.object.as_ref().unwrap());
    let id = lookup(cx, &names, false)?.unwrap();
    let st = cat.statext(id).unwrap();
    if st.stxowner == new {
        return Ok(cat.clone_snapshot());
    }
    if !ctx.superuser {
        if !cat.has_privs_of_role(ctx.role, st.stxowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::StatisticExt,
                &st.stxname,
            ));
        }
        if !cat.member_can_set_role(ctx.role, new) {
            let n = cat.authid(new).map_or(String::new(), |r| r.rolname.clone());
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be able to SET ROLE \"%s\"", n
            ));
        }
        if !cat.object_aclcheck(2615, st.stxnamespace, new, catalog::ACL_CREATE) {
            let n = cat
                .namespace(st.stxnamespace)
                .map_or("", |n| n.nspname.as_str());
            return Err(crate::aclchk::aclcheck_error(ObjectType::Schema, n));
        }
    }
    cat.alter_statext(
        ctx.xact,
        id,
        &vec![("stxowner", Some(Datum::from_oid(new)))],
    )
}

fn alter_schema(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterObjectSchemaStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let names = names_of(a.object.as_ref().unwrap());
    let Some(id) = lookup(cx, &names, a.missing_ok)? else {
        notices.push(missing_notice(cx, &names));
        return Ok(None);
    };
    let st = cat.statext(id).unwrap();
    let new = cat
        .lookup_explicit_namespace(cx.sp, &a.newschema, false)?
        .unwrap();
    check_schema_create(cat, ctx, new)?;
    if cat.temp_backend(new).is_some() || cat.temp_backend(st.stxnamespace).is_some() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot move objects into or out of temporary schemas"
        ));
    }
    if new == 99 || st.stxnamespace == 99 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot move objects into or out of TOAST schema"
        ));
    }
    if new == st.stxnamespace {
        return Ok(None);
    }
    if !ctx.superuser && !cat.has_privs_of_role(ctx.role, st.stxowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::StatisticExt,
            &st.stxname,
        ));
    }
    if cat.statext_by_name(&st.stxname, new).is_some() {
        return Err(already_exists(cx, &st.stxname, new));
    }
    cat.alter_statext(
        ctx.xact,
        id,
        &vec![("stxnamespace", Some(Datum::from_oid(new)))],
    )
    .map(Some)
}
