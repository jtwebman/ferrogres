//! PREPARE, EXECUTE and DEALLOCATE (commands/prepare.c) over the session's
//! prepared-statement map, which the extended protocol's named statements
//! share (utils/cache/plancache.c for the generic/custom plan choice).
//!
//! A statement is analyzed again at every EXECUTE that needs a plan, which
//! is how stock's revalidation after DDL looks from outside: a dropped
//! table is an error, a changed result type raises
//! `cached plan must not change result type`. The generic plan (Params kept)
//! is reused while the catalogs it uses are unchanged
//! ([`crate::Prepared::catalog_valid`]); constants in it then outlive an
//! ALTER of their row type, as in stock.
//!
//! ponytail: `plan_cache_mode = auto` runs custom plans for the first five
//! executions (like stock) and the generic plan after that; stock then
//! compares costs, which our plans don't carry. Subquery/aggregate checks of
//! EXECUTE arguments (`cannot use subquery in EXECUTE parameter`) are
//! missing.

use crate::analyze::collate::assign_expr_collations;
use crate::analyze::{CoercionContext, Cx, ParseParams, ParseState};
use crate::exec::expr::{Layout, compile};
use crate::exec::funcs::Rows;
use crate::utility::UtilityResult;
use crate::{Column, Prepared, QueryCtx};
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use parser::ast::{self, ExecuteStmt, Node, PrepareStmt, RawStmt, Stmt};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use storage::Oid;
use types::Datum;

/// A generic plan and the catalogs and search path it was made under.
type GenericPlan = (Arc<CatalogSnapshot>, catalog::SearchPath, Rc<Prepared>);

/// Plans kept for a statement and how often each kind was used.
#[derive(Default)]
pub struct PlanCache {
    pub generic_plans: Cell<i64>,
    pub custom_plans: Cell<i64>,
    /// The generic plan with the catalogs and search path it was made
    /// under (plancache.c replans when either changed:
    /// `SearchPathMatchesCurrentEnvironment`).
    generic: RefCell<Option<GenericPlan>>,
}

/// A named prepared statement (`CachedPlanSource` in `prepared_queries`).
#[derive(Clone)]
pub struct PreparedStmt {
    /// The query string it came from (for error positions).
    pub sql: Rc<str>,
    /// `None` for an empty query.
    pub stmt: Option<Rc<RawStmt>>,
    pub param_types: Vec<Oid>,
    /// Result columns for statements that return rows.
    pub result: Option<Vec<Column>>,
    /// The analyzed and planned statement, for those the query crate runs.
    pub plan: Option<Rc<Prepared>>,
    /// Made by SQL PREPARE (not by the protocol's Parse).
    pub from_sql: bool,
    /// `GetCurrentStatementStartTimestamp()` at preparation.
    pub prepare_time: i64,
    pub cache: Rc<PlanCache>,
}

impl PlanCache {
    /// Keep `p` as the generic plan, made with the session's catalogs and
    /// search path in `ctx`.
    pub fn keep(&self, ctx: &QueryCtx, p: &Rc<Prepared>) {
        if let Some(now) = catalog_arc(ctx) {
            *self.generic.borrow_mut() = Some((now, ctx.search_path.clone(), p.clone()));
        }
    }
}

impl PreparedStmt {
    pub fn new(
        sql: Rc<str>,
        stmt: Option<Rc<RawStmt>>,
        param_types: Vec<Oid>,
        result: Option<Vec<Column>>,
        plan: Option<Rc<Prepared>>,
    ) -> PreparedStmt {
        PreparedStmt {
            sql,
            stmt,
            param_types,
            result,
            plan,
            from_sql: false,
            prepare_time: 0,
            cache: Rc::default(),
        }
    }
}

pub(crate) fn cx<'a>(ctx: &'a QueryCtx, sql: &'a str) -> Cx<'a> {
    Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    }
}

fn catalog_arc(ctx: &QueryCtx) -> Option<Arc<CatalogSnapshot>> {
    ctx.session.catalog.borrow().clone()
}

fn done(tag: &str) -> UtilityResult {
    UtilityResult {
        tag: tag.into(),
        catalog: None,
        notices: Vec::new(),
        rows: None,
    }
}

fn does_not_exist(name: &str) -> errors::PgError {
    error!(
        sqlstate::UNDEFINED_PSTATEMENT,
        "prepared statement \"%s\" does not exist", name
    )
}

/// `PrepareQuery`.
pub fn prepare_stmt(sql: &str, s: &PrepareStmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    if s.name.is_empty() {
        return Err(error!(
            sqlstate::INVALID_PSTATEMENT_DEFINITION,
            "invalid statement name: must not be empty"
        ));
    }
    let c = cx(ctx, sql);
    let ps = ParseState::new(&c);
    let mut types = Vec::new();
    for t in &s.argtypes {
        types.push(ps.typename_type_id_and_mod(t)?.0);
    }
    let pp = ParseParams {
        types: RefCell::new(types),
        variable: true,
    };
    let (stmt_location, stmt_len) = ctx.session.stmt_span.get();
    let raw = RawStmt {
        stmt: (*s.query).clone(),
        stmt_location,
        stmt_len,
    };
    // planning errors (constant folding) wait for EXECUTE
    let p = crate::prepare_full(sql, &raw, ctx, true, Some(&pp), None, None)?;
    let types = pp.types.into_inner();
    if let Some(i) = types
        .iter()
        .position(|&t| t == 0 || t == crate::exec::typeio::oid::UNKNOWN)
    {
        return Err(error!(
            sqlstate::INDETERMINATE_DATATYPE,
            "could not determine data type of parameter $%d",
            i + 1
        ));
    }
    let p = Rc::new(p);
    let mut e = PreparedStmt::new(
        sql.into(),
        Some(Rc::new(raw)),
        types,
        p.columns().map(<[Column]>::to_vec),
        Some(p.clone()),
    );
    e.from_sql = true;
    e.prepare_time = ctx.dt.stmt_start;
    // (the plan is made at the first EXECUTE, with the settings then)
    let mut map = ctx.session.prepared.borrow_mut();
    if map.contains_key(&s.name) {
        return Err(error!(
            sqlstate::DUPLICATE_PSTATEMENT,
            "prepared statement \"%s\" already exists", &s.name
        ));
    }
    map.insert(s.name.clone(), e);
    Ok(done("PREPARE"))
}

/// `EvaluateParams`: the argument values of EXECUTE, coerced to the
/// statement's parameter types.
fn evaluate_params(
    sql: &str,
    name: &str,
    types: &[Oid],
    args: &[Node],
    ctx: &QueryCtx,
) -> Result<Vec<Option<Datum>>> {
    if types.len() != args.len() {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "wrong number of parameters for prepared statement \"%s\"", name
        )
        .detail(
            "Expected %d parameters but got %d.",
            errors::args![types.len() as i32, args.len() as i32],
        ));
    }
    let c = cx(ctx, sql);
    let mut vals = Vec::new();
    let bare = crate::copy::bare_cx(ctx);
    for (i, (a, &want)) in args.iter().zip(types).enumerate() {
        let mut ps = ParseState::new(&c);
        let e = ps.transform_expr(a)?;
        let given = e.typ();
        let loc = e.location();
        let mut e = c
            .coerce_to_target_type(
                e,
                given,
                want,
                -1,
                CoercionContext::Assignment,
                ast::CoercionForm::ImplicitCast,
                -1,
            )?
            .ok_or_else(|| {
                c.pos(
                    error!(
                        sqlstate::DATATYPE_MISMATCH,
                        "parameter $%d of type %s cannot be coerced to the expected type %s",
                        (i + 1) as i32,
                        c.format_type(given),
                        c.format_type(want)
                    )
                    .hint("You will need to rewrite or cast the expression.", vec![]),
                    loc,
                )
            })?;
        assign_expr_collations(ctx.catalog, &mut e);
        let st = compile(ctx.catalog, &e, &Layout::new())?;
        vals.push(st.eval(&[], &bare, None)?);
    }
    Ok(vals)
}

fn same_result(a: &Option<Vec<Column>>, b: Option<&[Column]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.len() == b.len()
                && a.iter().zip(b).all(|(x, y)| {
                    x.name == y.name
                        && x.type_oid == y.type_oid
                        && x.type_modifier == y.type_modifier
                })
        }
        _ => false,
    }
}

/// `GetCachedPlan` for an EXECUTE: the plan to run and the values of its
/// parameters.
pub fn plan_execute(
    sql: &str,
    e: &ExecuteStmt,
    ctx: &QueryCtx,
) -> Result<(Rc<Prepared>, Vec<Option<Datum>>)> {
    let ent = ctx
        .session
        .prepared
        .borrow()
        .get(&e.name)
        .cloned()
        .ok_or_else(|| does_not_exist(&e.name))?;
    // stock evaluates the arguments only for a statement with parameters
    let vals = if ent.param_types.is_empty() {
        Vec::new()
    } else {
        evaluate_params(sql, &e.name, &ent.param_types, &e.params, ctx)?
    };
    let Some(raw) = ent.stmt.clone().filter(|r| crate::handles(&r.stmt)) else {
        return Err(crate::analyze::not_supported("EXECUTE of this statement"));
    };
    let p = get_cached_plan(&ent, &raw, &vals, ctx)?;
    Ok((p, vals))
}

/// `GetCachedPlan`: a custom plan for parameter values `vals` or the
/// generic one (`choose_custom_plan`), counted.
fn get_cached_plan(
    ent: &PreparedStmt,
    raw: &RawStmt,
    vals: &[Option<Datum>],
    ctx: &QueryCtx,
) -> Result<Rc<Prepared>> {
    let mode = ctx
        .guc
        .guc()
        .get("plan_cache_mode")
        .unwrap_or_else(|| "auto".into());
    // choose_custom_plan
    let custom = !vals.is_empty()
        && match mode.as_str() {
            "force_generic_plan" => false,
            "force_custom_plan" => true,
            _ => ent.cache.custom_plans.get() < 5,
        };
    let pp = ParseParams {
        types: RefCell::new(ent.param_types.clone()),
        variable: false,
    };
    let p = if custom {
        let p = crate::prepare_full(&ent.sql, raw, ctx, false, Some(&pp), Some(vals), None)?;
        ent.cache.custom_plans.set(ent.cache.custom_plans.get() + 1);
        p.generic.set(Some(false));
        Rc::new(p)
    } else {
        let p = generic_plan(ent, raw, &pp, ctx)?;
        p.generic.set(Some(true));
        p
    };
    check_result(ent, &p)?;
    Ok(p)
}

/// `GetCachedPlan`'s generic plan for `ent`: the kept one if the catalogs
/// it uses, the search path and the role it was made for are unchanged
/// (`RevalidateCachedQuery`), once it holds the locks it needs
/// (`CheckCachedPlan`: a lock wait that took up committed DDL starts the
/// statement over, P2-42, which then finds it stale); else a new one.
// matches src/backend/utils/cache/plancache.c GetCachedPlan
fn generic_plan(
    ent: &PreparedStmt,
    raw: &RawStmt,
    pp: &ParseParams,
    ctx: &QueryCtx,
) -> Result<Rc<Prepared>> {
    let cat = catalog_arc(ctx);
    let kept = ent.cache.generic.borrow().clone();
    let p = match (kept, &cat) {
        (Some((c, sp, p)), Some(now))
            if sp == *ctx.search_path && p.rls_valid(ctx) && p.catalog_valid(&c, now) =>
        {
            // CheckCachedPlan's AcquireExecutorLocks
            p.lock(ctx)?;
            *ent.cache.generic.borrow_mut() = Some((now.clone(), sp, p.clone()));
            p
        }
        _ => {
            let p = Rc::new(crate::prepare_full(
                &ent.sql,
                raw,
                ctx,
                false,
                Some(pp),
                None,
                None,
            )?);
            ent.cache.keep(ctx, &p);
            p
        }
    };
    ent.cache
        .generic_plans
        .set(ent.cache.generic_plans.get() + 1);
    Ok(p)
}

/// `RevalidateCachedQuery`'s check of a fixed result: a plan made again
/// returns the columns the statement was described with.
fn check_result(ent: &PreparedStmt, p: &Prepared) -> Result<()> {
    // (a protocol statement whose rows go to a simple Query only says
    // NoData, see `Prepared::rows_simple_only`)
    let simple_only = !ent.from_sql && p.rows_simple_only();
    if !same_result(&ent.result, p.columns().filter(|_| !simple_only)) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cached plan must not change result type"
        ));
    }
    Ok(())
}

/// `exec_bind_message`'s `GetCachedPlan` for a protocol statement the
/// query crate runs with parameter values `vals`.
// ponytail: the first generic plan is Parse's (stock plans at the first
// Bind, with the settings then).
pub fn bind_plan(
    ent: &PreparedStmt,
    vals: &[Option<Datum>],
    ctx: &QueryCtx,
) -> Result<Rc<Prepared>> {
    let raw = ent.stmt.as_ref().expect("planned statement");
    get_cached_plan(ent, raw, vals, ctx)
}

/// `ExecuteQuery`.
pub fn execute_stmt(sql: &str, e: &ExecuteStmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let (p, vals) = plan_execute(sql, e, ctx)?;
    let mut rows = Vec::new();
    let mut notices = p.take_notices();
    let (tag, n) = crate::execute_params(&p, ctx, &vals, &mut |r, n| {
        rows.push(r);
        notices.extend(n);
        Ok(())
    })?;
    notices.extend(n);
    Ok(UtilityResult {
        tag,
        catalog: None,
        notices,
        rows: p.columns().map(|c| (c.to_vec(), rows)),
    })
}

/// `DeallocateQuery`.
pub fn deallocate(s: &ast::DeallocateStmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let mut map = ctx.session.prepared.borrow_mut();
    if s.isall {
        map.clear();
        return Ok(done("DEALLOCATE ALL"));
    }
    let name = s.name.as_deref().unwrap_or("");
    map.remove(name).ok_or_else(|| does_not_exist(name))?;
    Ok(done("DEALLOCATE"))
}

/// Whether [`run`] handles `stmt`.
pub fn handles(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::Prepare(_) | Stmt::Execute(_) | Stmt::Deallocate(_)
    )
}

/// Run PREPARE, EXECUTE or DEALLOCATE.
pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    match stmt {
        Stmt::Prepare(s) => prepare_stmt(sql, s, ctx),
        Stmt::Execute(s) => execute_stmt(sql, s, ctx),
        Stmt::Deallocate(s) => deallocate(s, ctx),
        _ => unreachable!(),
    }
}

/// `pg_prepared_statement()`: name, statement, prepare_time,
/// parameter_types, result_types, from_sql, generic_plans, custom_plans.
pub(crate) fn statements(session: &crate::Session) -> Rows {
    let regtypes = |v: &[Oid]| {
        let items: Vec<Datum> = v.iter().map(|&t| Datum::from_oid(t)).collect();
        catalog::make_array(2206, 1, &items, 4, b'i')
    };
    let rows: Vec<_> = session
        .prepared
        .borrow()
        .iter()
        .map(|(n, e)| {
            Ok(vec![
                Some(Datum::from_bytes(n.as_bytes())),
                Some(Datum::from_bytes(e.sql.as_bytes())),
                Some(Datum::from_i64(e.prepare_time)),
                Some(regtypes(&e.param_types)),
                e.result
                    .as_ref()
                    .map(|c| regtypes(&c.iter().map(|c| c.type_oid).collect::<Vec<_>>())),
                Some(Datum::from_bool(e.from_sql)),
                Some(Datum::from_i64(e.cache.generic_plans.get())),
                Some(Datum::from_i64(e.cache.custom_plans.get())),
            ])
        })
        .collect();
    Box::new(rows.into_iter())
}
