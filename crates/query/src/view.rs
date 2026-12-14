//! CREATE [OR REPLACE] VIEW (src/backend/commands/view.c `DefineView`,
//! `DefineVirtualRelation`, `checkViewColumns`; rewriteDefine.c
//! `DefineQueryRewrite`), and the auto-updatable view checks of
//! rewriteHandler.c (`view_query_is_auto_updatable`). DROP VIEW and
//! ALTER VIEW ... RENAME go through the table commands.
//!
//! Not here yet: INSERT/UPDATE/DELETE through views (`rewriteTargetView`),
//! `security_barrier`/`security_invoker` semantics (stored, not applied).

use crate::QueryCtx;
use crate::analyze::{Cx, format_type_with_typemod};
use crate::nodes::*;
use catalog::{CatalogSnapshot, ColumnDef, CreateTable};
use errors::{Arg, Msg, PgError, Result, error, report, sqlstate};
use parser::ast::{self, ViewCheckOption};
use storage::Oid;

const PG_TYPE: Oid = 1247;
const PG_PROC: Oid = 1255;
const PG_CLASS: Oid = 1259;
const PG_OPERATOR: Oid = 2617;
const PG_COLLATION: Oid = 3456;
const PG_CONSTRAINT: Oid = 2606;

/// `view_reloptions` (reloptions.c): validate `name=value` items.
fn view_options(defs: &[ast::DefElem]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for d in defs {
        let value = crate::utility::option_value(d);
        match d.defname.as_str() {
            "security_barrier" | "security_invoker" => {
                if crate::utility::guc_bool(&value).is_none() {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid value for boolean option \"%s\": %s", &d.defname, &value
                    ));
                }
            }
            "check_option" => {
                if !value.eq_ignore_ascii_case("local") && !value.eq_ignore_ascii_case("cascaded") {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid value for enum option \"%s\": %s", &d.defname, &value
                    )
                    .detail("Valid values are \"local\" and \"cascaded\".", vec![]));
                }
            }
            n => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized parameter \"%s\"", n
                ));
            }
        }
        out.push(format!("{}={value}", d.defname));
    }
    Ok(out)
}

/// ALTER VIEW ... SET/RESET (...) (`ATExecSetRelOptions` for a view): the
/// new `reloptions` from the old ones `have`.
pub(crate) fn alter_view_options(
    cx: &Cx,
    cat: &CatalogSnapshot,
    relid: Oid,
    have: &[String],
    defs: &[ast::DefElem],
    reset: bool,
) -> Result<Vec<String>> {
    if !reset {
        view_options(defs)?;
    }
    let opts = crate::utility::reloptions_for(have, defs, reset, &|n| {
        matches!(n, "security_barrier" | "security_invoker" | "check_option")
            .then_some((b's', 0.0, 0.0))
    })?;
    if opts.iter().any(|o| o.starts_with("check_option=")) {
        let vq = crate::rewrite::view_query(cat, cx.sp, relid)?;
        if let Some(why) = not_auto_updatable(&vq, true) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "WITH CHECK OPTION is supported only on automatically updatable views"
            )
            .hint("%s", vec![Arg::from(why)]));
        }
    }
    Ok(opts)
}

/// `view_query_is_auto_updatable`: why the view can't be updated
/// automatically, `None` if it can.
pub(crate) fn not_auto_updatable(q: &Query, check_cols: bool) -> Option<&'static str> {
    if !q.distinct_clause.is_empty() {
        return Some("Views containing DISTINCT are not automatically updatable.");
    }
    if !q.group_clause.is_empty() {
        return Some("Views containing GROUP BY are not automatically updatable.");
    }
    if q.having_qual.is_some() {
        return Some("Views containing HAVING are not automatically updatable.");
    }
    if q.set_operations.is_some() {
        return Some(
            "Views containing UNION, INTERSECT, or EXCEPT are not automatically updatable.",
        );
    }
    if !q.cte_list.is_empty() {
        return Some("Views containing WITH are not automatically updatable.");
    }
    if q.limit_offset.is_some() || q.limit_count.is_some() {
        return Some("Views containing LIMIT or OFFSET are not automatically updatable.");
    }
    if q.has_aggs {
        return Some("Views that return aggregate functions are not automatically updatable.");
    }
    if q.has_window_funcs {
        return Some("Views that return window functions are not automatically updatable.");
    }
    let srf = q.target_list.iter().any(|t| {
        let mut f = false;
        walk_expr(&t.expr, 0, &mut |e, _| {
            f |= matches!(e, Expr::Func(fe) if fe.funcretset);
            true
        });
        f
    });
    if srf {
        return Some("Views that return set-returning functions are not automatically updatable.");
    }
    const SINGLE: &str =
        "Views that do not select from a single table or view are not automatically updatable.";
    let [JoinNode::Rel(rti)] = q.jointree.fromlist[..] else {
        return Some(SINGLE);
    };
    if !matches!(
        q.rte(rti).kind,
        RteKind::Relation {
            relkind: b'r' | b'f' | b'v' | b'p',
            ..
        }
    ) {
        return Some(SINGLE);
    }
    if q.rte(rti).tablesample.is_some() {
        return Some("Views containing TABLESAMPLE are not automatically updatable.");
    }
    if check_cols
        && !q
            .target_list
            .iter()
            .any(|t| col_updatable(rti, t).is_none())
    {
        return Some("Views that have no updatable columns are not automatically updatable.");
    }
    None
}

/// `view_col_is_auto_updatable`.
pub(crate) fn col_updatable(rti: usize, t: &TargetEntry) -> Option<&'static str> {
    if t.resjunk {
        return Some("Junk view columns are not updatable.");
    }
    match &t.expr {
        Expr::Var(v) if v.varno == rti && v.varlevelsup == 0 => match v.varattno {
            a if a < 0 => Some("View columns that refer to system columns are not updatable."),
            0 => Some("View columns that return whole-row references are not updatable."),
            _ => None,
        },
        _ => Some("View columns that are not columns of their base relation are not updatable."),
    }
}

/// A temporary relation the query reads (`query_uses_temp_object`).
pub(crate) fn temp_relation(cat: &CatalogSnapshot, q: &Query) -> Option<Oid> {
    find_relation(cat, q, &|r| r.relpersistence == b't')
}

/// A relation `pred` accepts that the query reads (also inside
/// subqueries, CTEs and sublinks).
pub(crate) fn find_relation(
    cat: &CatalogSnapshot,
    q: &Query,
    pred: &dyn Fn(&catalog::PgClass) -> bool,
) -> Option<Oid> {
    for rte in &q.rtable {
        match &rte.kind {
            RteKind::Relation { relid, .. } if cat.rel(*relid).is_some_and(pred) => {
                return Some(*relid);
            }
            RteKind::Subquery(sq) => {
                if let Some(r) = find_relation(cat, sq, pred) {
                    return Some(r);
                }
            }
            _ => {}
        }
    }
    let mut found = None;
    for c in &q.cte_list {
        found = found.or_else(|| find_relation(cat, &c.query, pred));
    }
    for e in q.exprs() {
        walk_expr(e, 0, &mut |e, _| {
            if let Expr::SubLink(s) = e
                && found.is_none()
            {
                found = find_relation(cat, &s.subselect, pred);
            }
            true
        });
    }
    found
}

/// The objects a stored query uses (dependency.c
/// `find_expr_references_walker` + `eliminate_duplicate_dependencies`):
/// `(classid, objid, objsubid)`, sorted, a relation's whole-object entry
/// dropped when some of its columns are listed.
pub(crate) fn query_references(cat: &CatalogSnapshot, q: &Query) -> Result<Vec<(Oid, Oid, i32)>> {
    queries_references(cat, &[q])
}

/// [`query_references`] of a list of queries (a rule's actions).
pub(crate) fn queries_references(
    cat: &CatalogSnapshot,
    qs: &[&Query],
) -> Result<Vec<(Oid, Oid, i32)>> {
    let mut out = Vec::new();
    for q in qs {
        refs_query(cat, q, &mut Vec::new(), &mut out)?;
    }
    Ok(eliminate_duplicates(out))
}

/// What expression `e` over `q`'s range table uses (`recordDependencyOnExpr`
/// with a range table: a rule's WHERE).
pub(crate) fn expr_references_in(
    cat: &CatalogSnapshot,
    e: &Expr,
    q: &Query,
) -> Result<Vec<(Oid, Oid, i32)>> {
    let mut out = crate::utility::expr_references(cat, e)?;
    refs_expr(cat, e, &mut vec![q], &mut out)?;
    Ok(eliminate_duplicates(out))
}

/// `eliminate_duplicate_dependencies`.
fn eliminate_duplicates(mut out: Vec<(Oid, Oid, i32)>) -> Vec<(Oid, Oid, i32)> {
    out.sort_unstable();
    out.dedup();
    let mut keep: Vec<(Oid, Oid, i32)> = Vec::new();
    for r in out {
        if let Some(last) = keep.last_mut()
            && (last.0, last.1) == (r.0, r.1)
            && last.2 == 0
        {
            *last = r;
            continue;
        }
        keep.push(r);
    }
    keep
}

fn refs_sort(l: &[SortGroupClause], out: &mut Vec<(Oid, Oid, i32)>) {
    for c in l {
        for o in [c.eqop, c.sortop] {
            if o != 0 {
                out.push((PG_OPERATOR, o, 0));
            }
        }
    }
}

fn refs_query<'a>(
    cat: &CatalogSnapshot,
    q: &'a Query,
    stack: &mut Vec<&'a Query>,
    out: &mut Vec<(Oid, Oid, i32)>,
) -> Result<()> {
    stack.push(q);
    for c in &q.constraint_deps {
        out.push((PG_CONSTRAINT, *c, 0));
    }
    for rte in &q.rtable {
        match &rte.kind {
            RteKind::Relation { relid, .. } => {
                out.push((PG_CLASS, *relid, 0));
                if let Some(ts) = &rte.tablesample {
                    out.push((PG_PROC, ts.tsmhandler, 0));
                }
            }
            RteKind::Subquery(sq) => refs_query(cat, sq, stack, out)?,
            _ => {}
        }
    }
    // the target columns of INSERT and UPDATE
    if matches!(q.command_type, CmdType::Insert | CmdType::Update)
        && let Some(RteKind::Relation { relid, .. }) = q
            .rtable
            .get(q.result_relation.wrapping_sub(1))
            .map(|r| &r.kind)
    {
        for t in q.target_list.iter().filter(|t| !t.resjunk) {
            out.push((PG_CLASS, *relid, t.resno as i32));
        }
    }
    for c in &q.cte_list {
        refs_query(cat, &c.query, stack, out)?;
    }
    for e in q.exprs() {
        out.extend(crate::utility::expr_references(cat, e)?);
        refs_expr(cat, e, stack, out)?;
    }
    refs_sort(&q.sort_clause, out);
    refs_sort(&q.group_clause, out);
    refs_sort(&q.distinct_clause, out);
    for w in &q.window_clause {
        refs_sort(&w.partition_clause, out);
        refs_sort(&w.order_clause, out);
    }
    if let Some(op) = &q.set_operations {
        fn walk(op: &SetOperationStmt, out: &mut Vec<(Oid, Oid, i32)>) {
            for (&t, &c) in op.col_types.iter().zip(&op.col_collations) {
                out.push((PG_TYPE, t, 0));
                if c != 0 && c != 100 {
                    out.push((PG_COLLATION, c, 0));
                }
            }
            refs_sort(&op.group_clauses, out);
            for c in [&op.larg, &op.rarg] {
                if let SetOpChild::Op(o) = c {
                    walk(o, out);
                }
            }
        }
        walk(op, out);
    }
    stack.pop();
    Ok(())
}

fn refs_expr<'a>(
    cat: &CatalogSnapshot,
    e: &'a Expr,
    stack: &mut Vec<&'a Query>,
    out: &mut Vec<(Oid, Oid, i32)>,
) -> Result<()> {
    match e {
        Expr::Var(v) => {
            let q = stack
                .len()
                .checked_sub(1 + v.varlevelsup as usize)
                .map(|i| stack[i]);
            match q.and_then(|q| q.rtable.get(v.varno.wrapping_sub(1)).map(|r| &r.kind)) {
                Some(RteKind::Relation { relid, .. }) => {
                    out.push((PG_CLASS, *relid, v.varattno.max(0) as i32));
                }
                // process_function_rte_ref: a column of a function's
                // composite result depends on that column of the type
                Some(RteKind::Function { functions, .. }) if v.varattno > 0 => {
                    let mut done = 0;
                    for f in functions {
                        let n = v.varattno as usize - done;
                        if n <= f.colcount {
                            let t = cat.base_type(f.funcexpr.typ());
                            let rel = cat.typ(t).map_or(0, |t| t.typrelid);
                            if f.coldefs.is_empty() && rel != 0 {
                                out.push((PG_CLASS, rel, n as i32));
                            }
                            break;
                        }
                        done += f.colcount;
                    }
                }
                _ => {}
            }
        }
        Expr::SubLink(s) => refs_query(cat, &s.subselect, stack, out)?,
        Expr::Aggref(a) => {
            out.push((PG_PROC, a.aggfnoid, 0));
            refs_sort(&a.aggorder, out);
            refs_sort(&a.aggdistinct, out);
        }
        Expr::WindowFunc(w) => out.push((PG_PROC, w.winfnoid, 0)),
        _ => {}
    }
    for c in e.children() {
        refs_expr(cat, c, stack, out)?;
    }
    Ok(())
}

/// `DefineView`.
pub(crate) fn create_view(
    cx: &Cx,
    stmt: &ast::ViewStmt,
    ctx: &QueryCtx,
    _notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    if let Some(into) = crate::tablecmds::select_into(&stmt.query) {
        let _ = into;
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "views must not contain SELECT INTO"
        ));
    }
    let mut q = crate::analyze::analyze(cx, &stmt.query)?;
    if q.cte_list
        .iter()
        .any(|c| c.query.command_type != CmdType::Select)
    {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "views must not contain data-modifying statements in WITH"
        ));
    }
    let mut defs = stmt.options.clone();
    let check = match stmt.with_check_option {
        ViewCheckOption::NoCheckOption => None,
        ViewCheckOption::LocalCheckOption => Some("local"),
        ViewCheckOption::CascadedCheckOption => Some("cascaded"),
    };
    if let Some(c) = check {
        defs.push(ast::DefElem {
            defnamespace: None,
            defname: "check_option".into(),
            arg: Some(ast::Node::String(c.into())),
            defaction: Default::default(),
            location: Default::default(),
        });
    }
    if defs.iter().any(|d| d.defname == "check_option")
        && let Some(why) = not_auto_updatable(&q, true)
    {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "WITH CHECK OPTION is supported only on automatically updatable views"
        )
        .hint("%s", vec![Arg::from(why)]));
    }
    let options = view_options(&defs)?;
    // Column aliases.
    let mut aliases = stmt.aliases.iter();
    if !stmt.aliases.is_empty() {
        for t in q.target_list.iter_mut().filter(|t| !t.resjunk) {
            match aliases.next() {
                Some(a) => t.resname = Some(a.clone()),
                None => break,
            }
        }
        if aliases.next().is_some() {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "CREATE VIEW specifies more column names than columns"
            ));
        }
    }
    let mut rv = stmt.view.clone();
    if rv.relpersistence == b'u' {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "views cannot be unlogged because they do not have storage"
        ));
    }
    // find_temp_object over what the query depends on
    let temp = query_references(cx.cat, &q)?
        .into_iter()
        .find_map(|(c, o, _)| {
            (c == PG_CLASS && cx.cat.rel(o).is_some_and(|r| r.relpersistence == b't')).then_some(o)
        });
    if rv.relpersistence == b'p'
        && let Some(t) = temp
    {
        rv.relpersistence = b't';
        let kind = match cx.cat.rel(t).map(|r| r.relkind) {
            Some(b'v') => "view %s",
            Some(b'S') => "sequence %s",
            _ => "table %s",
        };
        // queued on the session: the statement may still fail below
        ctx.session.notices.borrow_mut().push(
            report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "view \"%s\" will be a temporary view",
                &rv.relname
            )
            .detail(
                "It depends on temporary %s.",
                vec![Arg::Msg(Msg {
                    id: kind,
                    args: vec![Arg::from(cx.cat.rel(t).map_or("", |r| r.relname.as_str()))],
                })],
            ),
        );
    }

    // DefineVirtualRelation: the columns.
    let mut columns = Vec::new();
    for t in q.target_list.iter().filter(|t| !t.resjunk) {
        let name = t.resname.clone().unwrap_or_default();
        let typid = t.expr.typ();
        let coll = t.expr.collation();
        if cx.cat.typ(typid).is_some_and(|t| t.typcollation != 0) && coll == 0 {
            return Err(error!(
                sqlstate::INDETERMINATE_COLLATION,
                "could not determine which collation to use for view column \"%s\"", &name
            )
            .hint(
                "Use the COLLATE clause to set the collation explicitly.",
                vec![],
            ));
        }
        columns.push(ColumnDef {
            name,
            typid,
            typmod: t.expr.typmod(),
            ndims: 0,
            collation: Some(coll),
            not_null: false,
            not_null_name: None,
            default: None,
            default_deps: Vec::new(),
            generated: 0,
            inhcount: 0,
            is_local: true,
            compression: 0,
            storage: 0,
            storage_clause: 0,
        });
    }
    let mut made = None;
    let (namespace, persistence) = crate::utility::creation_namespace(cx, ctx, &rv, &mut made)
        .map_err(|e| match e.code {
            sqlstate::INSUFFICIENT_PRIVILEGE | sqlstate::INVALID_TABLE_DEFINITION => e,
            _ => cx.pos(e, rv.location),
        })?;
    let cat = made.as_ref().unwrap_or(cx.cat);
    let action = crate::nodes::out::actions_to_string(cat, std::slice::from_ref(&q));
    let refs = query_references(cat, &q)?;
    // DefineVirtualRelation's BuildDescForRelation, then InsertRule
    // (rewriteDefine.c): USAGE on the column types and the query's types
    for t in q.target_list.iter().filter(|t| !t.resjunk) {
        crate::aclchk::check_type_usage(ctx, cat, t.expr.typ())?;
    }
    crate::aclchk::check_usage_on_types(ctx, cat, &refs)?;
    if let Some(old) = cat.rel_by_name(&rv.relname, namespace)
        && stmt.replace
    {
        let relid = old.oid;
        if old.relkind != b'v' {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a view", &old.relname
            ));
        }
        crate::extension::check_replace_in_current_extension(cx, ctx, (1259, relid, 0))?;
        if !ctx.superuser && old.relowner != ctx.role {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be owner of view %s", &old.relname
            ));
        }
        // checkViewColumns
        let olds: Vec<_> = cat.columns(relid).iter().filter(|a| a.attnum > 0).collect();
        if columns.len() < olds.len() {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot drop columns from view"
            ));
        }
        for (o, n) in olds.iter().zip(&columns) {
            if o.attisdropped {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "cannot drop columns from view"
                ));
            }
            if o.attname != n.name {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "cannot change name of view column \"%s\" to \"%s\"", &o.attname, &n.name
                )
                .hint(
                    "Use ALTER VIEW ... RENAME COLUMN ... to change name of view column instead.",
                    vec![],
                ));
            }
            if o.atttypid != n.typid || o.atttypmod != n.typmod {
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "cannot change data type of view column \"%s\" from %s to %s",
                    &o.attname,
                    format_type_with_typemod(cx, o.atttypid, o.atttypmod),
                    format_type_with_typemod(cx, n.typid, n.typmod)
                ));
            }
            if Some(o.attcollation) != n.collation {
                let name = |c: Oid| cat.collation(c).map_or("", |c| c.collname.as_str());
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "cannot change collation of view column \"%s\" from \"%s\" to \"%s\"",
                    &o.attname,
                    name(o.attcollation),
                    name(n.collation.unwrap_or(0))
                ));
            }
        }
        let mut snap = None;
        for c in &columns[olds.len()..] {
            let cur = snap.as_ref().unwrap_or(cat);
            let (_, next) = cur.add_column(ctx.xact, relid, c, None)?;
            ctx.xact.command_counter_increment()?;
            snap = Some(next);
        }
        let cur = snap.as_ref().unwrap_or(cat);
        let next = cur.set_reloptions(ctx.xact, relid, &options)?;
        ctx.xact.command_counter_increment()?;
        return Ok(Some(
            next.replace_view_query(ctx.xact, relid, &action, &refs)?,
        ));
    }
    let def = CreateTable {
        name: rv.relname.clone(),
        namespace,
        owner: ctx.role,
        columns,
        persistence,
        options,
        toast_options: Vec::new(),
        tablespace: 0,
        parents: Vec::new(),
        inherited_not_nulls: Vec::new(),
        reserved_constraint_names: Vec::new(),
        kind: b'v',
        am: 0,
        allow_anyarray: ctx.guc.guc().bool("allow_system_table_mods"),
    };
    let (_, snap) = cat.create_view(ctx.xact, &def, &action, &refs)?;
    Ok(Some(snap))
}
