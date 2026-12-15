//! Materialized views: CREATE MATERIALIZED VIEW (commands/createas.c
//! `ExecCreateTableAs` with `create_ctas_nodata`, then
//! `RefreshMatViewByOid`) and REFRESH MATERIALIZED VIEW (commands/matview.c).
//! A matview is read as its stored heap (`rewrite` doesn't expand it, the
//! planner refuses an unpopulated one). DROP/ALTER go through the table
//! commands.
//!
//! ponytail: REFRESH runs the query as the current user (stock switches to
//! the owner and restricts the search path), and CONCURRENTLY diffs in
//! memory (stock uses a temp table and SQL); upgrade if either matters.

use crate::QueryCtx;
use crate::analyze::Cx;
use crate::nodes::*;
use catalog::{CatalogSnapshot, ColumnDef, CreateTable};
use errors::{Arg, PgError, Result, error, report, sqlstate};
use parser::ast;
use std::collections::HashMap;
use storage::Oid;
use types::Datum;

type Row = Vec<Option<Datum>>;

/// `transformCreateTableAsStmt` for a matview: analyze the query and
/// refuse what a matview can't be defined with.
pub(crate) fn transform(cx: &Cx, c: &ast::CreateTableAsStmt) -> Result<Query> {
    let into = &c.into;
    let q = crate::analyze::analyze(cx, &c.query)?;
    if q.cte_list
        .iter()
        .any(|c| c.query.command_type != CmdType::Select)
    {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "materialized views must not use data-modifying statements in WITH"
        ));
    }
    if let Some(t) = crate::view::temp_relation(cx.cat, &q) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "materialized views must not use temporary objects"
        )
        .detail(
            "This view depends on temporary %s.",
            vec![Arg::Msg(crate::typecmds::describe(cx, (1259, t, 0)))],
        ));
    }
    // query_contains_extern_params
    let mut params = false;
    walk_query(&q, 0, &mut |e, _| {
        params |= matches!(e, Expr::Param(p) if p.paramkind == ParamKind::Extern);
        true
    });
    if params {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "materialized views may not be defined using bound parameters"
        ));
    }
    if into.rel.relpersistence == b'u' {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "materialized views cannot be unlogged"
        ));
    }
    Ok(q)
}

/// CREATE MATERIALIZED VIEW. Returns the tag and the new catalogs.
pub(crate) fn create(
    cx: &Cx,
    c: &ast::CreateTableAsStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<(String, Option<CatalogSnapshot>)> {
    let into = &c.into;
    let tag = "CREATE MATERIALIZED VIEW";
    let q = transform(cx, c)?;
    // CreateTableAsRelExists
    let mut made = None;
    let rv = &into.rel;
    let (nsp, persistence) = crate::utility::creation_namespace(cx, ctx, rv, &mut made)?;
    let cat = made.as_ref().unwrap_or(cx.cat);
    if let Some(r) = cat.rel_by_name(&rv.relname, nsp) {
        if !c.if_not_exists {
            return Err(error!(
                sqlstate::DUPLICATE_TABLE,
                "relation \"%s\" already exists", &rv.relname
            ));
        }
        crate::extension::check_membership_in_current_extension(cx, ctx, (1259, r.oid, 0))?;
        notices.push(report!(
            Notice,
            sqlstate::DUPLICATE_TABLE,
            "relation \"%s\" already exists, skipping",
            &rv.relname
        ));
        return Ok((tag.into(), made));
    }
    // create_ctas_nodata: the columns from the target list.
    let mut names = into.col_names.iter();
    let mut columns = Vec::new();
    for t in q.target_list.iter().filter(|t| !t.resjunk) {
        let name = names
            .next()
            .cloned()
            .unwrap_or_else(|| t.resname.clone().unwrap_or_default());
        let typid = t.expr.typ();
        let coll = t.expr.collation();
        if coll == 0 && cat.typ(typid).is_some_and(|ty| ty.typcollation != 0) {
            return Err(error!(
                sqlstate::INDETERMINATE_COLLATION,
                "no collation was derived for column \"%s\" with collatable type %s",
                &name,
                cx.format_type(typid)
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
    if names.next().is_some() {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "too many column names were specified"
        ));
    }
    // BuildDescForRelation: USAGE on every column's type
    for c in &columns {
        crate::aclchk::check_type_usage(ctx, cat, c.typid)?;
    }
    crate::utility::check_on_commit(into.on_commit, persistence)?;
    let def = CreateTable {
        name: rv.relname.clone(),
        namespace: nsp,
        owner: ctx.role,
        columns,
        persistence,
        options: crate::utility::reloptions(&[], &into.options, false)?,
        toast_options: crate::utility::toast_reloptions(&[], &into.options, false)?,
        tablespace: crate::utility::relation_tablespace(
            cx,
            ctx,
            into.table_space_name.as_deref(),
            persistence,
        )?,
        parents: Vec::new(),
        inherited_not_nulls: Vec::new(),
        reserved_constraint_names: Vec::new(),
        kind: b'm',
        am: crate::utility::relation_am(cat, ctx, into.access_method.as_deref(), b'm', None)?,
        allow_anyarray: ctx.guc.guc().bool("allow_system_table_mods"),
    };
    let action = crate::nodes::out::actions_to_string(cat, std::slice::from_ref(&q));
    let refs = crate::view::query_references(cat, &q)?;
    // matches src/backend/rewrite/rewriteDefine.c InsertRule
    crate::aclchk::check_usage_on_types(ctx, cat, &refs)?;
    let (relid, snap) = cat.create_view(ctx.xact, &def, &action, &refs)?;
    crate::tablecmds::note_created(ctx, relid)?;
    ctx.xact.command_counter_increment()?;
    if into.skip_data {
        return Ok((tag.into(), Some(snap)));
    }
    let (n, snap) = refresh_data(ctx, &snap, relid, false)?;
    Ok((format!("SELECT {n}"), Some(snap)))
}

/// REFRESH MATERIALIZED VIEW (`ExecRefreshMatView`).
pub(crate) fn refresh(
    cx: &Cx,
    stmt: &ast::RefreshMatViewStmt,
    ctx: &QueryCtx,
    _notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let rv = &stmt.relation;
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
    // RangeVarCallbackMaintainsTable
    if !matches!(rel.relkind, b'r' | b't' | b'm') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a table or materialized view", &rel.relname
        ));
    }
    if !crate::aclchk::maintains(ctx, cat, relid) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for materialized view %s", &rel.relname
        ));
    }
    // RangeVarGetRelidExtended's lock (a wait starts the statement over
    // on the catalogs committed meanwhile, with its snapshot)
    // matches src/backend/commands/matview.c ExecRefreshMatView
    let mode = if stmt.concurrent {
        storage::lmgr::EXCLUSIVE
    } else {
        storage::lmgr::ACCESS_EXCLUSIVE
    };
    crate::lockcmds::lock_rel(ctx, relid, mode)?;
    if rel.relkind != b'm' {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "\"%s\" is not a materialized view", &rel.relname
        ));
    }
    if stmt.concurrent && !rel.relispopulated {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "CONCURRENTLY cannot be used when the materialized view is not populated"
        ));
    }
    if stmt.concurrent && stmt.skip_data {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s options %s and %s cannot be used together",
            "REFRESH",
            "CONCURRENTLY",
            "WITH NO DATA"
        ));
    }
    // RefreshMatViewByOid: run as the owner in a security-restricted operation
    // matches src/backend/commands/matview.c RefreshMatViewByOid
    let (ctx, _restricted) = ctx.restricted_as(rel.relowner);
    let ctx = &ctx;
    if stmt.concurrent && unique_indexes(ctx, cat, relid)?.is_empty() {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot refresh materialized view \"%s\" concurrently",
            format!(
                "{}.{}",
                quote_ident(cat.namespace(rel.relnamespace).map_or("", |n| &n.nspname)),
                quote_ident(&rel.relname)
            )
        )
        .hint(
            "Create a unique index with no WHERE clause on one or more columns of the materialized view.",
            vec![],
        ));
    }
    crate::trigger::check_not_in_use(ctx, relid, "REFRESH MATERIALIZED VIEW")?;
    if stmt.concurrent {
        return refresh_concurrently(ctx, cat, relid).map(Some);
    }
    refresh_data(ctx, cat, relid, stmt.skip_data).map(|r| Some(r.1))
}

fn quote_ident(s: &str) -> String {
    let plain = !s.is_empty()
        && s.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
}

/// The indexes `is_usable_unique_index` accepts: unique, immediate,
/// valid, not partial, over plain columns only. Each: its key columns.
fn unique_indexes(ctx: &QueryCtx, cat: &CatalogSnapshot, relid: Oid) -> Result<Vec<Vec<i16>>> {
    let mut out = Vec::new();
    for i in cat.indexes_of(relid) {
        if !(i.indisunique
            && i.indimmediate
            && i.indisvalid
            && i.indnatts > 0
            && i.indkey.iter().all(|&a| a > 0))
        {
            continue;
        }
        // is_usable_unique_index: RelationGetIndexPredicate simplifies the
        // predicate (running immutable functions), `true` is no predicate
        if let Some(p) = &i.indpred {
            let mut ecx = crate::copy::bare_cx(ctx);
            ecx.io.cat = cat;
            let e = crate::nodes::read::string_to_node(p)?;
            let folded = crate::plan::clauses::fold_expr(&ecx, e)?;
            let is_true = matches!(&folded, crate::nodes::Expr::Const(c)
                if c.value.as_ref().is_some_and(|d| d.as_bool()));
            if !is_true {
                continue;
            }
        }
        out.push(i.indkey[..i.indnkeyatts as usize].to_vec());
    }
    Ok(out)
}

/// Run the stored query of matview `relid` (`refresh_matview_datafill`).
fn run_query(ctx: &QueryCtx, cat: &CatalogSnapshot, relid: Oid) -> Result<Vec<Row>> {
    let mut q = crate::rewrite::view_query(cat, ctx.search_path, relid)?;
    // refreshed as the owner
    let owner = cat.rel(relid).map_or(ctx.role, |r| r.relowner);
    let rls = crate::rowsecurity::RlsEnv::of(ctx.guc, owner);
    crate::rewrite::rewrite(cat, ctx.search_path, ctx.dt, Some(rls), &mut q)?;
    // AcquireRewriteLocks
    crate::lockcmds::lock_query(ctx, &q, None)?;
    let plan = crate::ri_triggers::plan_in_session(cat, crate::copy::bare_cx(ctx).io.env, &q)?;
    let p = crate::Prepared::bare(q, plan, "".into(), (-1, 0), 0);
    crate::aclchk::check(ctx, &p.perms)?;
    let ecx = crate::exec_cx(&p, ctx);
    let n = cat
        .columns(relid)
        .iter()
        .filter(|a| !a.attisdropped)
        .count();
    let mut rows = Vec::new();
    crate::run_datums(&ecx, &p, false, &mut |mut r| {
        r.truncate(n);
        rows.push(r);
        Ok(())
    })?;
    // (REFRESH's processed count, refresh_matview_datafill)
    ctx.session.utility_rows.set(Some(rows.len() as u64));
    Ok(rows)
}

/// The non-concurrent refresh (`refresh_by_heap_swap`): mark the matview
/// populated (or not), write the data into a new file, rebuild the indexes.
fn refresh_data(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    skip_data: bool,
) -> Result<(u64, CatalogSnapshot)> {
    let x = ctx.xact;
    let rows = if skip_data {
        Vec::new()
    } else {
        run_query(ctx, cat, relid)?
    };
    let cur = cat.set_matview_populated(x, relid, !skip_data)?;
    x.command_counter_increment()?;
    let (st, mut cur) = cur.rewrite_table(x, relid)?;
    x.command_counter_increment()?;
    let desc = cur.tuple_desc(relid);
    if let Some(rel) = cur.rel(relid) {
        crate::exec::modify::note_fillfactor(x, st.new, rel);
        cur.open_toast(x, st.new, relid)?;
    }
    // matview.c: TABLE_INSERT_SKIP_FSM with a BulkInsertState
    let mut bi = storage::heapam::BulkInsert::new(true);
    for r in &rows {
        storage::heapam::insert_bulk(x, st.new, &desc, r, &mut bi)?;
    }
    x.command_counter_increment()?;
    crate::tablecmds::note_created(ctx, relid)?;
    let indexes: Vec<Oid> = cur.indexes_of(relid).map(|i| i.indexrelid).collect();
    for index in indexes {
        let next = cur.reindex_new_file(x, index, None)?;
        x.command_counter_increment()?;
        cur = crate::indexcmds::build_index(ctx, &next, index, true, false)?;
    }
    Ok((rows.len() as u64, cur))
}

/// `refresh_by_match_merge`: delete the rows the new data lacks, insert
/// the ones the matview lacks.
fn refresh_concurrently(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
) -> Result<CatalogSnapshot> {
    let x = ctx.xact;
    let c = x.cluster();
    let relname = cat.rel(relid).map_or(String::new(), |r| r.relname.clone());
    let new = run_query(ctx, cat, relid)?;
    // the query may have dropped the index (refresh_by_match_merge looks again)
    let after = ctx.session.catalog.borrow().clone();
    if let Some(a) = after
        && unique_indexes(ctx, &a, relid)?.is_empty()
    {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "could not find suitable unique index on materialized view \"%s\"", &relname
        ));
    }
    let ecx = crate::copy::bare_cx(ctx);
    // No two new rows may be equal without a NULL in them.
    let mut seen: HashMap<&Row, ()> = HashMap::new();
    for r in &new {
        if r.iter().all(|v| v.is_some()) && seen.insert(r, ()).is_some() {
            let desc = cat.columns(relid);
            let mut parts = Vec::new();
            for (v, a) in r.iter().zip(desc.iter().filter(|a| !a.attisdropped)) {
                let s = match v {
                    None => String::new(),
                    Some(d) => crate::exec::typeio::output(&ecx.io, a.atttypid, d)?,
                };
                let quote =
                    s.is_empty() || s.contains(['"', '\\', '(', ')', ',', ' ', '\t', '\n', '\r']);
                parts.push(if quote {
                    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\"\""))
                } else {
                    s
                });
            }
            return Err(error!(
                sqlstate::CARDINALITY_VIOLATION,
                "new data for materialized view \"%s\" contains duplicate rows without any null columns",
                &relname
            )
            .detail("Row: %s", vec![Arg::from(format!("({})", parts.join(",")))]));
        }
    }
    // The key columns of the usable unique indexes: a row only matches
    // itself when none of them is NULL.
    let mut keys: Vec<usize> = unique_indexes(ctx, cat, relid)?
        .into_iter()
        .flatten()
        .map(|a| a as usize - 1)
        .collect();
    keys.sort_unstable();
    keys.dedup();
    let matchable = |r: &Row| keys.iter().all(|&k| r.get(k).is_some_and(|v| v.is_some()));
    let loc = cat.locator(c, relid)?;
    cat.open_toast(x, loc, relid)?;
    let desc = cat.tuple_desc(relid);
    let snap = x.snapshot();
    let mut old: Vec<(storage::Tid, Row)> = Vec::new();
    for t in x.scan(loc, &snap)? {
        let t = t?;
        old.push((t.tid, t.deform(c, cat, &desc)?));
    }
    let mut by_row: HashMap<&Row, Vec<usize>> = HashMap::new();
    for (i, (_, r)) in old.iter().enumerate() {
        if matchable(r) {
            by_row.entry(r).or_default().push(i);
        }
    }
    let mut keep = vec![false; old.len()];
    let mut insert = Vec::new();
    for r in &new {
        match matchable(r)
            .then(|| by_row.get_mut(r).and_then(|v| v.pop()))
            .flatten()
        {
            Some(i) => keep[i] = true,
            None => insert.push(r),
        }
    }
    for (i, (tid, _)) in old.iter().enumerate() {
        if !keep[i] {
            let _ = storage::heapam::delete_toasted(x, loc, *tid, &desc)?;
        }
    }
    x.command_counter_increment()?;
    let indexes = crate::indexcmds::open_indexes(cat, c, relid)?;
    for r in insert {
        let tid = storage::heapam::insert(x, loc, &desc, r)?;
        crate::indexcmds::insert_entries(&ecx, loc, &indexes, r, tid)?;
    }
    x.command_counter_increment()?;
    Ok(CatalogSnapshot::new(cat.db, cat.rows.clone()))
}

/// ExecOpenScanRelation's error for an unpopulated matview.
pub(crate) fn not_populated(cat: &CatalogSnapshot, relid: Oid) -> PgError {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "materialized view \"%s\" has not been populated",
        cat.rel(relid).map_or("", |r| r.relname.as_str())
    )
    .hint("Use the REFRESH MATERIALIZED VIEW command.", vec![])
}
