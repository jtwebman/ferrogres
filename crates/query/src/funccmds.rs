//! CREATE [OR REPLACE] FUNCTION/PROCEDURE, ALTER FUNCTION, DROP FUNCTION/
//! PROCEDURE/ROUTINE, CALL and DO: src/backend/commands/functioncmds.c
//! (`CreateFunction`, `interpret_function_parameter_list`,
//! `compute_function_attributes`, `interpret_AS_clause`, `AlterFunction`,
//! `ExecuteCallStmt`), catalog/pg_proc.c (`ProcedureCreate`'s checks and
//! the language validators), parser/parse_func.c `LookupFuncWithArgs`,
//! commands/dropcmds.c and alter.c. The rows are written by
//! `catalog::proc_ddl`; SQL bodies run in [`crate::exec::sqlfunc`].
//!
//! Not here yet: shell types, TRANSFORM, `%TYPE` arguments, ACLs (every
//! check acts as superuser or owner), DROP ... CASCADE of anything but
//! functions. Procedural languages (validator, DO, calls) run through
//! [`crate::extlang`].

use crate::analyze::{Cx, ExprKind, FnParams, ParseState};
use crate::exec::sqlfunc::{add_context, check_retval, result_columns};
use crate::nodes::{Expr, FuncExpr, Query};
use crate::utility::UtilityResult;
use crate::{Column, QueryCtx};
use catalog::{CatalogSnapshot, PgProc, ProcDef, SQL_LANGUAGE_ID};
use errors::{Arg, Msg, PgError, Result, args, error, report, sqlstate};
use parser::ast::{
    self, DefElem, FunctionParameterMode as M, Node, ObjectType, ObjectWithArgs, Stmt, TypeName,
};
use std::sync::Arc;
use storage::Oid;
use types::Datum;

const FUNC_MAX_ARGS: usize = 100;
const INTERNAL_LANGUAGE_ID: Oid = 12;
const C_LANGUAGE_ID: Oid = 13;
const PG_PROC: Oid = 1255;
const VOID: Oid = 2278;
const RECORD: Oid = catalog::pseudo::RECORD;
const RECORDARRAY: Oid = catalog::pseudo::RECORDARRAY;
const INTERNAL: Oid = 2281;

/// Whether `LOAD` has a library by this name: the ones we build in.
pub fn library_loadable(libs: &ext::Libraries, lib: &str) -> bool {
    is_contrib_library(libs, lib)
}

/// Whether the C-language input function of `probin` reports soft errors
/// (`errsave`): the extension API's do unless the library says otherwise.
pub(crate) fn c_input_is_soft(libs: &ext::Libraries, probin: Option<&str>) -> bool {
    probin
        .and_then(|l| libs.hooks(l))
        .is_some_and(|(_, h)| !h.hard_input_errors)
}

/// Whether `probin` names a library linked in on the extension API
/// (crates/ext).
pub(crate) fn is_contrib_library(libs: &ext::Libraries, probin: &str) -> bool {
    libs.library(probin).is_some()
}

/// Symbol `symbol` of the extension-API library `probin` names, for
/// this database.
pub(crate) fn ext_function(
    cat: &CatalogSnapshot,
    probin: &str,
    symbol: &str,
) -> Option<ext::Function> {
    cat.ext_function(probin, symbol)
}

/// The session as an extension sees it (`io` is `None` with no session, as
/// in VACUUM or an index build without one; GUCs read as unset), and the
/// types of the call it is made for.
pub(crate) struct ExtCx<'a, 'b> {
    io: Option<&'a crate::exec::typeio::IoCx<'b>>,
    /// The executor's context, where there is one (an SRF in FROM).
    exec: Option<&'a crate::exec::ExecCx<'b>>,
    argtypes: &'a [Oid],
    rettype: Oid,
    /// The call's input collation.
    collation: Oid,
    funcid: Oid,
    /// The FROM item's column definition list.
    coldefs: &'a [(String, Oid, i32)],
    /// In FROM, the column count of a function returning one record: its
    /// NULL result (a `[None]` row) becomes a row of NULLs.
    null_row: Option<usize>,
    /// The statement a DO block, event trigger or validator runs for
    /// (queries run as its own, [`crate::spi::Spi::from_ctx`]).
    ctx: Option<&'a QueryCtx<'b>>,
    /// The subtransactions the call opened, innermost last.
    subxacts: std::cell::RefCell<Vec<crate::spi::SubXact>>,
    /// [`ext::Cx::cast`]'s compiled casts, by from, to and typmod
    /// (`get_cast_hashentry`; `None`: no work).
    casts: std::cell::RefCell<CastCache>,
    /// The call may end the transaction (a CALL or DO outside a block:
    /// `!CallContext.atomic`).
    nonatomic: bool,
    /// The statement a DO block or validator runs for (CREATE FUNCTION,
    /// DO), for [`ext::Cx::parse_error_transpose`].
    sql: Option<&'a str>,
    /// [`crate::Session::xact_gen`] as the query runner last saw it: a
    /// transaction ended elsewhere (a procedure it called) since when it
    /// differs.
    xact_gen: std::cell::Cell<u64>,
    /// The query runner, made on first use and kept for the call (stock's
    /// SPI connection).
    spi: std::cell::OnceCell<crate::spi::Spi<'b>>,
    /// The error context stack ([`ext::Cx::push_error_context`]),
    /// innermost last.
    error_context: std::cell::RefCell<Vec<std::rc::Rc<ext::lang::ContextFn>>>,
    /// A statement is running ([`ExtCx::running`]): it adds the context
    /// to the notices raised meanwhile.
    in_statement: std::cell::Cell<bool>,
    /// A statement ran since lookups last read the catalogs: they take up
    /// the session's ([`ExtCx::cat`]).
    stale: std::cell::Cell<bool>,
    /// The catalogs lookups see once a statement ran (until then the
    /// call's: a validator's include the function being created).
    now: std::cell::RefCell<Option<Arc<CatalogSnapshot>>>,
}

/// The catalogs lookups see ([`ExtCx::cat`]).
enum CatNow<'b> {
    Call(&'b CatalogSnapshot),
    Now(Arc<CatalogSnapshot>),
}

impl std::ops::Deref for CatNow<'_> {
    type Target = CatalogSnapshot;
    fn deref(&self) -> &CatalogSnapshot {
        match self {
            CatNow::Call(c) => c,
            CatNow::Now(c) => c,
        }
    }
}

type CastCache =
    std::collections::HashMap<(Oid, Oid, i32), Option<std::rc::Rc<crate::exec::expr::ExprState>>>;

/// A kept plan ([`ext::Cx::prepare`], [`ext::Cx::prepare_with`]): planned
/// again when the catalogs it used change.
struct HostPlan {
    sql: String,
    types: Vec<Oid>,
    /// `prepare_with`'s resolver and parse mode.
    resolver: Option<(std::rc::Rc<dyn ext::lang::Resolver>, parser::RawParseMode)>,
    /// Planned for `cursor_tuple_fraction` of the rows
    /// (`CURSOR_OPT_FAST_PLAN`).
    fast: bool,
    /// (an `Rc`: a run keeps its plan while a nested call plans again)
    plan: std::cell::RefCell<std::rc::Rc<crate::spi::SpiPlan>>,
    /// The catalogs the plan was last found good with (first its own).
    valid_for: std::cell::RefCell<Arc<CatalogSnapshot>>,
    /// The current plan's parameter types by id (0: an id not used).
    ids: std::cell::RefCell<Vec<Oid>>,
    /// A simple plan's compiled expression and the transaction
    /// ([`crate::Session::xact_gen`]) it is for (stock's
    /// `expr_simple_state`, made again per transaction).
    simple: std::cell::RefCell<Option<(u64, std::rc::Rc<crate::exec::expr::ExprState>)>>,
}

impl HostPlan {
    /// Plan it (again): a plan and the parameter types by id.
    fn prepare(
        spi: &crate::spi::Spi,
        sql: &str,
        types: &[Oid],
        resolver: Option<&(std::rc::Rc<dyn ext::lang::Resolver>, parser::RawParseMode)>,
        fast: bool,
    ) -> Result<(crate::spi::SpiPlan, Vec<Oid>)> {
        spi.fast_plan.set(fast);
        let r = Self::prepare_inner(spi, sql, types, resolver);
        spi.fast_plan.set(false);
        r
    }

    fn prepare_inner(
        spi: &crate::spi::Spi,
        sql: &str,
        types: &[Oid],
        resolver: Option<&(std::rc::Rc<dyn ext::lang::Resolver>, parser::RawParseMode)>,
    ) -> Result<(crate::spi::SpiPlan, Vec<Oid>)> {
        let Some((r, mode)) = resolver else {
            return Ok((spi.prepare_with_args(sql, types)?, types.to_vec()));
        };
        let hooks = ResolverHooks {
            r: &**r,
            types: Default::default(),
            session: spi.session(),
        };
        let plan = spi
            .prepare(sql, *mode, Some(&hooks))
            .map_err(|e| crate::spi::spi_error_context(e, *mode, sql))?;
        Ok((plan, hooks.types.take()))
    }

    /// The parse mode of its text.
    fn mode(&self) -> parser::RawParseMode {
        (self.resolver.as_ref()).map_or(parser::RawParseMode::Default, |r| r.1)
    }

    /// `_SPI_error_callback` for its statements.
    fn context(&self, e: PgError) -> PgError {
        crate::spi::spi_error_context(e, self.mode(), &self.sql)
    }

    /// A new one, as the extension API has it.
    fn ext_plan(
        sql: &str,
        types: &[Oid],
        resolver: Option<(std::rc::Rc<dyn ext::lang::Resolver>, parser::RawParseMode)>,
        fast: bool,
        plan: crate::spi::SpiPlan,
        ids: Vec<Oid>,
    ) -> ext::lang::Plan {
        let h = std::rc::Rc::new(HostPlan {
            sql: sql.into(),
            types: types.to_vec(),
            resolver,
            fast,
            valid_for: std::cell::RefCell::new(plan.catalog.clone()),
            plan: std::cell::RefCell::new(std::rc::Rc::new(plan)),
            ids: std::cell::RefCell::new(ids.clone()),
            simple: Default::default(),
        });
        describe(&h.plan.borrow(), ids, h.clone())
    }

    /// `plan`'s compiled expression for this transaction, if it is simple.
    fn simple_expr(
        &self,
        spi: &crate::spi::Spi,
    ) -> Result<Option<std::rc::Rc<crate::exec::expr::ExprState>>> {
        let xact = spi.session().xact_gen.get();
        if let Some((x, e)) = &*self.simple.borrow()
            && *x == xact
        {
            return Ok(Some(e.clone()));
        }
        let e = crate::spi::Spi::simple_expr(&self.plan.borrow())?.map(std::rc::Rc::new);
        *self.simple.borrow_mut() = e.clone().map(|e| (xact, e));
        Ok(e)
    }

    /// The parameter values of a run: by value (counted), or fetched for
    /// the ids the plan uses.
    // ponytail: fetched up front, not as the executor reaches each one (a
    // CASE branch not taken still fetches); lazy needs ExecCx to call back
    fn values(
        &self,
        plan: &ext::lang::Plan,
        params: ext::lang::Params,
    ) -> Result<Vec<Option<Datum>>> {
        match params {
            ext::lang::Params::Values(v) => {
                check_param_count(self, plan, v)?;
                Ok(ext::host::host_opt_datums(v.to_vec()))
            }
            ext::lang::Params::Fetch(f) => (self.ids.borrow().iter().enumerate())
                .map(|(i, &t)| match t {
                    0 => Ok(None),
                    _ => ext::host::host_result(f(i + 1)).map(|d| d.map(ext::host::host_datum)),
                })
                .collect(),
        }
    }
}

/// What `p` is, as the extension API has it (`host`: its handle).
fn describe(
    p: &crate::spi::SpiPlan,
    types: Vec<Oid>,
    host: std::rc::Rc<dyn std::any::Any>,
) -> ext::lang::Plan {
    use crate::nodes::{CmdType, ParamKind};
    use crate::spi::SpiStmt;
    use ext::lang::PlanKind as K;
    let kind = match p.stmts.last() {
        Some(SpiStmt::Planned { query, .. }) => match query.command_type {
            CmdType::Select => K::Select,
            CmdType::Insert => K::Insert,
            CmdType::Update => K::Update,
            CmdType::Delete => K::Delete,
            CmdType::Merge => K::Merge,
        },
        Some(SpiStmt::Utility(raw)) if matches!(raw.stmt, Stmt::Transaction(_)) => K::Transaction,
        Some(SpiStmt::Call { func, outargs, .. }) => K::Call {
            proc: func.funcid,
            out_args: (outargs.iter())
                .map(|e| match e {
                    Expr::Param(p) if p.paramkind == ParamKind::Extern => Some(p.paramid),
                    _ => None,
                })
                .collect(),
        },
        _ => K::Utility,
    };
    let columns = p.columns().map(|c| c.iter().map(ext_column).collect());
    let (returns_tuples, tag, simple) = (p.returns_tuples(), p.tag(), p.is_simple());
    let mut plan = ext::host::plan(types, columns, host);
    (plan.kind, plan.tag, plan.simple) = (kind, tag, simple);
    plan.returns_tuples = returns_tuples;
    plan
}

/// The analyzer's context for catalog lookups with `io`'s search path.
pub(crate) fn analyze_cx<'c>(io: &'c crate::exec::typeio::IoCx) -> Cx<'c> {
    Cx {
        cat: io.cat,
        sp: io.sp,
        sql: "",
        dt: io.dt,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    }
}

/// `RangeVarGetRelid(makeRangeVarFromNameList(names), NoLock, false)`.
fn range_var_relid(io: &crate::exec::typeio::IoCx, names: &[&str]) -> Result<Oid> {
    let (catname, schema, rel) = match *names {
        [r] => (None, None, r),
        [s, r] => (None, Some(s), r),
        [c, s, r] => (Some(c), Some(s), r),
        _ => {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "improper qualified name (too many dotted names): %s",
                names.join(".")
            ));
        }
    };
    Ok(io
        .cat
        .range_var_get_relid(io.sp, catname, schema, rel, false)?
        .expect("missing_ok is false"))
}

/// An [`ext::lang::Resolver`] as the analyzer's hooks; the parameter types
/// it handed out, by id.
struct ResolverHooks<'r> {
    r: &'r dyn ext::lang::Resolver,
    types: std::cell::RefCell<Vec<Oid>>,
    session: &'r crate::Session,
}

/// Plain `$n` parameters plus the transition tables of the trigger call
/// running (`SPI_register_trigger_data` makes them visible to every query
/// the trigger function runs).
pub(crate) struct EnrParams<'r>(
    pub(crate) &'r crate::analyze::ParseParams,
    pub(crate) &'r crate::Session,
);

impl crate::analyze::ParamHooks for EnrParams<'_> {
    fn post_column_ref(
        &self,
        cx: &crate::analyze::Cx,
        cref: &ast::ColumnRef,
        found: Option<&Expr>,
    ) -> Result<Option<Expr>> {
        self.0.post_column_ref(cx, cref, found)
    }
    fn param_ref(
        &self,
        cx: &crate::analyze::Cx,
        number: i32,
        location: i32,
    ) -> Result<Option<Expr>> {
        self.0.param_ref(cx, number, location)
    }
    fn coerce_param(
        &self,
        cx: &crate::analyze::Cx,
        param: &crate::nodes::Param,
        target: Oid,
        typmod: i32,
        location: i32,
    ) -> Result<Option<Expr>> {
        self.0.coerce_param(cx, param, target, typmod, location)
    }
    fn enr(&self, name: &str) -> Option<Vec<(String, Oid, i32)>> {
        self.1.enr_cols(name)
    }
}

impl ResolverHooks<'_> {
    /// `make_datum_param`.
    fn param(
        &self,
        cx: &Cx,
        p: ext::Result<Option<ext::lang::ParamRef>>,
        location: i32,
    ) -> Result<Option<Expr>> {
        // (position 0: the error points at nothing)
        let p = ext::host::host_result(p).map_err(|mut e| match e.position {
            Some(0) => {
                e.position = None;
                e
            }
            _ => cx.pos(e, location),
        })?;
        let Some(p) = p.filter(|p| p.id > 0) else {
            return Ok(None);
        };
        let mut types = self.types.borrow_mut();
        if types.len() < p.id {
            types.resize(p.id, 0);
        }
        types[p.id - 1] = p.typid;
        Ok(Some(Expr::Param(crate::nodes::Param {
            paramkind: crate::nodes::ParamKind::Extern,
            paramid: p.id,
            paramtype: p.typid,
            paramtypmod: p.typmod,
            paramcollid: match p.collation {
                0 => cx.cat.typ(p.typid).map_or(0, |t| t.typcollation),
                c => c,
            },
            location: crate::nodes::Loc(location),
        })))
    }
}

fn names(cref: &ast::ColumnRef) -> Vec<Option<&str>> {
    (cref.fields.iter())
        .map(|f| match f {
            ast::ColumnField::String(s) => Some(s.as_str()),
            ast::ColumnField::AStar => None,
        })
        .collect()
}

impl crate::analyze::ParamHooks for ResolverHooks<'_> {
    fn pre_column_ref(&self, cx: &Cx, cref: &ast::ColumnRef) -> Result<Option<Expr>> {
        let p = self.r.pre_column_ref(&names(cref));
        self.param(cx, p, cref.location)
    }

    fn post_column_ref(
        &self,
        cx: &Cx,
        cref: &ast::ColumnRef,
        found: Option<&Expr>,
    ) -> Result<Option<Expr>> {
        let p = self.r.post_column_ref(&names(cref), found.is_some());
        self.param(cx, p, cref.location)
    }

    fn param_ref(&self, cx: &Cx, number: i32, location: i32) -> Result<Option<Expr>> {
        self.param(cx, self.r.param_ref(number), location)
    }

    fn enr(&self, name: &str) -> Option<Vec<(String, Oid, i32)>> {
        let Some(cols) = self.r.transition_table(name) else {
            return self.session.enr_cols(name);
        };
        Some(
            cols.into_iter()
                .map(|c| (c.name, c.typid, c.typmod))
                .collect(),
        )
    }
}

impl<'a, 'b> ExtCx<'a, 'b> {
    pub fn new(io: Option<&'a crate::exec::typeio::IoCx<'b>>) -> Self {
        ExtCx {
            io,
            exec: None,
            argtypes: &[],
            rettype: 0,
            collation: 0,
            funcid: 0,
            coldefs: &[],
            null_row: None,
            ctx: None,
            subxacts: Default::default(),
            casts: Default::default(),
            nonatomic: false,
            sql: None,
            xact_gen: std::cell::Cell::new(
                io.and_then(|io| io.env)
                    .map_or(0, |e| e.session.xact_gen.get()),
            ),
            spi: Default::default(),
            error_context: Default::default(),
            in_statement: Default::default(),
            stale: Default::default(),
            now: Default::default(),
        }
    }

    /// The call may end the transaction (`!atomic`).
    pub fn set_nonatomic(&mut self, nonatomic: bool) {
        self.nonatomic = nonatomic;
    }

    /// The statement the DO block or validated function came in.
    pub fn set_sql(&mut self, sql: &'a str) {
        self.sql = Some(sql);
    }

    /// For a call of function `funcid` in a procedural language on the
    /// extension API, from the executor.
    pub fn language(
        cx: &'a crate::exec::ExecCx<'b>,
        funcid: Oid,
        argtypes: &'a [Oid],
        rettype: Oid,
    ) -> Self {
        ExtCx {
            exec: Some(cx),
            funcid,
            ..ExtCx::call(&cx.io, argtypes, rettype)
        }
    }

    /// For a statement of the session (a DO block, an event trigger
    /// function `funcid`, a validator of `funcid`).
    pub fn statement(
        ctx: &'a QueryCtx<'b>,
        io: &'a crate::exec::typeio::IoCx<'b>,
        funcid: Oid,
    ) -> Self {
        ExtCx {
            ctx: Some(ctx),
            funcid,
            ..ExtCx::new(Some(io))
        }
    }

    pub fn set_rettype(&mut self, rettype: Oid) {
        self.rettype = rettype;
    }

    pub fn set_collation(&mut self, collation: Oid) {
        self.collation = collation;
    }

    /// The FROM item's column definition list (`get_call_result_type`).
    pub fn set_coldefs(&mut self, coldefs: &'a [(String, Oid, i32)]) {
        self.coldefs = coldefs;
    }

    /// Roll back the subtransactions the call left open (innermost first).
    pub fn end_subxacts(&self) -> Result<()> {
        let open = std::mem::take(&mut *self.subxacts.borrow_mut());
        if open.is_empty() {
            return Ok(());
        }
        let spi = self.spi(false)?;
        for s in open.into_iter().rev() {
            spi.rollback_subxact(s)?;
        }
        Ok(())
    }

    /// The innermost open subtransaction, which `s` must be.
    fn pop_subxact(&self, s: ext::lang::SubXact) -> Result<crate::spi::SubXact> {
        let level = ext::host::subxact_level(s) as usize;
        let mut open = self.subxacts.borrow_mut();
        if level == 0 || level != open.len() {
            return Err(error!(
                sqlstate::INVALID_TRANSACTION_STATE,
                "subtransaction is not the innermost one"
            ));
        }
        Ok(open.pop().unwrap())
    }

    /// `plan`'s statement, planned again if the catalogs it used changed:
    /// first locking its relations, which takes up the catalogs committed
    /// meanwhile (a simple expression has none, `CachedPlanIsSimplyValid`).
    // matches src/backend/utils/cache/plancache.c RevalidateCachedQuery
    fn current_plan<'p>(
        &self,
        spi: &crate::spi::Spi,
        plan: &'p ext::lang::Plan,
    ) -> Result<&'p HostPlan> {
        let h = host_plan(plan)?;
        let good = {
            let then = h.valid_for.borrow();
            spi.recheck(&h.plan.borrow(), &then)?
        };
        match good {
            Some(now) => {
                if !Arc::ptr_eq(&now, &h.valid_for.borrow()) {
                    *h.valid_for.borrow_mut() = now;
                }
            }
            None => {
                let (p, ids) =
                    HostPlan::prepare(spi, &h.sql, &h.types, h.resolver.as_ref(), h.fast)?;
                *h.valid_for.borrow_mut() = p.catalog.clone();
                *h.plan.borrow_mut() = std::rc::Rc::new(p);
                *h.ids.borrow_mut() = ids;
                *h.simple.borrow_mut() = None;
            }
        }
        Ok(h)
    }

    /// For a call of a function with these argument and result types.
    pub fn call(io: &'a crate::exec::typeio::IoCx<'b>, argtypes: &'a [Oid], rettype: Oid) -> Self {
        ExtCx {
            argtypes,
            rettype,
            ..ExtCx::new(Some(io))
        }
    }

    /// The call is of function `funcid` (its SECURITY DEFINER owner).
    pub fn for_func(self, funcid: Oid) -> Self {
        ExtCx { funcid, ..self }
    }

    /// For a set-returning call `call` the executor runs.
    pub fn set_call(cx: &'a crate::exec::ExecCx<'b>, call: &'a crate::exec::expr::SetCall) -> Self {
        ExtCx {
            exec: Some(cx),
            funcid: call.funcid,
            coldefs: &call.coldefs,
            null_row: call.null_row.filter(|_| !call.scalar),
            ..ExtCx::call(&cx.io, &call.argtypes, call.rettype)
        }
    }

    /// For a call with the executor's context (a trigger function).
    pub fn exec(cx: &'a crate::exec::ExecCx<'b>) -> Self {
        ExtCx {
            exec: Some(cx),
            ..ExtCx::new(Some(&cx.io))
        }
    }

    /// The query runner for a statement: the executor's snapshot where
    /// there is one, else (read-only only) the transaction's. Made once
    /// per call (stock's SPI connection); a transaction ended elsewhere
    /// (by a procedure it called) has it go on in the next one.
    fn spi(&self, read_only: bool) -> Result<&crate::spi::Spi<'b>> {
        use crate::spi::Spi;
        let none = || {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        };
        if !read_only && self.ctx.is_none() && self.exec.is_none() {
            return Err(none());
        }
        let s = match self.spi.get() {
            Some(s) => s,
            None => {
                let s = match (self.ctx, self.exec) {
                    (Some(ctx), _) => Spi::from_ctx(ctx),
                    (None, Some(cx)) => Spi::from_exec(cx, read_only).ok_or_else(none)?,
                    (None, None) => Spi::from_io(self.io()?).ok_or_else(none)?,
                };
                self.spi.get_or_init(|| s)
            }
        };
        s.readonly_func.set(read_only);
        s.next_statement();
        let g = s.session().xact_gen.get();
        if g != self.xact_gen.get() {
            s.refresh_settings();
            s.resume(&(s.xact.snapshot(), true, s.xact_snapshot.get()));
            self.xact_gen.set(g);
        }
        Ok(s)
    }

    /// The catalogs lookups see: the call's until it ran a statement,
    /// then the session's as the statements left them (stock's syscache
    /// after `CommandCounterIncrement`).
    fn cat(&self) -> Result<CatNow<'b>> {
        let io = self.io()?;
        if self.stale.take()
            && let Some(c) = io.current_catalog()
        {
            *self.now.borrow_mut() = Some(c);
        }
        Ok(match &*self.now.borrow() {
            Some(c) => CatNow::Now(c.clone()),
            None => CatNow::Call(io.cat),
        })
    }

    /// `f` with the call's [`crate::exec::typeio::IoCx`] for lookups: the
    /// catalogs of [`Self::cat`], the search path its statements left.
    fn lookup<T>(&self, f: impl FnOnce(&crate::exec::typeio::IoCx) -> Result<T>) -> Result<T> {
        let cat = self.cat()?;
        f(&self.io_on(&cat)?)
    }

    /// The call's [`crate::exec::typeio::IoCx`] over `cat` ([`Self::cat`]),
    /// with the search path its statements left.
    fn io_on<'c>(&'c self, cat: &'c CatalogSnapshot) -> Result<crate::exec::typeio::IoCx<'c>> {
        let io = self.io()?;
        Ok(crate::exec::typeio::IoCx {
            cat,
            sp: self.spi.get().map_or(io.sp, |s| s.sp()),
            cfg: io.cfg,
            dt: io.dt,
            env: io.env,
        })
    }

    /// `e` through the error context stack, innermost first.
    fn context(&self, e: ext::Error) -> ext::Error {
        let stack = self.error_context.borrow().clone();
        stack.iter().rev().fold(e, |e, f| f(e))
    }

    /// `r` for the extension, an error through the error context stack.
    fn ctx<T>(&self, r: Result<T>) -> ext::Result<T> {
        ext::host::result(r).map_err(|e| self.context(e))
    }

    /// Run `f`, which runs statements (`sql`: their parse mode and text,
    /// for `_SPI_error_callback`'s line): lookups after it see what they
    /// did, and its error and the notices raised meanwhile get the
    /// context.
    fn running<T>(
        &self,
        sql: Option<(parser::RawParseMode, &str)>,
        f: impl FnOnce() -> Result<T>,
    ) -> ext::Result<T> {
        self.ctx(self.running_raw(sql, f))
    }

    /// [`Self::running`] with the error as it is (no context stack).
    fn running_raw<T>(
        &self,
        sql: Option<(parser::RawParseMode, &str)>,
        f: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let session = self.io.and_then(|io| io.env).map(|e| e.session);
        let mark = session.map(|s| s.notices.borrow().len());
        let outer = self.in_statement.replace(true);
        let r = f();
        self.in_statement.set(outer);
        self.stale.set(true);
        if let (Some(s), Some(mark)) = (session, mark)
            && !outer
            && (sql.is_some() || !self.error_context.borrow().is_empty())
            && s.notices.borrow().len() > mark
        {
            let raised: Vec<PgError> = s.notices.borrow_mut().drain(mark..).collect();
            let raised: Vec<PgError> = (raised.into_iter())
                .map(|e| {
                    let e = match sql {
                        Some((mode, sql)) => crate::spi::spi_error_context(e, mode, sql),
                        None => e,
                    };
                    if self.error_context.borrow().is_empty() {
                        return e;
                    }
                    ext::host::host_error(self.context(ext::host::error(e)))
                })
                .collect();
            s.notices.borrow_mut().extend(raised);
        }
        r
    }

    /// The executor's context (a foreign scan, ANALYZE's sampling).
    fn exec_cx(&self) -> Result<&crate::exec::ExecCx<'b>> {
        self.exec.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        })
    }

    fn io(&self) -> Result<&crate::exec::typeio::IoCx<'b>> {
        self.io.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        })
    }

    fn session_guc(&self) -> Result<Option<std::cell::RefMut<'_, guc::Guc>>> {
        let Some(io) = self.io else { return Ok(None) };
        let env = io.env.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        })?;
        Ok(Some(env.guc.guc()))
    }

    /// The columns of `typ` for a [`ext::Record`] with the typmods the
    /// catalog knows (`record`: none).
    fn columns(
        &self,
        io: &crate::exec::typeio::IoCx,
        typ: Oid,
        desc: &[storage::heap::Attr],
    ) -> Vec<ext::Column> {
        let mods: Vec<i32> = match io.cat.typ(typ) {
            Some(t) if t.typrelid != 0 => io
                .cat
                .columns(t.typrelid)
                .iter()
                .map(|a| a.atttypmod)
                .collect(),
            _ => Vec::new(),
        };
        desc.iter()
            .enumerate()
            .map(|(i, a)| ext::Column {
                name: a.name.clone(),
                typid: a.typid,
                typmod: mods.get(i).copied().unwrap_or(-1),
            })
            .collect()
    }
}

/// The extension API's session handle.
impl ext::Cx for ExtCx<'_, '_> {
    fn guc(&self, name: &str) -> ext::Result<Option<String>> {
        // parse analysis has no session: the snapshot in the DateTimeConfig
        if let Some(io) = self.io.filter(|io| io.env.is_none()) {
            let c = &io.dt.custom_gucs;
            return Ok(c
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.clone()));
        }
        ext::host::result(self.session_guc().map(|g| g.and_then(|g| g.get(name))))
    }

    fn set_guc(&self, name: &str, value: &str) -> ext::Result<()> {
        ext::host::result((|| {
            let Some(mut g) = self.session_guc()? else {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "function needs a session but has none"
                ));
            };
            g.set(
                name,
                Some(value),
                guc::Context::Userset,
                guc::Source::Session,
                guc::Action::Set,
            )?;
            Ok(())
        })())
    }

    fn notice(&self, notice: ext::Error) {
        if let Some(env) = self.io.and_then(|io| io.env) {
            // (in a statement: it adds the context when it ends)
            let notice = match self.in_statement.get() {
                true => notice,
                false => self.context(notice),
            };
            (env.session.notices.borrow_mut()).push(ext::host::host_error(notice));
        }
    }

    fn push_error_context(
        &self,
        callback: std::rc::Rc<ext::lang::ContextFn>,
    ) -> ext::lang::ErrorContext {
        let mut stack = self.error_context.borrow_mut();
        stack.push(callback);
        ext::host::error_context(stack.len() - 1)
    }

    fn pop_error_context(&self, c: ext::lang::ErrorContext) {
        let depth = ext::host::error_context_depth(c);
        self.error_context.borrow_mut().truncate(depth);
    }

    fn arg_type(&self, n: usize) -> Oid {
        self.argtypes.get(n).copied().unwrap_or(0)
    }

    fn result_type(&self) -> Oid {
        self.rettype
    }

    fn input_collation(&self) -> Oid {
        self.collation
    }

    fn is_rowtype(&self, typ: Oid) -> bool {
        self.lookup(|io| {
            let base = io.cat.base_type(typ);
            Ok(base == catalog::pseudo::RECORD
                || io.cat.typ(base).is_some_and(|t| t.typtype == b'c'))
        })
        .unwrap_or(false)
    }

    fn deform(&self, d: &ext::Datum) -> ext::Result<ext::Record> {
        use catalog::record::{Mismatch, RowDesc, deform_mode, lookup_rowtype};
        self.ctx(self.lookup(|io| {
            // the row type as the session's catalogs have it now, like
            // `deform_io`: a datum made before an ALTER TYPE earlier in the
            // statement must fail the version check (rowtypes_alter)
            let now = io.current_catalog();
            let cat = now.as_deref().unwrap_or(io.cat);
            let mode = io.env.as_ref().map_or(Mismatch::Error, |env| {
                Mismatch::from_guc(env.guc.guc().get("composite_type_mismatch").as_deref())
            });
            let versions = std::cell::RefCell::new(Vec::new());
            let (r, warning) = deform_mode(
                &ext::host::host_datum(d.clone()),
                &|t, m| {
                    let rd = lookup_rowtype(cat, t, m)?;
                    versions.replace(rd.versions.clone());
                    Ok(rd)
                },
                mode,
            )?;
            if let (Some(w), Some(env)) = (warning, io.env.as_ref()) {
                env.session.notices.borrow_mut().push(w);
            }
            let cols = self.columns(io, r.typid, &r.desc);
            let vals = ext::host::opt_datums(&r.vals);
            let desc = RowDesc {
                attrs: r.desc,
                versions: versions.into_inner(),
            };
            Ok(ext::host::record(r.typid, cols, vals, Arc::new(desc)))
        }))
    }

    fn null_record(&self, typ: Oid) -> ext::Result<ext::Record> {
        self.ctx(self.lookup(|io| {
            let t = io.cat.base_type(typ);
            let desc = catalog::record::row_desc(io.cat, t)?;
            let cols = self.columns(io, t, &desc.attrs);
            let vals = vec![None; desc.attrs.len()];
            Ok(ext::host::record(t, cols, vals, Arc::new(desc)))
        }))
    }

    fn anonymous_record(&self, columns: Vec<ext::Column>) -> ext::Result<ext::Record> {
        self.ctx(self.lookup(|io| {
            let attrs = (columns.iter())
                .map(|c| storage::heap::Attr {
                    name: c.name.clone(),
                    ..catalog::record::attr_of_type(io.cat, c.typid)
                })
                .collect();
            let desc = catalog::record::RowDesc {
                attrs,
                versions: Vec::new(),
            };
            let vals = vec![None; columns.len()];
            Ok(ext::host::record(
                catalog::pseudo::RECORD,
                columns,
                vals,
                Arc::new(desc),
            ))
        }))
    }

    fn form(&self, rec: &ext::Record) -> ext::Result<ext::Datum> {
        use catalog::record::{form, form_as};
        self.ctx(self.lookup(|io| {
            let desc = record_desc(rec)?;
            let vals = ext::host::host_opt_datums(rec.values.clone());
            match io.cat.base_type(rec.typid) {
                catalog::pseudo::RECORD => {
                    form_as(io.cat, catalog::pseudo::RECORD, &desc.attrs, &vals)
                }
                t => form(&desc.stamp(t), &desc.attrs, &vals),
            }
        }))
        .map(|d| ext::host::datum(&d))
    }

    fn deform_like(
        &self,
        d: &ext::Datum,
        like: &ext::Record,
    ) -> ext::Result<Vec<Option<ext::Datum>>> {
        self.ctx((|| {
            let desc = record_desc(like)?;
            let d = ext::host::host_datum(d.clone());
            let r = catalog::record::deform_with(&d, &|_, _| Ok(desc.clone()))?;
            Ok(ext::host::opt_datums(&r.vals))
        })())
    }

    fn records_compatible(&self, src: &ext::Record, dst: &ext::Record) -> bool {
        match (record_desc(src), record_desc(dst)) {
            (Ok(s), Ok(d)) => {
                (src.typid != catalog::pseudo::RECORD && s.same_version(d)) || s.compatible_with(d)
            }
            _ => false,
        }
    }

    fn published(&self, names: &[String], relid: Oid) -> ext::Result<ext::decoding::Published> {
        self.ctx(self.lookup(|io| crate::exec::logicalrep::published(io.cat, names, relid)))
    }

    fn row_filter(
        &self,
        relid: Oid,
        filters: &[String],
        row: &[ext::decoding::Value],
    ) -> ext::Result<bool> {
        self.ctx(self.lookup(|io| crate::exec::logicalrep::row_filter(io, relid, filters, row)))
    }

    fn decoding_relation(&self, relid: Oid) -> ext::Result<ext::decoding::Relation> {
        self.ctx(self.lookup(|io| {
            crate::exec::logicalfuncs::relation(io.cat, relid).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not open relation with OID %u", relid
                )
            })
        }))
    }

    fn origin_name(&self, id: u16) -> ext::Result<Option<String>> {
        self.ctx(self.lookup(|io| {
            let env = io.env.ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "function needs a session but has none"
                )
            })?;
            Ok((io.cat.replication_origins(env.xact)?.into_iter())
                .find(|o| o.0 == id as u32)
                .map(|o| o.1))
        }))
    }

    fn type_send(&self, typ: Oid, d: &ext::Datum) -> ext::Result<Option<Vec<u8>>> {
        let d = ext::host::host_datum(d.clone());
        self.ctx(self.lookup(|io| {
            if io.cat.typ(typ).is_none_or(|t| t.typsend == 0) {
                return Ok(None);
            }
            crate::copy::bin_send(io, typ, &d).map(Some)
        }))
    }

    fn type_output(&self, typ: Oid, d: &ext::Datum) -> ext::Result<String> {
        let d = ext::host::host_datum(d.clone());
        self.ctx(self.lookup(|io| crate::exec::typeio::output(io, typ, &d)))
    }

    fn type_input(&self, typ: Oid, s: &str, typmod: i32) -> ext::Result<ext::Datum> {
        self.ctx(self.lookup(|io| crate::exec::typeio::input(io, typ, s, typmod)))
            .map(|d| ext::host::datum(&d))
    }

    fn type_input_under(
        &self,
        typ: Oid,
        s: &str,
        typmod: i32,
        settings: &[(&str, &str)],
    ) -> ext::Result<ext::Datum> {
        self.ctx(self.lookup(|io| {
            let mut dt = io.dt.clone();
            for (name, v) in settings {
                if name.eq_ignore_ascii_case("DateStyle") {
                    if let Ok((st, o, _)) = types::datetime::check_datestyle(
                        v,
                        (io.dt.date_style, io.dt.date_order),
                        "ISO, MDY",
                    ) {
                        dt.date_style = st;
                        dt.date_order = o;
                    }
                } else if name.eq_ignore_ascii_case("IntervalStyle")
                    && let Some(i) = types::datetime::interval_style(v)
                {
                    dt.interval_style = i;
                }
            }
            let under = crate::exec::typeio::IoCx {
                cat: io.cat,
                sp: io.sp,
                cfg: io.cfg,
                dt: &dt,
                env: io.env,
            };
            crate::exec::typeio::input(&under, typ, s, typmod)
        }))
        .map(|d| ext::host::datum(&d))
    }

    fn type_input_null(&self, typ: Oid) -> ext::Result<()> {
        self.ctx(self.lookup(|io| crate::exec::typeio::input_null(io, typ)))
    }

    fn check_domain(&self, typ: Oid, v: Option<ext::Datum>) -> ext::Result<()> {
        let v = v.map(ext::host::host_datum);
        self.ctx(self.lookup(|io| crate::exec::expr::domain_check(io, typ, v)))
    }

    fn format_type(&self, typ: Oid, typmod: i32) -> String {
        self.lookup(|io| {
            Ok(crate::analyze::format_type_with_typemod(
                &analyze_cx(io),
                typ,
                typmod,
            ))
        })
        .unwrap_or_else(|_| "???".into())
    }

    fn format_type_be(&self, typ: Oid) -> String {
        self.lookup(|io| Ok(crate::analyze::format_type_be(io.cat, io.sp, typ)))
            .unwrap_or_else(|_| "???".into())
    }

    fn format_procedure(&self, oid: Oid) -> String {
        self.lookup(|io| Ok(format_procedure(&analyze_cx(io), oid)))
            .unwrap_or_else(|_| oid.to_string())
    }

    fn proc(&self, oid: Oid) -> ext::Result<ext::lang::Proc> {
        self.ctx(self.lookup(|io| {
            let p = io.cat.proc(oid).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for function %u", oid
                )
            })?;
            Ok(crate::extlang::proc_view(io.cat, p))
        }))
    }

    fn parse_type(&self, name: &str) -> ext::Result<(Oid, i32)> {
        // matches src/backend/parser/parse_type.c typeStringToTypeName
        let tn = parser::raw_parse_type_name(name, Default::default()).map_err(|e| {
            let e = ext::host::error(e).context("invalid type name \"%s\"", ext::args![name]);
            self.context(e)
        })?;
        // typenameTypeIdAndMod without a ParseState: no position
        let r =
            self.lookup(|io| crate::analyze::type_name_type_id_and_mod(io.cat, io.sp, name, &tn));
        self.ctx(r.map_err(|mut e| {
            e.position = None;
            e
        }))
    }

    fn column_type(&self, relation: &[&str], column: &str) -> ext::Result<(Oid, i32, Oid)> {
        // matches src/pl/plpgsql/src/pl_comp.c plpgsql_parse_cwordtype
        self.ctx(self.lookup(|io| {
            let relid = range_var_relid(io, relation)?;
            let a = (io.cat.attribute_by_name(relid, column))
                .filter(|a| !a.attisdropped)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "column \"%s\" of relation \"%s\" does not exist",
                        column,
                        relation.last().copied().unwrap_or_default()
                    )
                })?;
            Ok((a.atttypid, a.atttypmod, a.attcollation))
        }))
    }

    fn relation_rowtype(&self, relation: &[&str]) -> ext::Result<Oid> {
        // matches src/pl/plpgsql/src/pl_comp.c plpgsql_parse_wordrowtype,
        // plpgsql_parse_cwordrowtype
        self.ctx(self.lookup(|io| {
            let relid = match relation {
                [name] => io.cat.relname_get_relid(io.sp, name).ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_TABLE,
                        "relation \"%s\" does not exist", *name
                    )
                })?,
                _ => range_var_relid(io, relation)?,
            };
            match io.cat.rel(relid).map_or(0, |r| r.reltype) {
                0 => Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "relation \"%s\" does not have a composite type",
                    relation.last().copied().unwrap_or_default()
                )),
                t => Ok(t),
            }
        }))
    }

    fn collation_oid(&self, names: &[&str]) -> ext::Result<Oid> {
        // matches src/backend/catalog/namespace.c get_collation_oid
        self.ctx(self.lookup(|io| {
            let (nsps, name) = match *names {
                [n] => {
                    let mut v = io.sp.path.clone();
                    v.push(catalog::PG_CATALOG_NAMESPACE);
                    (v, n)
                }
                [s, n] => (
                    vec![(io.cat.lookup_explicit_namespace(io.sp, s, false)?).unwrap_or(0)],
                    n,
                ),
                _ => (Vec::new(), names.last().copied().unwrap_or_default()),
            };
            for nsp in nsps {
                for enc in [6, -1] {
                    if let Some(c) = io.cat.collation_by_name(name, enc, nsp) {
                        return Ok(c.oid);
                    }
                }
            }
            Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "collation \"%s\" for encoding \"%s\" does not exist",
                names.join("."),
                "UTF8"
            ))
        }))
    }

    fn type_info(&self, typ: Oid) -> ext::Result<ext::lang::TypeInfo> {
        self.ctx(self.lookup(|io| {
            let cat = io.cat;
            let t = cat.typ(typ).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for type %u", typ
                )
            })?;
            Ok(ext::lang::TypeInfo {
                name: t.typname.clone(),
                namespace: (cat.namespace(t.typnamespace))
                    .map_or(String::new(), |n| n.nspname.clone()),
                typtype: t.typtype,
                len: t.typlen,
                byval: t.typbyval,
                storage: t.typstorage,
                align: t.typalign,
                delim: t.typdelim,
                defined: t.typisdefined,
                collation: t.typcollation,
                base: cat.base_type(typ),
                relid: t.typrelid,
                element: cat.element_type(typ),
                array: t.typarray,
                range_subtype: cat.get_range_subtype(typ),
                multirange_range: cat.get_multirange_range(typ),
            })
        }))
    }

    fn type_columns(&self, typ: Oid) -> ext::Result<Vec<ext::lang::Attribute>> {
        self.ctx(self.lookup(|io| {
            let base = io.cat.base_type(typ);
            let relid = io.cat.typ(base).map_or(0, |t| t.typrelid);
            if relid == 0 {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "type %s is not composite",
                    crate::analyze::format_type_be(io.cat, io.sp, typ)
                ));
            }
            Ok((io.cat.columns(relid).iter())
                .map(|a| ext::lang::Attribute {
                    name: a.attname.clone(),
                    typid: a.atttypid,
                    typmod: a.atttypmod,
                    collation: a.attcollation,
                    dropped: a.attisdropped,
                })
                .collect())
        }))
    }

    fn parse_error_transpose(&self, mut e: ext::Error, source: &str) -> ext::Error {
        // matches src/backend/catalog/pg_proc.c function_parse_error_transpose
        let Some(orig) = (e.position.filter(|&p| p > 0)).or(e.internal_position.filter(|&p| p > 0))
        else {
            return e;
        };
        match self.sql.and_then(|sql| transpose(sql, source, orig)) {
            Some(p) => (e.position, e.internal_position, e.internal_query) = (Some(p), None, None),
            None => {
                e.position = None;
                e.internal_position = Some(orig);
                e.internal_query = Some(source.into());
            }
        }
        e
    }

    fn is_binary_coercible(&self, src: Oid, target: Oid) -> bool {
        self.lookup(|io| Ok(io.cat.is_binary_coercible(src, target)))
            .unwrap_or(src == target)
    }

    fn result_columns(&self) -> ext::Result<Vec<ext::Column>> {
        let col = |(name, typid, typmod)| ext::Column {
            name,
            typid,
            typmod,
        };
        if !self.coldefs.is_empty() {
            return Ok(self.coldefs.iter().cloned().map(col).collect());
        }
        let cat = ext::host::result(self.io())?.cat;
        if let Some(cols) = cat
            .proc(self.funcid)
            .and_then(|p| result_columns(cat, p, self.rettype))
        {
            return Ok(cols
                .into_iter()
                .flatten()
                .map(|(t, m)| col((String::new(), t, m)))
                .collect());
        }
        if self.rettype == RECORD {
            return Err(ext::error!(
                ext::sqlstate::FEATURE_NOT_SUPPORTED,
                "function returning record called in context that cannot accept type record"
            ));
        }
        Err(ext::error!(
            ext::sqlstate::DATATYPE_MISMATCH,
            "return type must be a row type"
        ))
    }

    fn ts_dict_oid(&self, name: &str) -> ext::Result<Oid> {
        ext::host::result((|| {
            let io = self.io()?;
            io.cat.ts_dict_oid_by_names(io.sp, &[name])?.ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "text search dictionary \"%s.%s\" does not exist", "public", name
                )
            })
        })())
    }

    fn ts_lexize(&self, dict: Oid, word: &[u8]) -> ext::Result<Option<Vec<Vec<u8>>>> {
        ext::host::result((|| {
            let d = crate::exec::tsfuncs::cache_io(self.io()?).dictionary(dict)?;
            types::tsearch::dict::ts_lexize(&d, word)
        })())
    }

    fn superuser(&self) -> bool {
        // a SECURITY DEFINER function runs as its owner (the executor does
        // not switch users for extension functions)
        self.env().is_ok_and(|e| {
            e.superuser
                || self.io().is_ok_and(|io| {
                    io.cat
                        .proc(self.funcid)
                        .is_some_and(|p| p.prosecdef && io.cat.is_superuser(p.proowner))
                })
        })
    }

    fn storage(&self) -> ext::Result<&dyn ext::storage::Storage> {
        ext::host::result(self.env()).map(|_| self as &dyn ext::storage::Storage)
    }

    fn random(&self) -> ext::Result<f64> {
        ext::host::result((|| {
            let env = self.io()?.env.ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "function needs a session but has none"
                )
            })?;
            crate::exec::funcs::prng_in(env, |p| p.double())
        })())
    }

    fn query(
        &self,
        sql: &str,
        params: &[ext::Param],
        read_only: bool,
        limit: u64,
    ) -> ext::Result<ext::QueryResult> {
        let (types, vals): (Vec<Oid>, Vec<Option<Datum>>) = (params.iter().cloned())
            .map(|(t, v)| (t, v.map(ext::host::host_datum)))
            .unzip();
        let r = self.running(Some((parser::RawParseMode::Default, sql)), || {
            self.spi(read_only)?
                .execute_with_args(sql, &types, &vals, limit)
        })?;
        Ok(query_result(r.kind, r.columns, &r.rows, r.processed))
    }

    fn check_query(&self, sql: &str, types: &[Oid]) -> ext::Result<()> {
        self.ctx((self.spi(true)).and_then(|s| s.prepare_with_args(sql, types).map(drop)))
    }

    fn prepare(&self, sql: &str, types: &[Oid]) -> ext::Result<ext::lang::Plan> {
        self.prepare_cursor(sql, types, 0)
    }

    fn prepare_cursor(
        &self,
        sql: &str,
        types: &[Oid],
        cursor_options: i32,
    ) -> ext::Result<ext::lang::Plan> {
        let fast = cursor_options & parser::ast::CURSOR_OPT_FAST_PLAN != 0;
        self.ctx((|| {
            let (plan, ids) = HostPlan::prepare(self.spi(true)?, sql, types, None, fast)?;
            Ok(HostPlan::ext_plan(sql, types, None, fast, plan, ids))
        })())
    }

    fn prepare_with(
        &self,
        sql: &str,
        mode: ext::lang::ParseMode,
        resolver: std::rc::Rc<dyn ext::lang::Resolver>,
        cursor_options: i32,
    ) -> ext::Result<ext::lang::Plan> {
        let fast = cursor_options & parser::ast::CURSOR_OPT_FAST_PLAN != 0;
        use ext::lang::ParseMode as M;
        use parser::RawParseMode as R;
        let mode = match mode {
            M::Default => R::Default,
            M::Expr => R::PlpgsqlExpr,
            M::Assign1 => R::PlpgsqlAssign1,
            M::Assign2 => R::PlpgsqlAssign2,
            M::Assign3 => R::PlpgsqlAssign3,
        };
        self.ctx((|| {
            let resolver = Some((resolver, mode));
            let (plan, ids) =
                HostPlan::prepare(self.spi(true)?, sql, &[], resolver.as_ref(), fast)?;
            Ok(HostPlan::ext_plan(sql, &[], resolver, fast, plan, ids))
        })())
    }

    fn execute_plan(
        &self,
        plan: &ext::lang::Plan,
        params: ext::lang::Params,
        read_only: bool,
        limit: u64,
    ) -> ext::Result<ext::QueryResult> {
        let stmt = host_plan(plan).ok().map(|h| (h.mode(), h.sql.as_str()));
        self.running(stmt, || {
            let spi = self.spi(read_only)?;
            let h = self.current_plan(spi, plan)?;
            let vals = h.values(plan, params)?;
            // pl_exec.c exec_stmt_call (CALL and DO): allow_nonatomic, SPI
            // keeping it for a non-atomic caller outside a subtransaction
            let call = matches!(plan.kind, ext::lang::PlanKind::Call { .. }) || plan.tag == "DO";
            spi.nonatomic
                .set(call && self.nonatomic && spi.xact.nest_level() == 0);
            let p = h.plan.borrow().clone();
            let r = spi.execute(&p, &vals, limit).map_err(|e| h.context(e))?;
            Ok(query_result(r.kind, r.columns, &r.rows, r.processed))
        })
    }

    fn eval_simple(
        &self,
        plan: &ext::lang::Plan,
        params: ext::lang::Params,
        read_only: bool,
    ) -> ext::Result<Option<ext::Datum>> {
        // (exec_eval_simple_expr runs no SPI: no statement context)
        self.running(None, || {
            let spi = self.spi(read_only)?;
            let h = self.current_plan(spi, plan)?;
            let vals = h.values(plan, params)?;
            let p = h.plan.borrow().clone();
            let Some(e) = h.simple_expr(spi)? else {
                // planned again into something else: run it through SPI
                // (exec_eval_simple_expr returning false)
                let r = spi.execute(&p, &vals, 0).map_err(|e| h.context(e))?;
                let v = r.rows.into_iter().next().and_then(|r| r.into_iter().next());
                return Ok(v.flatten().as_ref().map(ext::host::datum));
            };
            let v = spi.eval_simple(&p, &e, vals);
            // ponytail: stock folds a simple expression without parameters
            // while planning, inside SPI (its context line); we only run it
            let folded = h.ids.borrow().iter().all(|&t| t == 0);
            let v = if folded {
                v.map_err(|e| h.context(e))
            } else {
                v
            };
            Ok(v?.as_ref().map(ext::host::datum))
        })
    }

    fn execute_oneshot(
        &self,
        sql: &str,
        params: &[ext::Param],
        read_only: bool,
        limit: u64,
        check: &mut dyn FnMut(&ext::lang::Plan) -> ext::Result<()>,
    ) -> ext::Result<ext::QueryResult> {
        let (types, vals): (Vec<Oid>, Vec<Option<Datum>>) = (params.iter().cloned())
            .map(|(t, v)| (t, v.map(ext::host::host_datum)))
            .unzip();
        // the check's own error, returned as is
        let mut vetoed = None;
        let r = self.running_raw(Some((parser::RawParseMode::Default, sql)), || {
            let spi = self.spi(read_only)?;
            // (no allow_nonatomic: what it runs is atomic)
            spi.nonatomic.set(false);
            let pp = crate::analyze::ParseParams {
                types: std::cell::RefCell::new(types.clone()),
                variable: false,
            };
            let mode = parser::RawParseMode::Default;
            let mut check = |p: &crate::spi::SpiPlan, _last: bool| {
                let plan = describe(p, types.clone(), std::rc::Rc::new(()));
                check(&plan).map_err(|e| {
                    vetoed = Some(e);
                    error!(sqlstate::INTERNAL_ERROR, "vetoed")
                })
            };
            spi.execute_oneshot(
                sql,
                mode,
                Some(&EnrParams(&pp, spi.session())),
                &vals,
                limit,
                &mut check,
            )
            .map_err(|e| crate::spi::sql_statement_context(e, sql))
        });
        if let Some(e) = vetoed {
            return Err(e);
        }
        let r = self.ctx(r)?;
        Ok(query_result(r.kind, r.columns, &r.rows, r.processed))
    }

    fn cast(
        &self,
        v: Option<ext::Datum>,
        from: Oid,
        from_typmod: i32,
        to: Oid,
        to_typmod: i32,
    ) -> ext::Result<Option<ext::Datum>> {
        // matches src/pl/plpgsql/src/pl_exec.c exec_cast_value
        if from == to && (from_typmod == to_typmod || to_typmod == -1) {
            return Ok(v);
        }
        self.running(None, || {
            let spi = self.spi(true)?;
            let cat = spi.catalog()?;
            // a NULL still meets a domain's NOT NULL
            if v.is_none() && cat.typ(to).is_none_or(|t| t.typtype != b'd') {
                return Ok(None);
            }
            let key = (from, to, to_typmod);
            let cached = self.casts.borrow().get(&key).cloned();
            let e = match cached {
                Some(e) => e,
                None => {
                    let e = spi
                        .compile_cast(&cat, from, to, to_typmod)?
                        .map(std::rc::Rc::new);
                    self.casts.borrow_mut().insert(key, e.clone());
                    e
                }
            };
            let v = v.map(ext::host::host_datum);
            let v = match e {
                None => v,
                Some(e) => spi.eval(&cat, &e, vec![v])?,
            };
            Ok(v.as_ref().map(ext::host::datum))
        })
    }

    fn cursor_open(
        &self,
        plan: &ext::lang::Plan,
        params: ext::lang::Params,
        read_only: bool,
        name: Option<&str>,
        scroll: Option<bool>,
    ) -> ext::Result<ext::lang::Cursor> {
        let stmt = host_plan(plan).ok().map(|h| (h.mode(), h.sql.as_str()));
        self.running(stmt, || {
            let spi = self.spi(read_only)?;
            // matches src/backend/executor/spi.c SPI_cursor_open_internal
            // (checked before SPI's error callback is set)
            let h = host_plan(plan)?;
            crate::spi::Spi::check_cursor_plan(&h.plan.borrow())?;
            let name = match name {
                Some(n) if spi.cursor_exists(n)? => {
                    // matches src/backend/utils/mmgr/portalmem.c CreatePortal
                    return Err(error!(
                        sqlstate::DUPLICATE_CURSOR,
                        "cursor \"%s\" already exists", n
                    ));
                }
                Some(n) => n.to_string(),
                // matches src/backend/utils/mmgr/portalmem.c CreateNewPortal
                None => loop {
                    let count = &spi.session().unnamed_portals;
                    count.set(count.get() + 1);
                    let name = format!("<unnamed portal {}>", count.get());
                    if !spi.cursor_exists(&name)? {
                        break name;
                    }
                },
            };
            // the portal exists (PORTAL_NEW) while the plan is made again
            let setting_up = &spi.session().setting_up;
            setting_up.borrow_mut().push(name.clone());
            let r = (|| {
                let h = self.current_plan(spi, plan)?;
                let vals = h.values(plan, params)?;
                let ctx = |e| h.context(e);
                crate::spi::Spi::check_cursor_plan(&h.plan.borrow()).map_err(ctx)?;
                let opts = match scroll {
                    None => 0,
                    Some(true) => parser::ast::CURSOR_OPT_SCROLL,
                    Some(false) => parser::ast::CURSOR_OPT_NO_SCROLL,
                };
                let p = h.plan.borrow().clone();
                spi.cursor_open(&name, &p, &vals, opts).map_err(ctx)
            })();
            setting_up.borrow_mut().pop();
            r?;
            Ok(ext::lang::Cursor { name })
        })
    }

    fn cursor_exists(&self, name: &str) -> ext::Result<bool> {
        self.ctx(self.spi(true).and_then(|s| s.cursor_exists(name)))
    }

    fn cursor_fetch(
        &self,
        c: &ext::lang::Cursor,
        dir: ext::lang::FetchDirection,
        count: i64,
    ) -> ext::Result<ext::QueryResult> {
        self.running(None, || {
            let spi = self.spi(true)?;
            let (cols, rows, n) = spi.cursor_fetch(&c.name, fetch_dir(dir), count, false)?;
            Ok(query_result(crate::spi::SpiKind::Select, cols, &rows, n))
        })
    }

    fn cursor_move(
        &self,
        c: &ext::lang::Cursor,
        dir: ext::lang::FetchDirection,
        count: i64,
    ) -> ext::Result<u64> {
        self.running(None, || {
            let spi = self.spi(true)?;
            Ok(spi.cursor_fetch(&c.name, fetch_dir(dir), count, true)?.2)
        })
    }

    fn cursor_close(&self, c: ext::lang::Cursor) -> ext::Result<()> {
        self.running(None, || self.spi(true)?.cursor_close(&c.name))
    }

    fn cursor_pin(&self, c: &ext::lang::Cursor, pin: bool) -> ext::Result<()> {
        self.ctx(self.spi(true).and_then(|s| s.cursor_pin(&c.name, pin)))
    }

    fn atomic(&self) -> bool {
        !self.nonatomic
    }

    fn end_transaction(&self, commit: bool, chain: bool) -> ext::Result<()> {
        self.running(None, || {
            // matches src/backend/executor/spi.c _SPI_commit, _SPI_rollback
            if !self.nonatomic {
                return Err(error!(
                    sqlstate::INVALID_TRANSACTION_TERMINATION,
                    "invalid transaction termination"
                ));
            }
            let spi = self.spi(false)?;
            if spi.xact.nest_level() > 0 {
                return Err(if commit {
                    error!(
                        sqlstate::INVALID_TRANSACTION_TERMINATION,
                        "cannot commit while a subtransaction is active"
                    )
                } else {
                    error!(
                        sqlstate::INVALID_TRANSACTION_TERMINATION,
                        "cannot roll back while a subtransaction is active"
                    )
                });
            }
            let r = spi.end_transaction(commit, chain);
            // (its query runner goes on in the next one as it is)
            self.xact_gen.set(spi.session().xact_gen.get());
            r
        })
    }

    fn begin_subxact(&self) -> ext::Result<ext::lang::SubXact> {
        let spi = self.ctx(self.spi(false))?;
        let mut open = self.subxacts.borrow_mut();
        open.push(spi.begin_subxact());
        Ok(ext::host::subxact(open.len() as u32))
    }

    fn commit_subxact(&self, s: ext::lang::SubXact) -> ext::Result<()> {
        self.running(None, || {
            let sub = self.pop_subxact(s)?;
            self.spi(false)?.release_subxact(sub);
            Ok(())
        })
    }

    fn rollback_subxact(&self, s: ext::lang::SubXact) -> ext::Result<()> {
        self.running(None, || {
            let sub = self.pop_subxact(s)?;
            self.spi(false)?.rollback_subxact(sub)
        })
    }

    fn transform(&self, typ: Oid) -> ext::Result<Option<ext::lang::Transform>> {
        ext::host::result((|| {
            // matches src/backend/utils/cache/lsyscache.c get_transform_fromsql
            let cat = self.io()?.cat;
            let Some(p) = cat.proc(self.funcid) else {
                return Ok(None);
            };
            if !p.protrftypes.as_ref().is_some_and(|t| t.contains(&typ)) {
                return Ok(None);
            }
            let Some(t) =
                (cat.rows.transform.iter()).find(|t| t.trftype == typ && t.trflang == p.prolang)
            else {
                return Ok(None);
            };
            let func = |oid: Oid| -> Result<Option<ext::Function>> {
                if oid == 0 {
                    return Ok(None);
                }
                let f = cat.proc(oid).and_then(|f| {
                    let lib = f
                        .probin
                        .as_deref()
                        .filter(|_| f.prolang == catalog::C_LANGUAGE_ID)?;
                    ext_function(cat, lib, &f.prosrc)
                });
                match f {
                    Some(f) => Ok(Some(f)),
                    None => Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "C-language function %s is not implemented",
                        cat.proc(oid).map_or("?", |f| f.proname.as_str())
                    )),
                }
            };
            Ok(Some(ext::lang::Transform {
                from_sql: match func(t.trffromsql)? {
                    Some(ext::Function::FromSql(f)) => Some(f),
                    _ => None,
                },
                to_sql: match func(t.trftosql)? {
                    Some(ext::Function::ToSql(f)) => Some(f),
                    _ => None,
                },
            }))
        })())
    }

    fn session_state(
        &self,
        key: &str,
        init: &mut dyn FnMut() -> std::rc::Rc<dyn std::any::Any>,
    ) -> ext::Result<std::rc::Rc<dyn std::any::Any>> {
        let env = ext::host::result(self.env())?;
        let mut m = env.session.ext_state.borrow_mut();
        Ok(m.entry(key.to_string()).or_insert_with(init).clone())
    }

    fn plain_crypt_verify(&self, role: &str, shadow_pass: &str, client_pass: &str) -> bool {
        crate::crypt::verifies(role, shadow_pass, client_pass)
    }

    fn library_loaded(&self, name: &str) -> bool {
        self.env().is_ok_and(|e| e.guc.guc().is_loaded(name))
    }

    fn load_library(&self, name: &str) -> ext::Result<()> {
        let env = ext::host::result(self.env())?;
        let libs = &ext::host::result(self.io())?.cat.rows.libraries;
        crate::modules::load(libs, &mut env.guc.guc(), name);
        Ok(())
    }

    fn shared_state(
        &self,
        key: &str,
        init: &mut dyn FnMut() -> std::sync::Arc<dyn std::any::Any + Send + Sync>,
    ) -> ext::Result<std::sync::Arc<dyn std::any::Any + Send + Sync>> {
        let env = ext::host::result(self.env())?;
        let mut m = env.session.ext_shared.lock().unwrap();
        Ok(m.entry(key.to_string()).or_insert_with(init).clone())
    }

    fn injection_point_attach(
        &self,
        name: &str,
        library: &str,
        function: &str,
        data: usize,
        local: bool,
    ) -> ext::Result<()> {
        let env = ext::host::result(self.env())?;
        let pid = if local { env.session.backend_pid } else { 0 };
        let p = env.xact.cluster().injection_points();
        ext::host::result(p.attach(name, library, function, data, pid))
    }

    fn injection_point_detach(&self, name: &str) -> ext::Result<bool> {
        let env = ext::host::result(self.env())?;
        Ok(env.xact.cluster().injection_points().detach(name))
    }

    fn injection_point_run(&self, name: &str, arg: Option<&str>) -> ext::Result<()> {
        let env = ext::host::result(self.env())?;
        let p = env.xact.cluster().injection_points();
        let notice = |e: errors::PgError| env.session.notices.borrow_mut().push(e);
        let interrupts = || match env.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            true => Err(error!(
                sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            )),
            false => Ok(()),
        };
        ext::host::result(p.run(name, arg, env.session.backend_pid, &notice, &interrupts))
    }

    fn kill_backend(&self, pid: i32, signo: i32) -> ext::Result<bool> {
        let env = ext::host::result(self.env())?;
        let sig = env.session.signal.clone();
        Ok(sig.is_some_and(|f| f(pid, crate::Sig::Kill(signo))))
    }

    fn injection_point_wakeup(&self, name: &str) -> ext::Result<()> {
        let env = ext::host::result(self.env())?;
        ext::host::result(env.xact.cluster().injection_points().wakeup(name))
    }

    fn wait_lsn_wakeup(&self, mode: &str, lsn: u64) -> ext::Result<()> {
        let env = ext::host::result(self.env())?;
        let m = ext::host::result(crate::waitcmd::mode_name(mode))?;
        env.xact.cluster().recovery.wakeup_waiters(m, lsn);
        Ok(())
    }

    fn wait_lsn_registered(&self, pid: i32, mode: &str, lsn: u64) -> ext::Result<bool> {
        let env = ext::host::result(self.env())?;
        let m = ext::host::result(crate::waitcmd::mode_name(mode))?;
        Ok(env.xact.cluster().recovery.waiter_registered(pid, m, lsn))
    }

    fn custom_stat_update(
        &self,
        kind: &str,
        key: &str,
        f: &mut ext::StatUpdate<'_>,
    ) -> ext::Result<()> {
        let env = ext::host::result(self.env())?;
        let hub = env.session.stats_hub.as_ref().ok_or_else(needs_hub)?;
        let mut st = hub.store();
        let k = (kind.to_string(), key.to_string());
        match f(st.custom.get(&k).map(Vec::as_slice)) {
            Some(v) => st.custom.insert(k, v),
            None => st.custom.remove(&k),
        };
        Ok(())
    }

    fn custom_stat_get(&self, kind: &str, key: &str) -> ext::Result<Option<Vec<u8>>> {
        let env = ext::host::result(self.env())?;
        let hub = env.session.stats_hub.as_ref().ok_or_else(needs_hub)?;
        let k = (kind.to_string(), key.to_string());
        Ok(hub.store().custom.get(&k).cloned())
    }

    fn custom_stats_reset_time(&self) -> ext::Result<i64> {
        let env = ext::host::result(self.env())?;
        let hub = env.session.stats_hub.as_ref().ok_or_else(needs_hub)?;
        Ok(hub.store().custom_reset)
    }

    fn current_xid(&self) -> ext::Result<u32> {
        let env = ext::host::result(self.env())?;
        ext::host::result(env.xact.xid())
    }

    fn multixact_create(&self, members: &[(u32, u8)]) -> ext::Result<u32> {
        let env = ext::host::result(self.env())?;
        ext::host::result((env.xact.cluster()).multi_create_members(env.xact, members))
    }

    fn multixact_members(&self, multi: u32) -> ext::Result<Vec<(u32, u8)>> {
        let env = ext::host::result(self.env())?;
        let m = ext::host::result(env.xact.cluster().multi_members(multi))?;
        Ok(m.into_iter().map(|(x, s)| (x, s as u8)).collect())
    }

    fn injection_point_list(&self) -> ext::Result<Vec<[String; 3]>> {
        let env = ext::host::result(self.env())?;
        Ok(env.xact.cluster().injection_points().list())
    }

    fn fdw_column_options(&self, relid: Oid, attnum: i16) -> ext::Result<ext::fdw::Options> {
        ext::host::result((|| {
            let (io, env) = (self.io()?, self.env()?);
            let items = io
                .cat
                .attribute_options(env.xact, relid, attnum, "attfdwoptions")?;
            Ok(ext::fdw::parse_options(items.iter().map(String::as_str)))
        })())
    }

    fn user_mapping(&self, server: Oid) -> ext::Result<Option<ext::fdw::UserMapping>> {
        let (io, env) = ext::host::result(self.io().and_then(|io| Ok((io, self.env()?))))?;
        let um = (io.cat.user_mapping(env.role, server)).or_else(|| io.cat.user_mapping(0, server));
        Ok(um.map(|u| ext::fdw::UserMapping {
            umid: u.oid,
            server: u.umserver,
            user: u.umuser,
            options: ext::fdw::parse_options(
                u.umoptions
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .map(String::as_str),
            ),
        }))
    }

    fn foreign_table(&self, relid: Oid) -> ext::Result<ext::fdw::ForeignTable> {
        ext::host::result(
            self.io()
                .and_then(|io| crate::fdw::api::table(io.cat, relid)),
        )
    }

    fn foreign_server(&self, oid: Oid) -> ext::Result<Option<ext::fdw::Server>> {
        let io = ext::host::result(self.io())?;
        Ok(io.cat.server_by_oid(oid).map(crate::fdw::api::server))
    }

    fn foreign_server_by_name(&self, name: &str) -> ext::Result<Option<ext::fdw::Server>> {
        let io = ext::host::result(self.io())?;
        Ok(io.cat.server_by_name(name).map(crate::fdw::api::server))
    }

    fn user_mapping_for(
        &self,
        user: Oid,
        server: Oid,
    ) -> ext::Result<Option<ext::fdw::UserMapping>> {
        let io = ext::host::result(self.io())?;
        let um = (io.cat.user_mapping(user, server)).or_else(|| io.cat.user_mapping(0, server));
        Ok(um.map(crate::fdw::api::user_mapping))
    }

    fn user_mapping_by_id(&self, umid: Oid) -> ext::Result<Option<ext::fdw::UserMapping>> {
        let io = ext::host::result(self.io())?;
        Ok(io
            .cat
            .user_mapping_by_oid(umid)
            .map(crate::fdw::api::user_mapping))
    }

    fn current_user(&self) -> Oid {
        self.env().map_or(0, |e| e.role)
    }

    fn role_name(&self, role: Oid) -> Option<String> {
        let io = self.io.filter(|io| io.cat.authid(role).is_some())?;
        Some(io.cat.role_name(role))
    }

    fn database_name(&self) -> String {
        (self.io)
            .and_then(|io| io.cat.database(io.cat.db.oid))
            .map_or_else(String::new, |d| d.datname.clone())
    }

    fn database_oid(&self) -> Oid {
        self.io.map_or(0, |io| io.cat.db.oid)
    }

    fn backend_pid(&self) -> i32 {
        self.env().map_or(0, |e| e.session.backend_pid)
    }

    fn session_start(&self) -> i64 {
        self.env().map_or(0, |e| e.session.start_time)
    }

    fn env_var(&self, name: &str) -> Option<String> {
        self.env()
            .ok()?
            .session
            .env_vars
            .borrow()
            .get(name)
            .cloned()
    }

    fn set_env_var(&self, name: &str, value: &str) {
        if let Ok(e) = self.env() {
            (e.session.env_vars.borrow_mut()).insert(name.into(), value.into());
        }
    }

    fn process_alive(&self, pid: i32) -> bool {
        (self.env().ok())
            .and_then(|e| e.session.signal.as_ref())
            .is_some_and(|f| f(pid, crate::Sig::Exists))
    }

    fn xact_nest_level(&self) -> u32 {
        self.env().map_or(0, |e| e.xact.nest_level() as u32)
    }

    fn xact_read_only(&self) -> bool {
        self.env().is_ok_and(|e| e.read_only)
    }

    fn cancel_caught(&self) -> bool {
        (self.env().ok())
            .and_then(|env| env.session.xact_end.as_ref().map(|end| end.cancel_caught()))
            .unwrap_or(false)
    }

    fn wait_event(
        &self,
        ty: &str,
        name: &str,
        f: &mut dyn FnMut() -> ext::Result<()>,
    ) -> ext::Result<()> {
        let c = ext::host::result(self.cluster())?;
        let _w = storage::wait_event::WaitEvent::lookup(ty, name).map(|e| c.io.wait.start(e));
        f()
    }

    fn check_for_interrupts(&self) -> ext::Result<()> {
        match self.env() {
            Ok(e) if e.cancel.load(std::sync::atomic::Ordering::Relaxed) => Err(ext::error!(
                ext::sqlstate::QUERY_CANCELED,
                "canceling statement due to user request"
            )),
            _ => Ok(()),
        }
    }

    fn proc_info(&self, oid: Oid) -> Option<ext::fdw::Proc> {
        let cat = self.io?.cat;
        let p = cat.proc(oid)?;
        Some(ext::fdw::Proc {
            name: p.proname.clone(),
            namespace: p.pronamespace,
            schema: (cat.namespace(p.pronamespace)).map_or_else(String::new, |n| n.nspname.clone()),
            volatility: p.provolatile,
        })
    }

    fn operator_info(&self, oid: Oid) -> Option<ext::fdw::Operator> {
        let cat = self.io?.cat;
        let o = cat.oper(oid)?;
        Some(ext::fdw::Operator {
            name: o.oprname.clone(),
            namespace: o.oprnamespace,
            schema: (cat.namespace(o.oprnamespace)).map_or_else(String::new, |n| n.nspname.clone()),
            code: o.oprcode,
        })
    }

    fn extension_of(&self, class: Oid, oid: Oid) -> Option<Oid> {
        let (io, env) = (self.io?, self.env().ok()?);
        (io.cat.extension_of_object(env.xact, (class, oid, 0)))
            .ok()
            .flatten()
    }

    fn extension_oid(&self, name: &str) -> Option<Oid> {
        Some(self.io?.cat.extension_by_name(name)?.oid)
    }

    fn type_sort_ops(&self, typ: Oid) -> (Oid, Oid) {
        let Some(io) = self.io else { return (0, 0) };
        let (lt, _, gt) =
            crate::analyze::sort_group_ops(io.cat, io.cat.base_type(typ)).unwrap_or((0, 0, 0));
        (lt, gt)
    }

    fn format_type_extended(&self, typ: Oid, typmod: i32, qualify: bool) -> String {
        let Some(io) = self.io else {
            return "???".into();
        };
        // (the remote session's search_path: pg_catalog only, or none)
        let sp = catalog::SearchPath {
            path: if qualify {
                Vec::new()
            } else {
                vec![catalog::PG_CATALOG_NAMESPACE]
            },
            creation: None,
            temp_creation_pending: false,
            temp: None,
            role: 0,
            backend: None,
        };
        let acx = Cx {
            cat: io.cat,
            sp: &sp,
            sql: "",
            dt: io.dt,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
        };
        crate::analyze::format_type_with_typemod(&acx, typ, typmod)
    }

    fn type_output_portable(&self, typ: Oid, d: &ext::Datum) -> ext::Result<String> {
        let io = ext::host::result(self.io())?;
        let sp = catalog::SearchPath {
            path: vec![catalog::PG_CATALOG_NAMESPACE],
            creation: None,
            temp_creation_pending: false,
            temp: None,
            role: 0,
            backend: None,
        };
        let pio = crate::exec::typeio::IoCx {
            cat: io.cat,
            sp: &sp,
            cfg: types::OutputConfig {
                extra_float_digits: 3,
                ..Default::default()
            },
            dt: crate::exec::typeio::default_dt_in(io.cat.encoding()),
            env: None,
        };
        let d = ext::host::host_datum(d.clone());
        ext::host::result(crate::exec::typeio::output(&pio, typ, &d))
    }

    fn has_privs_of_role(&self, role: &str) -> ext::Result<bool> {
        let (io, env) = ext::host::result(self.io().and_then(|io| Ok((io, self.env()?))))?;
        match io.cat.authid_by_name(role) {
            Some(a) => Ok(io.cat.has_privs_of_role(env.role, a.oid)),
            None => Err(ext::error!(
                ext::sqlstate::UNDEFINED_OBJECT,
                "role \"%s\" does not exist",
                role
            )),
        }
    }

    fn check_copy_options(&self, options: &[ext::fdw::CopyOption]) -> ext::Result<()> {
        crate::fdw::api::check_copy_options(options)
    }

    fn copy_from(
        &self,
        relid: Oid,
        source: &ext::fdw::CopySource,
        options: &[ext::fdw::CopyOption],
    ) -> ext::Result<ext::fdw::CopyFrom> {
        let cx = ext::host::result(self.exec_cx())?;
        ext::host::result(crate::fdw::api::copy_from(cx, relid, source, options))
    }

    fn copy_from_next(&self, rd: &mut ext::fdw::CopyFrom) -> ext::Result<ext::fdw::CopyNext> {
        let cx = ext::host::result(self.exec_cx())?;
        ext::host::result(crate::fdw::api::copy_from_next(cx, rd))
    }

    fn copy_from_check_reject_limit(&self, rd: &mut ext::fdw::CopyFrom) -> ext::Result<()> {
        ext::host::result(crate::fdw::api::copy_from_check_reject_limit(rd))
    }

    fn copy_from_end(&self, rd: ext::fdw::CopyFrom) -> ext::Result<()> {
        let cx = ext::host::result(self.exec_cx())?;
        ext::host::result(crate::fdw::api::copy_from_end(cx, rd))
    }
}

fn ext_column(c: &crate::spi::SpiColumn) -> ext::Column {
    ext::Column {
        name: c.name.clone(),
        typid: c.typ,
        typmod: c.typmod,
    }
}

fn fetch_dir(d: ext::lang::FetchDirection) -> parser::ast::FetchDirection {
    use ext::lang::FetchDirection as D;
    use parser::ast::FetchDirection as F;
    match d {
        D::Forward => F::Forward,
        D::Backward => F::Backward,
        D::Absolute => F::Absolute,
        D::Relative => F::Relative,
    }
}

fn host_plan(plan: &ext::lang::Plan) -> Result<&HostPlan> {
    ext::host::plan_host(plan)
        .downcast_ref::<HostPlan>()
        .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "plan is not from this server"))
}

/// A finished statement as the extension API has it.
fn query_result(
    kind: crate::spi::SpiKind,
    columns: Vec<crate::spi::SpiColumn>,
    rows: &[crate::exec::expr::Row],
    processed: u64,
) -> ext::QueryResult {
    use crate::spi::SpiKind;
    ext::QueryResult {
        command: match kind {
            SpiKind::Select => ext::Command::Select,
            SpiKind::Insert => ext::Command::Insert,
            SpiKind::Update => ext::Command::Update,
            SpiKind::Delete => ext::Command::Delete,
            SpiKind::Merge => ext::Command::Merge,
            SpiKind::Utility => ext::Command::Utility,
        },
        columns: columns.iter().map(ext_column).collect(),
        rows: rows.iter().map(|r| ext::host::opt_datums(r)).collect(),
        processed,
    }
}

/// `SPI_execute_plan`'s argument count check (a resolver's plan: at least
/// its highest parameter id).
fn check_param_count(
    h: &HostPlan,
    plan: &ext::lang::Plan,
    params: &[Option<ext::Datum>],
) -> Result<()> {
    let short = params.len() < plan.types.len();
    if short || (h.resolver.is_none() && plan.types.len() != params.len()) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "wrong number of parameters for prepared statement \"%s\"", "plan"
        )
        .detail(
            "Expected %d parameters but got %d.",
            vec![Arg::from(plan.types.len()), Arg::from(params.len())],
        ));
    }
    Ok(())
}

// ext::storage: relations, pages, buffers.

const _: () = assert!(storage::BLCKSZ == ext::storage::BLCKSZ);

pub(crate) fn fork(f: ext::storage::Fork) -> storage::Fork {
    use ext::storage::Fork as F;
    match f {
        F::Main => storage::Fork::Main,
        F::Fsm => storage::Fork::Fsm,
        F::Vm => storage::Fork::Vm,
        F::Init => storage::Fork::Init,
    }
}

fn locator(l: &storage::RelFileLocator) -> ext::storage::Locator {
    ext::storage::Locator {
        spc: l.spc,
        db: l.db,
        rel: l.rel,
        backend: l.backend,
    }
}

fn host_locator(r: &ext::storage::Relation) -> Result<storage::RelFileLocator> {
    let l = r.locator.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "relation \"%s\" does not have storage",
            r.name.as_str()
        )
    })?;
    Ok(storage::RelFileLocator {
        spc: l.spc,
        db: l.db,
        rel: l.rel,
        backend: l.backend,
    })
}

fn attribute(a: &storage::Attr) -> ext::storage::Attribute {
    ext::storage::Attribute {
        name: a.name.clone(),
        typid: a.typid,
        len: a.len,
        byval: a.byval,
        align: a.align,
    }
}

/// The heap tuple at line pointer `off` of `page`.
fn page_tuple(page: &[u8], blk: u32, off: u16) -> Result<storage::heap::HeapTuple> {
    let id = storage::page::item_id(page, off);
    let (o, l) = (id.off as usize, id.len as usize);
    let raw = page
        .get(o..o + l)
        .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "invalid ItemId"))?;
    storage::heap::HeapTuple::parse(raw.to_vec(), (blk, off), id.off)
}

impl<'b> ExtCx<'_, 'b> {
    fn env(&self) -> Result<crate::exec::typeio::Env<'b>> {
        self.io()?.env.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        })
    }
    fn cluster(&self) -> Result<&'b storage::Cluster> {
        Ok(self.env()?.xact.cluster())
    }
}

/// `relation_open(oid)` as the extension API has it.
pub(crate) fn relation(
    cat: &CatalogSnapshot,
    c: &storage::Cluster,
    oid: Oid,
) -> Result<ext::storage::Relation> {
    let r = cat.rel(oid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not open relation with OID %u", oid
        )
    })?;
    let loc = if matches!(r.relkind, b'r' | b'i' | b'S' | b't' | b'm') {
        Some(locator(&cat.locator(c, oid)?))
    } else {
        None
    };
    Ok(ext::storage::Relation {
        oid,
        name: r.relname.clone(),
        relkind: r.relkind,
        relam: r.relam,
        frozenxid: r.relfrozenxid,
        minmxid: r.relminmxid,
        toastrelid: r.reltoastrelid,
        index: cat.index(oid).map(|i| ext::storage::Index {
            heap: i.indrelid,
            valid: i.indisvalid,
            nkeyatts: i.indnkeyatts as usize,
            unique: i.indisunique,
            nulls_not_distinct: i.indnullsnotdistinct,
        }),
        locator: loc,
    })
}

impl ext::storage::Storage for ExtCx<'_, '_> {
    fn relation(&self, oid: Oid) -> ext::Result<ext::storage::Relation> {
        ext::host::result((|| relation(self.io()?.cat, self.cluster()?, oid))())
    }

    fn attributes(
        &self,
        rel: &ext::storage::Relation,
    ) -> ext::Result<Vec<ext::storage::Attribute>> {
        let cat = ext::host::result(self.io())?.cat;
        Ok(cat.tuple_desc(rel.oid).iter().map(attribute).collect())
    }

    fn brin_stored(
        &self,
        rel: &ext::storage::Relation,
    ) -> ext::Result<Vec<Vec<ext::storage::Attribute>>> {
        ext::host::result((|| {
            let d = crate::brinutil::brin_index(self.io()?.cat, self.cluster()?, rel.oid)?;
            Ok((d.stored().iter())
                .map(|c| c.iter().map(attribute).collect())
                .collect())
        })())
    }

    fn detoast(&self, _rel: &ext::storage::Relation, value: &[u8]) -> ext::Result<Vec<u8>> {
        use types::varlena::{Varlena, decompress, parse};
        ext::host::result((|| match parse(value)?.0 {
            Varlena::Plain(b) => Ok(b.to_vec()),
            Varlena::Compressed { tcinfo, data } => decompress(tcinfo, data),
            Varlena::External(ptr) => {
                storage::toast::detoast(self.cluster()?, self.io()?.cat, &ptr)
            }
        })())
    }

    fn page_checksum(&self, page: &[u8], blk: u32) -> u16 {
        storage::page::checksum(page, blk)
    }

    fn rel_path(&self, rel: &ext::storage::Relation, f: ext::storage::Fork) -> ext::Result<String> {
        ext::host::result(host_locator(rel).map(|l| l.path(fork(f))))
    }

    fn data_checksums(&self) -> bool {
        self.cluster().is_ok_and(|c| c.checksums())
    }

    fn is_cached(
        &self,
        rel: &ext::storage::Relation,
        f: ext::storage::Fork,
        blk: u32,
    ) -> ext::Result<bool> {
        ext::host::result((|| {
            Ok(self
                .cluster()?
                .buffers()
                .is_cached(host_locator(rel)?, fork(f), blk))
        })())
    }

    fn evict_block(
        &self,
        rel: &ext::storage::Relation,
        f: ext::storage::Fork,
        blk: u32,
    ) -> ext::Result<bool> {
        ext::host::result((|| {
            let c = self.cluster()?;
            c.buffers()
                .evict_block(&c.io, host_locator(rel)?, fork(f), blk)
        })())
    }

    fn read_raw(
        &self,
        rel: &ext::storage::Relation,
        f: ext::storage::Fork,
        blk: u32,
    ) -> ext::Result<ext::storage::Page> {
        ext::host::result((|| {
            let mut p = Box::new([0u8; storage::BLCKSZ]);
            (self.cluster()?.smgr).read_block(&host_locator(rel)?, fork(f), blk, &mut p)?;
            Ok(p)
        })())
    }

    fn write_raw(
        &self,
        rel: &ext::storage::Relation,
        f: ext::storage::Fork,
        blk: u32,
        page: &[u8; storage::BLCKSZ],
    ) -> ext::Result<()> {
        ext::host::result((|| {
            (self.cluster()?.smgr).write_block(&host_locator(rel)?, fork(f), blk, page)
        })())
    }

    fn extend(
        &self,
        rel: &ext::storage::Relation,
        f: ext::storage::Fork,
        n: u32,
    ) -> ext::Result<()> {
        ext::host::result((|| {
            let (c, loc) = (self.cluster()?, host_locator(rel)?);
            let mut g = c.buffers().write(&c.io);
            for _ in 0..n {
                g.extend(&c.smgr, loc, fork(f), |_| {})?;
            }
            Ok(())
        })())
    }

    fn report_checksum_failures(&self, db: Oid, n: u32) -> ext::Result<()> {
        let env = ext::host::result(self.env())?;
        if let Some(hub) = env.session.stats_hub.as_ref() {
            hub.report_checksum_failures(db, n);
        }
        Ok(())
    }

    fn bulk_read(&self) -> Box<dyn std::any::Any> {
        Box::new(self.cluster().unwrap().io.bulkread_ring())
    }

    fn fork_exists(
        &self,
        rel: &ext::storage::Relation,
        f: ext::storage::Fork,
    ) -> ext::Result<bool> {
        ext::host::result((|| {
            Ok(self.cluster()?.smgr.exists(&host_locator(rel)?, fork(f)))
        })())
    }

    fn nblocks(&self, rel: &ext::storage::Relation, f: ext::storage::Fork) -> ext::Result<u32> {
        ext::host::result((|| {
            self.cluster()?.fork_nblocks(host_locator(rel)?, fork(f))
        })())
    }

    fn read_page(
        &self,
        rel: &ext::storage::Relation,
        f: ext::storage::Fork,
        blk: u32,
    ) -> ext::Result<ext::storage::Page> {
        ext::host::result((|| {
            self.cluster()?.read_page(host_locator(rel)?, fork(f), blk)
        })())
    }

    fn read_page_zero_on_error(
        &self,
        rel: &ext::storage::Relation,
        f: ext::storage::Fork,
        blk: u32,
    ) -> ext::Result<ext::storage::Page> {
        ext::host::result((|| {
            let c = self.cluster()?;
            (c.io).zero_on_error(|| c.read_page(host_locator(rel)?, fork(f), blk))
        })())
    }

    fn buffers(&self) -> ext::Result<Vec<ext::storage::BufferInfo>> {
        let c = ext::host::result(self.cluster())?;
        Ok((c.buffers().buffer_infos().into_iter())
            .map(|b| ext::storage::BufferInfo {
                tag: b.tag.map(|(l, f, blk)| {
                    use ext::storage::Fork as F;
                    let f = match f {
                        storage::Fork::Main => F::Main,
                        storage::Fork::Fsm => F::Fsm,
                        storage::Fork::Vm => F::Vm,
                        storage::Fork::Init => F::Init,
                    };
                    (locator(&l), f, blk)
                }),
                dirty: b.dirty,
                usage: b.usage,
                pins: b.pins,
            })
            .collect())
    }

    fn evict_buffer(&self, i: usize) -> ext::Result<Option<(bool, bool)>> {
        ext::host::result((|| {
            let c = self.cluster()?;
            c.buffers().evict_buffer(&c.smgr, i)
        })())
    }

    fn mark_buffer_dirty(&self, i: usize) -> ext::Result<Option<(bool, bool)>> {
        ext::host::result(self.cluster()).map(|c| c.buffers().mark_dirty_buffer(i))
    }

    fn oldest_nonremovable(&self, rel: &ext::storage::Relation, strict: bool) -> ext::Result<u32> {
        ext::host::result((|| {
            let x = self.env()?.xact;
            let (c, loc) = (x.cluster(), host_locator(rel)?);
            let top = x.top_xid_if_any().unwrap_or(0);
            Ok(if strict {
                c.strict_oldest_nonremovable(loc, top)
            } else {
                c.removable_horizon(loc, top)
            })
        })())
    }

    fn heap_tuple_dirty(&self, page: &[u8], blk: u32, off: u16) -> ext::Result<bool> {
        ext::host::result((|| {
            let t = page_tuple(page, blk, off)?;
            Ok(storage::heap::satisfies_dirty(&t, self.env()?.xact)?.is_some())
        })())
    }

    fn heap_tuple_vacuum(
        &self,
        page: &[u8],
        blk: u32,
        off: u16,
        oldest_xmin: u32,
    ) -> ext::Result<ext::storage::VacStatus> {
        use ext::storage::VacStatus as V;
        use storage::heap::VacStatus as H;
        ext::host::result((|| {
            let t = page_tuple(page, blk, off)?;
            Ok(
                match storage::heap::satisfies_vacuum(&t, self.cluster()?, oldest_xmin)? {
                    H::Dead => V::Dead,
                    H::Live => V::Live,
                    H::RecentlyDead => V::RecentlyDead,
                    H::InsertInProgress => V::InsertInProgress,
                    H::DeleteInProgress => V::DeleteInProgress,
                },
            )
        })())
    }

    fn heap_tuple_locked(&self, page: &[u8], blk: u32, off: u16) -> ext::Result<bool> {
        ext::host::result((|| {
            let env = self.env()?;
            let x = env.xact;
            let snap = env.snapshot.cloned().unwrap_or_else(|| x.snapshot());
            let t = page_tuple(page, blk, off)?;
            storage::heap::locked_or_modified(&t, &snap, x)
        })())
    }

    fn multixact_members(&self, multi: u32) -> ext::Result<Vec<(u32, u8)>> {
        ext::host::result((|| {
            let m = self.cluster()?.multi_members(multi)?;
            Ok(m.into_iter().map(|(x, s)| (x, s as u8)).collect())
        })())
    }

    fn backend_xid_pid(&self, xid: u32) -> i32 {
        ext::host::result(self.cluster()).map_or(0, |c| c.backend_xid_pid(xid))
    }

    fn wal_flush_lsn(&self) -> ext::Result<u64> {
        ext::host::result((|| Ok(self.cluster()?.wal_flush_info()?.0))())
    }

    // matches contrib/pg_walinspect InitXLogReaderState, ReadNextXLogRecord
    fn wal_records(
        &self,
        start: u64,
        end: u64,
        with_data: bool,
    ) -> ext::Result<Vec<ext::storage::WalRecord>> {
        use ext::storage as x;
        ext::host::result((|| {
            let c = self.cluster()?;
            let flush = c.wal_flush_info()?.0;
            let hi = |l: u64| (l >> 32) as u32;
            let lo = |l: u64| l as u32;
            if start < 8192 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "could not read WAL at LSN %X/%08X",
                    hi(start),
                    lo(start)
                ));
            }
            // timestamptz_to_str: ISO, the session's time zone
            let mut dt = self.io.map(|io| io.dt.clone()).unwrap_or_default();
            dt.date_style = types::datetime::DateStyle::Iso;
            let ts = |t: i64| {
                types::datetime::timestamp::timestamptz_out(t, &dt)
                    .unwrap_or_else(|_| "(timestamp out of range)".into())
            };
            let mut r = crate::exec::logicalfuncs::reader(c)?;
            let mut pos = r.find_next(start)?.map_err(|e| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "could not find a valid record after %X/%08X: %s",
                    hi(start),
                    lo(start),
                    e.message.render().as_str()
                )
            })?;
            let mut out = Vec::new();
            while pos < flush {
                let rec = r.read(pos, None)?.map_err(|e| {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "could not read WAL at %X/%08X: %s",
                        hi(pos),
                        lo(pos),
                        e.message.render().as_str()
                    )
                })?;
                if rec.end > end || rec.end > flush {
                    break;
                }
                pos = rec.end;
                let blocks = (rec.blocks.iter())
                    .map(|b| x::WalBlock {
                        id: b.id,
                        locator: locator(&b.rel),
                        fork: match b.fork {
                            storage::Fork::Main => x::Fork::Main,
                            storage::Fork::Fsm => x::Fork::Fsm,
                            storage::Fork::Vm => x::Fork::Vm,
                            storage::Fork::Init => x::Fork::Init,
                        },
                        blk: b.blk,
                        data: (with_data && !b.data.is_empty()).then(|| b.data.clone()),
                        data_len: b.data.len() as u32,
                        image: b.image.as_ref().map(|i| x::WalImage {
                            len: i.bytes.len() as u32,
                            info: i.info,
                            apply: i.apply(),
                            hole_offset: i.hole_off as u32,
                            hole_length: i.hole_len as u32,
                            page: if with_data { i.page() } else { None },
                        }),
                    })
                    .collect();
                out.push(x::WalRecord {
                    start: rec.lsn,
                    end: rec.end,
                    prev: rec.prev,
                    xid: rec.xid,
                    rmid: rec.rmid,
                    info: rec.info,
                    total_len: rec.total_len,
                    main_len: rec.main.len() as u32,
                    desc: storage::rmgrdesc::desc(&rec, &ts),
                    blocks,
                });
            }
            Ok(out)
        })())
    }

    fn logical_snapshot(&self, lsn: u64) -> ext::Result<ext::storage::LogicalSnapshot> {
        ext::host::result((|| {
            let f = storage::logical::read_snapshot(&self.cluster()?.smgr, lsn)?;
            Ok(ext::storage::LogicalSnapshot {
                magic: f.magic,
                checksum: f.checksum,
                version: f.version,
                state: f.state,
                xmin: f.xmin,
                xmax: f.xmax,
                start_decoding_at: f.start_decoding_at,
                two_phase_at: f.two_phase_at,
                initial_xmin_horizon: f.initial_xmin_horizon,
                building_full_snapshot: f.building_full_snapshot,
                in_slot_creation: f.in_slot_creation,
                last_serialized_snapshot: f.last_serialized_snapshot,
                next_phase_at: f.next_phase_at,
                committed: f.committed,
                catchange: f.catchange,
            })
        })())
    }

    fn wal_rm_name(&self, rmid: u8) -> Option<&'static str> {
        storage::rmgrdesc::rm_name(rmid)
    }

    fn wal_identify(&self, rmid: u8, info: u8) -> Option<&'static str> {
        storage::rmgrdesc::identify(rmid, info)
    }

    fn recorded_free_space(&self, rel: &ext::storage::Relation, blk: u32) -> ext::Result<u16> {
        ext::host::result((|| {
            let n = storage::freespace::recorded_block(self.cluster()?, host_locator(rel)?, blk)?;
            Ok(n as u16)
        })())
    }

    fn vm_count(&self, rel: &ext::storage::Relation) -> ext::Result<(u64, u64)> {
        ext::host::result((|| {
            let (v, f) = storage::heapam::visibilitymap_count(self.cluster()?, host_locator(rel)?)?;
            Ok((v as u64, f as u64))
        })())
    }

    fn truncate_vm(&self, rel: &ext::storage::Relation) -> ext::Result<()> {
        ext::host::result((|| {
            storage::vacuumlazy::truncate_visibility_map(self.env()?.xact, host_locator(rel)?)
        })())
    }

    fn heap_force(
        &self,
        rel: &ext::storage::Relation,
        kill: bool,
        tids: Vec<(u32, u16)>,
    ) -> ext::Result<()> {
        ext::host::result((|| {
            let x = self.env()?.xact;
            storage::heapam::force_surgery(x, host_locator(rel)?, &rel.name, kill, tids)
        })())
    }

    fn snapshot_xmin(&self) -> ext::Result<u32> {
        ext::host::result(self.env()).map(|e| e.xact.snapshot().xmin)
    }

    fn xid_range(&self) -> ext::Result<ext::storage::XidRange> {
        let c = ext::host::result(self.cluster())?;
        let m = c.multixact_counters();
        Ok(ext::storage::XidRange {
            next_full_xid: c.next_full_xid(),
            oldest_xid: c.xid_limits().oldest,
            oldest_mxid: m.oldest,
            next_mxid: m.next,
        })
    }

    fn xid_status(&self, xid: u32) -> ext::Result<ext::storage::XidStatus> {
        use ext::storage::XidStatus as S;
        ext::host::result((|| {
            let x = self.env()?.xact;
            let c = x.cluster();
            // ponytail: the clog horizon is oldestXid (pg_xact is truncated
            // to it), not TransamVariables->oldestClogXid.
            Ok(if x.is_current(xid) {
                S::Current
            } else if c.xid_in_progress(xid) {
                S::InProgress
            } else if c.xid_did_commit(xid)? {
                S::Committed
            } else {
                S::Aborted
            })
        })())
    }

    fn multixact_update_xid(&self, multi: u32) -> ext::Result<u32> {
        ext::host::result((|| storage::heap::multi_update_xid(self.cluster()?, multi))())
    }

    fn toast_chunks(
        &self,
        rel: &ext::storage::Relation,
        valueid: Oid,
    ) -> ext::Result<Vec<Vec<u8>>> {
        use storage::nbtree::scan::{BT_EQUAL, BtScan, ScanKey};
        ext::host::result((|| {
            let (cat, c) = (self.io()?.cat, self.cluster()?);
            let t = rel.toastrelid;
            let ix = cat
                .indexes_of(t)
                .next()
                .map(|i| i.indexrelid)
                .ok_or_else(|| {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "no valid index found for toast relation with Oid %u", t
                    )
                })?;
            let (loc, ix) = (cat.locator(c, t)?, crate::partsupport::btree(cat, c, ix)?);
            let key = ScanKey {
                attno: 1,
                strategy: BT_EQUAL,
                arg: Some(Datum::from_oid(valueid)),
                cmp: types::builtin("btoidcmp").expect("btoidcmp").into(),
            };
            let mut out = Vec::new();
            for r in BtScan::new(c, &ix, vec![key], false) {
                let (tid, _) = r?;
                if let Some(t) = storage::heapam::read_tuple(c, loc, tid)?
                    && storage::heap::satisfies_toast(&t)
                {
                    out.push(t.data);
                }
            }
            Ok(out)
        })())
    }

    fn index_key_order(
        &self,
        rel: &ext::storage::Relation,
    ) -> ext::Result<Vec<ext::storage::KeyOrder>> {
        use ext::storage::{Comparator, KeyOrder};
        let order = |cmp: types::Support, desc, nulls_first| KeyOrder {
            cmp: Comparator::new(move |a, b| {
                let (a, b) = (
                    ext::host::host_datum(a.clone()),
                    ext::host::host_datum(b.clone()),
                );
                ext::host::result(cmp.compare(&a, &b))
            }),
            desc,
            nulls_first,
        };
        ext::host::result((|| {
            let (cat, c) = (self.io()?.cat, self.cluster()?);
            Ok(match rel.relam {
                403 => (crate::partsupport::btree(cat, c, rel.oid)?.keys)
                    .into_iter()
                    .map(|k| order(k.cmp, k.desc, k.nulls_first))
                    .collect(),
                storage::gin::GIN_AM_OID => {
                    (crate::ginutil::gin_info(cat, c, rel.oid, self)?.ix.cmp)
                        .into_iter()
                        .map(|f| order(f, false, false))
                        .collect()
                }
                _ => {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "index \"%s\" is not a btree",
                        rel.name.as_str()
                    ));
                }
            })
        })())
    }

    fn btree_allequalimage(&self, rel: &ext::storage::Relation) -> ext::Result<bool> {
        ext::host::result(self.io()).map(|io| io.cat.index_allequalimage(rel.oid))
    }

    fn index_deform(
        &self,
        rel: &ext::storage::Relation,
        t: &[u8],
        atts: &[ext::storage::Attribute],
    ) -> ext::Result<Vec<Option<ext::Datum>>> {
        ext::host::result((|| {
            let atts: Vec<storage::Attr> = (atts.iter())
                .map(|a| storage::Attr {
                    name: String::new(),
                    typid: a.typid,
                    len: a.len,
                    byval: a.byval,
                    align: a.align,
                    storage: b'p',
                })
                .collect();
            let mut v = storage::nbtree::deform(t, &atts, atts.len())?;
            let c = self.cluster()?;
            let db = host_locator(rel)?.db;
            storage::dbenc::from_disk(
                || storage::dbenc::of(c, db),
                None,
                &storage::dbenc::no_types,
                &atts,
                &mut v,
            )?;
            Ok(ext::host::opt_datums(&v))
        })())
    }

    fn index_build_scan(
        &self,
        rel: &ext::storage::Relation,
    ) -> ext::Result<Vec<ext::storage::IndexRow>> {
        ext::host::result((|| {
            let io = self.io()?;
            let fcx = crate::exec::funcs::FnCx {
                io,
                argtypes: &[],
                rettype: 0,
                variadic: false,
                collation: 0,
                coldefs: &[],
                funcid: 0,
                scalar: true,
            };
            let mut ecx = crate::brinutil::fn_cx(&fcx)?;
            let heap = io.cat.index(rel.oid).map_or(0, |i| i.indrelid);
            let _restricted = restrict(&mut ecx, heap);
            let rows = crate::indexcmds::index_rows(&ecx, rel.oid, Some(ecx.snapshot))?;
            Ok((rows.into_iter())
                .map(|(tid, v)| (tid, ext::host::opt_datums(&v)))
                .collect())
        })())
    }

    fn heap_tid_visible(&self, rel: &ext::storage::Relation, tid: (u32, u16)) -> ext::Result<bool> {
        ext::host::result((|| {
            let env = self.env()?;
            let x = env.xact;
            let snap = env.snapshot.cloned().unwrap_or_else(|| x.snapshot());
            match storage::heapam::read_tuple(x.cluster(), host_locator(rel)?, tid)? {
                Some(t) => storage::heap::satisfies_mvcc(&t, &snap, x),
                None => Ok(false),
            }
        })())
    }
}

/// Index expressions and predicates run as the table's owner in a
/// security-restricted operation with `search_path = pg_catalog, pg_temp`;
/// hold the guard while they run.
// matches contrib/amcheck/verify_common.c amcheck_lock_relation_and_check
fn restrict<'a>(ecx: &mut crate::exec::ExecCx<'a>, heap: Oid) -> Option<crate::SecRestricted<'a>> {
    let cat = ecx.io.cat;
    let owner = cat.rel(heap)?.relowner;
    let env = ecx.io.env.as_mut()?;
    env.role = owner;
    env.superuser = cat.is_superuser(owner);
    let mut guard = env.session.restricted();
    let level = {
        let mut g = env.guc.guc();
        let level = g.new_nest_level();
        let _ = g.set(
            "search_path",
            Some("pg_catalog, pg_temp"),
            guc::Context::Userset,
            guc::Source::Session,
            guc::Action::Save,
        );
        level
    };
    guard.guc = Some((env.guc, level));
    let temp = env.session.temp_namespace(env.xact);
    if let Ok(sp) = cat.search_path("pg_catalog, pg_temp", owner, temp) {
        ecx.io.sp = env.session.intern_search_path(sp);
    }
    Some(guard)
}

/// An extension's function with the session.
#[derive(Clone, Copy)]
pub struct ExtFn(pub ext::CxFn);

impl ExtFn {
    pub(crate) fn call(self, cx: &ExtCx, args: &[Option<Datum>]) -> Result<Option<Datum>> {
        ext::host::host_result((self.0)(cx, &ext::host::opt_datums(args)))
            .map(|r| r.map(ext::host::host_datum))
    }
}

/// The rows of an extension's set-returning function.
pub(crate) type ExtRows = Box<dyn Iterator<Item = Result<Vec<Option<Datum>>>>>;

/// An extension's set-returning function.
#[derive(Clone, Copy)]
pub struct ExtSetFn(pub ext::CxSetFn);

impl ExtSetFn {
    pub(crate) fn call(self, cx: &ExtCx, args: &[Option<Datum>]) -> Result<ExtRows> {
        let rows = ext::host::host_result((self.0)(cx, &ext::host::opt_datums(args)))?;
        let null_row = cx.null_row;
        Ok(Box::new(rows.map(move |r| {
            let r = ext::host::host_result(r).map(ext::host::host_opt_datums)?;
            Ok(match null_row {
                Some(n) if r.len() == 1 && r[0].is_none() => vec![None; n],
                _ => r,
            })
        })))
    }
}

fn routine_type(t: ObjectType) -> bool {
    matches!(
        t,
        ObjectType::Function | ObjectType::Procedure | ObjectType::Routine | ObjectType::Aggregate
    )
}

/// Whether [`run`] handles `stmt`.
pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateFunction(_) | Stmt::AlterFunction(_) | Stmt::Call(_) | Stmt::Do(_) => true,
        Stmt::Drop(d) => routine_type(d.remove_type),
        Stmt::Rename(r) => routine_type(r.rename_type),
        Stmt::AlterOwner(a) => routine_type(a.object_type),
        Stmt::AlterObjectSchema(a) => routine_type(a.object_type),
        _ => false,
    }
}

/// The command tag of a statement [`run`] handles.
pub fn tag(stmt: &Stmt) -> &'static str {
    let kind = |t: ObjectType| match t {
        ObjectType::Procedure => 1,
        ObjectType::Routine => 2,
        ObjectType::Aggregate => 3,
        _ => 0,
    };
    let pick = |t, v: [&'static str; 4]| v[kind(t)];
    match stmt {
        Stmt::CreateFunction(c) if c.is_procedure => "CREATE PROCEDURE",
        Stmt::CreateFunction(_) => "CREATE FUNCTION",
        Stmt::Call(_) => "CALL",
        Stmt::Do(_) => "DO",
        Stmt::Drop(d) => pick(
            d.remove_type,
            [
                "DROP FUNCTION",
                "DROP PROCEDURE",
                "DROP ROUTINE",
                "DROP AGGREGATE",
            ],
        ),
        Stmt::AlterFunction(a) => pick(
            a.objtype,
            [
                "ALTER FUNCTION",
                "ALTER PROCEDURE",
                "ALTER ROUTINE",
                "ALTER AGGREGATE",
            ],
        ),
        Stmt::Rename(r) => pick(
            r.rename_type,
            [
                "ALTER FUNCTION",
                "ALTER PROCEDURE",
                "ALTER ROUTINE",
                "ALTER AGGREGATE",
            ],
        ),
        Stmt::AlterOwner(a) => pick(
            a.object_type,
            [
                "ALTER FUNCTION",
                "ALTER PROCEDURE",
                "ALTER ROUTINE",
                "ALTER AGGREGATE",
            ],
        ),
        Stmt::AlterObjectSchema(a) => pick(
            a.object_type,
            [
                "ALTER FUNCTION",
                "ALTER PROCEDURE",
                "ALTER ROUTINE",
                "ALTER AGGREGATE",
            ],
        ),
        _ => "???",
    }
}

/// Run a function statement in `ctx.xact`.
pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut r = UtilityResult {
        tag: tag(stmt).into(),
        catalog: None,
        notices: Vec::new(),
        rows: None,
    };
    let writes = !matches!(stmt, Stmt::Call(_) | Stmt::Do(_));
    if writes && ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            tag(stmt)
        ));
    }
    match stmt {
        Stmt::CreateFunction(c) => {
            r.catalog = Some(create_function(&cx, c, ctx, &mut r.notices)?);
        }
        Stmt::Drop(d) => r.catalog = drop_functions(&cx, d, ctx, &mut r.notices)?,
        Stmt::AlterFunction(a) => r.catalog = Some(alter_function(&cx, a, ctx)?),
        Stmt::Rename(rn) => {
            let Some(Node::ObjectWithArgs(owa)) = &rn.object else {
                return Err(crate::analyze::not_supported("this ALTER"));
            };
            let oid = lookup_func_with_args(&cx, rn.rename_type, owa, false)?.unwrap();
            let p = ctx.catalog.proc(oid).unwrap();
            // matches alter.c AlterObjectRename_internal
            check_owner_generic(ctx, p)?;
            crate::opcmds::check_schema_create(cx.cat, ctx, p.pronamespace)?;
            check_no_conflict(&cx, &rn.newname, &p.proargtypes, p.pronamespace)?;
            let vals = vec![("proname", name_datum(&rn.newname))];
            r.catalog = Some(ctx.catalog.alter_proc(ctx.xact, oid, &vals)?);
        }
        Stmt::AlterOwner(a) => {
            let Some(Node::ObjectWithArgs(owa)) = &a.object else {
                return Err(crate::analyze::not_supported("this ALTER"));
            };
            let oid = lookup_func_with_args(&cx, a.object_type, owa, false)?.unwrap();
            let p = ctx.catalog.proc(oid).unwrap();
            let role = role_oid(ctx, &a.newowner)?;
            // matches src/backend/commands/alter.c AlterObjectOwner_internal
            if role != p.proowner && !ctx.superuser {
                check_owner_generic(ctx, p)?;
                if !cx.cat.member_can_set_role(ctx.role, role) {
                    let n = cx
                        .cat
                        .authid(role)
                        .map_or(String::new(), |r| r.rolname.clone());
                    return Err(error!(
                        sqlstate::INSUFFICIENT_PRIVILEGE,
                        "must be able to SET ROLE \"%s\"", n
                    ));
                }
                if !cx.cat.object_aclcheck(
                    catalog::PG_NAMESPACE_RELID,
                    p.pronamespace,
                    role,
                    catalog::ACL_CREATE,
                ) {
                    let nsp = cx
                        .cat
                        .namespace(p.pronamespace)
                        .map_or("", |n| n.nspname.as_str());
                    return Err(crate::aclchk::aclcheck_error(ObjectType::Schema, nsp));
                }
            }
            let vals = vec![("proowner", Some(types::Datum::from_oid(role)))];
            r.catalog = Some(ctx.catalog.alter_proc(ctx.xact, oid, &vals)?);
        }
        Stmt::AlterObjectSchema(a) => {
            let Some(Node::ObjectWithArgs(owa)) = &a.object else {
                return Err(crate::analyze::not_supported("this ALTER"));
            };
            let Some(oid) = lookup_func_with_args(&cx, a.object_type, owa, a.missing_ok)? else {
                return Ok(r);
            };
            let p = ctx.catalog.proc(oid).unwrap();
            // matches alter.c AlterObjectNamespace_oid / _internal
            let nsp = ctx
                .catalog
                .lookup_explicit_namespace(ctx.search_path, &a.newschema, false)?
                .unwrap();
            crate::opcmds::check_schema_create(cx.cat, ctx, nsp)?;
            if cx.cat.temp_backend(nsp).is_some() || cx.cat.temp_backend(p.pronamespace).is_some() {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot move objects into or out of temporary schemas"
                ));
            }
            if nsp != p.pronamespace {
                check_owner_generic(ctx, p)?;
                check_no_conflict(&cx, &p.proname, &p.proargtypes, nsp)?;
                let vals = vec![("pronamespace", Some(types::Datum::from_oid(nsp)))];
                r.catalog = Some(ctx.catalog.alter_proc(ctx.xact, oid, &vals)?);
            }
        }
        Stmt::Call(c) => r.rows = call(&cx, &c.funccall, ctx, &mut r.notices)?,
        Stmt::Do(d) => do_stmt(&cx, d, ctx)?,
        _ => unreachable!(),
    }
    Ok(r)
}

/// A missing language (with stock's hint when an extension of that name is available).
fn no_language(ctx: &QueryCtx, name: &str) -> PgError {
    let e = error!(
        sqlstate::UNDEFINED_OBJECT,
        "language \"%s\" does not exist", name
    );
    if crate::extension::file_exists(&ctx.guc.guc(), name) {
        e.hint(
            "Use CREATE EXTENSION to load the language into the database.",
            errors::args![],
        )
    } else {
        e
    }
}

/// DO (`ExecuteDoStmt`).
fn do_stmt(cx: &Cx, d: &ast::DoStmt, ctx: &QueryCtx) -> Result<()> {
    let (mut code, mut language) = (None, None);
    for a in &d.args {
        let slot = if a.defname == "as" {
            &mut code
        } else {
            &mut language
        };
        if slot.is_some() {
            return Err(conflicting(cx, a));
        }
        *slot = Some(str_arg(a));
    }
    let Some(code) = code else {
        return Err(error!(sqlstate::SYNTAX_ERROR, "no inline code specified"));
    };
    let language = language.unwrap_or("plpgsql");
    let Some(lang) = cx.cat.rows.language.iter().find(|l| l.lanname == language) else {
        return Err(no_language(ctx, language));
    };
    // trusted: USAGE; untrusted: superuser
    if !ctx.superuser
        && (!lang.lanpltrusted
            || !cx.cat.object_aclcheck(
                catalog::PG_LANGUAGE_RELID,
                lang.oid,
                ctx.role,
                catalog::ACL_USAGE,
            ))
    {
        return Err(crate::aclchk::aclcheck_error(
            ObjectType::Language,
            &lang.lanname,
        ));
    }
    if lang.laninline == 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "language \"%s\" does not support inline code execution", &lang.lanname
        ));
    }
    crate::modules::load_for_func(cx.cat, ctx.guc, lang.laninline);
    match crate::spi::language_handler(cx.cat, Some(ctx.session), lang.oid) {
        Some(h) => h.inline(ctx, cx.sql, code),
        None => Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "functions in language \"%s\" are not supported yet", &lang.lanname
        )),
    }
}

fn name_datum(s: &str) -> Option<types::Datum> {
    Some(types::Datum::from_bytes(types::name_padded(s)))
}

fn role_oid(ctx: &QueryCtx, r: &ast::RoleSpec) -> Result<Oid> {
    crate::grantcmds::rolespec_oid(ctx, r, false)
}

/// `object_ownercheck` for a function.
fn check_owner(ctx: &QueryCtx, p: &PgProc) -> Result<()> {
    if crate::aclchk::owns(ctx, p.proowner) {
        return Ok(());
    }
    let what = if p.prokind == b'p' {
        "must be owner of procedure %s"
    } else if p.prokind == b'a' {
        "must be owner of aggregate %s"
    } else {
        "must be owner of function %s"
    };
    Err(PgError::new(
        errors::Severity::Error,
        sqlstate::INSUFFICIENT_PRIVILEGE,
        what,
        args![&p.proname],
    ))
}

/// The owner check of alter.c's generic commands: always says "function".
fn check_owner_generic(ctx: &QueryCtx, p: &PgProc) -> Result<()> {
    if crate::aclchk::owns(ctx, p.proowner) {
        return Ok(());
    }
    Err(crate::aclchk::not_owner_error(
        ObjectType::Function,
        &p.proname,
    ))
}

/// `IsThereFunctionInNamespace`.
pub(crate) fn check_no_conflict(cx: &Cx, name: &str, argtypes: &[Oid], nsp: Oid) -> Result<()> {
    if cx.cat.proc_by_signature(name, argtypes, nsp).is_some() {
        let nspname = cx.cat.namespace(nsp).map_or("", |n| n.nspname.as_str());
        let sig = func_signature(cx, &[name.to_string()], argtypes);
        return Err(error!(
            sqlstate::DUPLICATE_FUNCTION,
            "function %s already exists in schema \"%s\"", sig, nspname
        ));
    }
    Ok(())
}

/// `TypeNameToString`.
pub(crate) fn type_name_to_string(t: &TypeName) -> String {
    let mut s = t.names.join(".");
    if t.pct_type {
        s.push_str("%TYPE");
    }
    if !t.array_bounds.is_empty() {
        s.push_str("[]");
    }
    s
}

/// `func_signature_string`.
pub(crate) fn func_signature(cx: &Cx, name: &[String], argtypes: &[Oid]) -> String {
    let args: Vec<String> = argtypes.iter().map(|&t| cx.format_type(t)).collect();
    format!("{}({})", name.join("."), args.join(", "))
}

/// `LookupTypeName`: the type (None if missing); `%TYPE` is the type of
/// an existing column, with the nuisance NOTICE.
fn lookup_type_oid(cx: &Cx, t: &TypeName, notices: &mut Vec<PgError>) -> Result<Option<Oid>> {
    if !t.pct_type {
        let names: Vec<&str> = t.names.iter().map(String::as_str).collect();
        let typ = cx
            .cat
            .lookup_type_name(cx.sp, &names, !t.array_bounds.is_empty(), false)
            .map_err(|e| cx.pos(e, t.location))?;
        // LookupTypeName validates the modifiers (typenameTypeMod).
        if let Some(o) = typ {
            crate::analyze::ParseState::new(cx).typename_type_mod(o, t)?;
        }
        return Ok(typ);
    }
    let n = &t.names;
    let (cat_name, schema, rel, field) = match n.len() {
        2 => (None, None, &n[0], &n[1]),
        3 => (None, Some(&n[0]), &n[1], &n[2]),
        4 => (Some(&n[0]), Some(&n[1]), &n[2], &n[3]),
        1 => {
            return Err(cx.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "improper %%TYPE reference (too few dotted names): %s",
                    n.join(".")
                ),
                t.location,
            ));
        }
        _ => {
            return Err(cx.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "improper %%TYPE reference (too many dotted names): %s",
                    n.join(".")
                ),
                t.location,
            ));
        }
    };
    let relid = cx
        .cat
        .range_var_get_relid(
            cx.sp,
            cat_name.map(String::as_str),
            schema.map(String::as_str),
            rel,
            false,
        )?
        .unwrap();
    let Some(att) = cx
        .cat
        .attribute_by_name(relid, field)
        .filter(|a| !a.attisdropped)
    else {
        return Err(cx.pos(
            error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" of relation \"%s\" does not exist", field, rel
            ),
            t.location,
        ));
    };
    let typ = att.atttypid;
    notices.push(report!(
        Notice,
        sqlstate::SUCCESSFUL_COMPLETION,
        "type reference %s converted to %s",
        type_name_to_string(t),
        cx.format_type(typ)
    ));
    Ok(Some(typ))
}

/// `LookupTypeName` for a parameter: the type and whether it's a shell.
fn lookup_type(cx: &Cx, t: &TypeName, notices: &mut Vec<PgError>) -> Result<Option<(Oid, bool)>> {
    let typ = lookup_type_oid(cx, t, notices)?;
    Ok(typ.map(|o| (o, !cx.cat.typ(o).is_some_and(|t| t.typisdefined))))
}

/// `format_procedure`: `name(argtypes)`, the name qualified if the
/// function isn't visible.
/// The host's descriptor of an [`ext::Record`] (made by [`ExtCx`]).
fn record_desc(rec: &ext::Record) -> Result<&catalog::record::RowDesc> {
    ext::host::record_desc(rec)
        .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "record has no descriptor"))
}

pub fn format_procedure(cx: &Cx, oid: Oid) -> String {
    let Some(p) = cx.cat.proc(oid) else {
        return oid.to_string();
    };
    let visible = cx
        .sp
        .path
        .iter()
        // FunctionIsVisible does not look in the temp namespace
        .filter(|&&n| {
            !cx.cat
                .namespace(n)
                .is_some_and(|s| s.nspname.starts_with("pg_temp_"))
        })
        .find_map(|&n| cx.cat.proc_by_signature(&p.proname, &p.proargtypes, n))
        .is_some_and(|f| f.oid == oid);
    let quote =
        |s: &str| String::from_utf8_lossy(&types::quote_identifier(s.as_bytes())).into_owned();
    let mut s = if visible {
        quote(&p.proname)
    } else {
        let nsp = cx
            .cat
            .namespace(p.pronamespace)
            .map_or("", |n| n.nspname.as_str());
        format!("{}.{}", quote(nsp), quote(&p.proname))
    };
    let args: Vec<String> = p.proargtypes.iter().map(|&t| cx.format_type(t)).collect();
    s.push('(');
    s.push_str(&args.join(","));
    s.push(')');
    s
}

/// `errorConflictingDefElem`.
fn conflicting(cx: &Cx, d: &DefElem) -> PgError {
    cx.pos(
        error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
        d.location,
    )
}

/// The options CREATE and ALTER FUNCTION share
/// (`compute_common_attribute`).
#[derive(Default)]
struct Common<'a> {
    volatility: Option<&'a DefElem>,
    strict: Option<&'a DefElem>,
    security: Option<&'a DefElem>,
    leakproof: Option<&'a DefElem>,
    set: Vec<&'a ast::VariableSetStmt>,
    cost: Option<&'a DefElem>,
    rows: Option<&'a DefElem>,
    support: Option<&'a DefElem>,
    parallel: Option<&'a DefElem>,
}

impl<'a> Common<'a> {
    /// `Ok(false)` if `d` isn't a common option.
    fn take(&mut self, cx: &Cx, is_procedure: bool, d: &'a DefElem) -> Result<bool> {
        let slot = match d.defname.as_str() {
            "volatility" => &mut self.volatility,
            "strict" => &mut self.strict,
            "security" => {
                if self.security.is_some() {
                    return Err(conflicting(cx, d));
                }
                self.security = Some(d);
                return Ok(true);
            }
            "leakproof" => &mut self.leakproof,
            "set" => {
                if let Some(Node::Stmt(s)) = &d.arg
                    && let Stmt::VariableSet(v) = &**s
                {
                    self.set.push(v);
                }
                return Ok(true);
            }
            "cost" => &mut self.cost,
            "rows" => &mut self.rows,
            "support" => &mut self.support,
            "parallel" => &mut self.parallel,
            _ => return Ok(false),
        };
        if is_procedure {
            return Err(cx.pos(
                error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "invalid attribute in procedure definition"
                ),
                d.location,
            ));
        }
        if slot.is_some() {
            return Err(conflicting(cx, d));
        }
        *slot = Some(d);
        Ok(true)
    }
}

fn str_arg(d: &DefElem) -> &str {
    match &d.arg {
        Some(Node::String(s)) => s,
        _ => "",
    }
}

fn bool_arg(d: &DefElem) -> bool {
    matches!(d.arg, Some(Node::Boolean(true)) | Some(Node::Integer(1..)))
}

/// `defGetNumeric`.
fn num_arg(d: &DefElem) -> Result<f64> {
    match &d.arg {
        Some(Node::Integer(i)) => Ok(*i as f64),
        Some(Node::Float(f)) => Ok(f.parse().unwrap_or(0.0)),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a numeric value", &d.defname
        )),
    }
}

/// `interpret_func_volatility` / `interpret_func_parallel`.
fn volatility(d: &DefElem) -> u8 {
    match str_arg(d) {
        "immutable" => b'i',
        "stable" => b's',
        _ => b'v',
    }
}

fn parallel(d: &DefElem) -> Result<u8> {
    match str_arg(d) {
        "safe" => Ok(b's'),
        "unsafe" => Ok(b'u'),
        "restricted" => Ok(b'r'),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "parameter \"parallel\" must be SAFE, RESTRICTED, or UNSAFE"
        )),
    }
}

/// `interpret_func_support`.
fn support(cx: &Cx, ctx: &QueryCtx, d: &DefElem) -> Result<Oid> {
    let names: Vec<String> = match &d.arg {
        Some(Node::List(l)) => l
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        Some(Node::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    };
    let nm: Vec<&str> = names.iter().map(String::as_str).collect();
    let (cands, _) = cx
        .cat
        .func_candidates(cx.sp, &nm, Some(1), Default::default())?;
    let found = cands
        .iter()
        .find(|c| c.args == [INTERNAL] && cx.cat.proc(c.oid).is_some_and(|p| p.prokind != b'p'));
    let Some(f) = found else {
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "function %s does not exist",
            func_signature(cx, &names, &[INTERNAL])
        ));
    };
    if cx.cat.proc(f.oid).map(|p| p.prorettype) != Some(INTERNAL) {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "support function %s must return type %s",
            names.join("."),
            "internal"
        ));
    }
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to specify a support function"
        ));
    }
    Ok(f.oid)
}

/// `update_proconfig_value`: `name=value` entries.
fn proconfig(
    cx: &Cx,
    ctx: &QueryCtx,
    mut cur: Option<Vec<String>>,
    set: &[&ast::VariableSetStmt],
) -> Result<Option<Vec<String>>> {
    use ast::VariableSetKind as K;
    for s in set {
        let name = s.name.clone().unwrap_or_default().to_lowercase();
        if s.kind == K::ResetAll {
            cur = None;
            continue;
        }
        let value = if matches!(s.kind, K::Value | K::Multi) {
            let mut a = Vec::new();
            for n in &s.args {
                a.push(match n {
                    Node::AConst(ast::AConst { val, .. }) => match val {
                        None => guc::SetArg::Null,
                        Some(ast::Value::Integer(i)) => guc::SetArg::Int(*i),
                        Some(ast::Value::Float(f)) => guc::SetArg::Float(f.clone()),
                        Some(ast::Value::String(s) | ast::Value::BitString(s)) => {
                            guc::SetArg::Str(s.clone())
                        }
                        Some(ast::Value::Boolean(b)) => guc::SetArg::Str(b.to_string()),
                    },
                    _ => return Err(crate::analyze::not_supported("this SET value")),
                });
            }
            ctx.guc.guc().flatten_set_args(&name, &a)?
        } else {
            None
        };
        // validate_option_array_item: a bad text search configuration is a NOTICE here
        if let Some(val) = &value
            && crate::varcmds::check_ts_config_setting(cx.cat, cx.sp, &name, val).is_err()
        {
            // session notices survive the error that follows
            ctx.session.notices.borrow_mut().push(report!(
                Notice,
                sqlstate::UNDEFINED_OBJECT,
                "text search configuration \"%s\" does not exist",
                val.as_str()
            ));
        }
        // GUCArrayAdd / GUCArrayDelete: canonical name, replaced in place
        let name = guc::Guc::definition(&name).map_or(name.as_str(), |d| d.name);
        let mut v: Vec<String> = cur.take().unwrap_or_default();
        let at = v.iter().position(|e| e.split('=').next() == Some(name));
        match (value, at) {
            (Some(val), Some(i)) => v[i] = format!("{name}={val}"),
            (Some(val), None) => v.push(format!("{name}={val}")),
            (None, Some(i)) => {
                v.remove(i);
            }
            (None, None) => {}
        }
        cur = (!v.is_empty()).then_some(v);
    }
    Ok(cur)
}

/// What `interpret_function_parameter_list` produces.
struct Params {
    in_types: Vec<Oid>,
    in_names: Vec<Option<String>>,
    all_types: Vec<Oid>,
    modes: Vec<u8>,
    names: Vec<String>,
    have_names: bool,
    defaults: Vec<Expr>,
    variadic: Oid,
    out_count: usize,
    /// `requiredResultType`.
    required: Oid,
}

fn interpret_parameters(
    cx: &Cx,
    ctx: &QueryCtx,
    params: &[ast::FunctionParameter],
    lang: Oid,
    is_procedure: bool,
    notices: &mut Vec<PgError>,
) -> Result<Params> {
    let mut p = Params {
        in_types: Vec::new(),
        in_names: Vec::new(),
        all_types: Vec::new(),
        modes: Vec::new(),
        names: Vec::new(),
        have_names: false,
        defaults: Vec::new(),
        variadic: 0,
        out_count: 0,
        required: 0,
    };
    let mut var_count = 0;
    let mut have_defaults = false;
    let invalid = |msg: &'static str, loc| {
        cx.pos(
            PgError::new(
                errors::Severity::Error,
                sqlstate::INVALID_FUNCTION_DEFINITION,
                msg,
                vec![],
            ),
            loc,
        )
    };
    for (i, fp) in params.iter().enumerate() {
        let mode = if fp.mode == M::Default {
            M::In
        } else {
            fp.mode
        };
        let t = &fp.arg_type;
        let toid = match lookup_type(cx, t, notices)? {
            Some((o, shell)) => {
                if shell {
                    if lang == SQL_LANGUAGE_ID {
                        return Err(cx.pos(
                            error!(
                                sqlstate::INVALID_FUNCTION_DEFINITION,
                                "SQL function cannot accept shell type %s",
                                type_name_to_string(t)
                            ),
                            t.location,
                        ));
                    }
                    notices.push(cx.pos(
                        report!(
                            Notice,
                            sqlstate::WRONG_OBJECT_TYPE,
                            "argument type %s is only a shell",
                            type_name_to_string(t)
                        ),
                        t.location,
                    ));
                }
                o
            }
            None => {
                return Err(cx.pos(
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "type %s does not exist",
                        type_name_to_string(t)
                    ),
                    t.location,
                ));
            }
        };
        crate::aclchk::check_type_usage(ctx, cx.cat, toid)?;
        if t.setof {
            return Err(invalid(
                if is_procedure {
                    "procedures cannot accept set arguments"
                } else {
                    "functions cannot accept set arguments"
                },
                fp.location,
            ));
        }
        let is_input = !matches!(mode, M::Out | M::Table);
        if is_input {
            if var_count > 0 {
                return Err(invalid(
                    "VARIADIC parameter must be the last input parameter",
                    fp.location,
                ));
            }
            p.in_types.push(toid);
            p.in_names.push(fp.name.clone().filter(|n| !n.is_empty()));
        }
        if !matches!(mode, M::In | M::Variadic) {
            if is_procedure {
                if var_count > 0 {
                    return Err(invalid(
                        "VARIADIC parameter must be the last parameter",
                        fp.location,
                    ));
                }
                p.required = RECORD;
            } else if p.out_count == 0 {
                p.required = toid;
            }
            p.out_count += 1;
        }
        if mode == M::Variadic {
            p.variadic = toid;
            var_count += 1;
            let ok = matches!(
                toid,
                catalog::pseudo::ANYARRAY
                    | catalog::pseudo::ANYCOMPATIBLEARRAY
                    | catalog::pseudo::ANY
            ) || cx.cat.element_type(toid) != 0;
            if !ok {
                return Err(invalid("VARIADIC parameter must be an array", fp.location));
            }
        }
        p.all_types.push(toid);
        p.modes.push(match mode {
            M::Out => b'o',
            M::InOut => b'b',
            M::Variadic => b'v',
            M::Table => b't',
            _ => b'i',
        });
        match fp.name.as_deref().filter(|n| !n.is_empty()) {
            Some(n) => {
                for prev in &params[..i] {
                    let pm = if prev.mode == M::Default {
                        M::In
                    } else {
                        prev.mode
                    };
                    let in_ = |m: M| matches!(m, M::In | M::Variadic);
                    let out = |m: M| matches!(m, M::Out | M::Table);
                    if (in_(mode) && out(pm)) || (in_(pm) && out(mode)) {
                        continue;
                    }
                    if prev.name.as_deref() == Some(n) {
                        return Err(cx.pos(
                            error!(
                                sqlstate::INVALID_FUNCTION_DEFINITION,
                                "parameter name \"%s\" used more than once", n
                            ),
                            fp.location,
                        ));
                    }
                }
                p.names.push(n.to_string());
                p.have_names = true;
            }
            None => p.names.push(String::new()),
        }
        if let Some(d) = &fp.defexpr {
            if !is_input {
                return Err(invalid(
                    "only input parameters can have default values",
                    fp.location,
                ));
            }
            let mut ps = ParseState::new(cx);
            let e = ps.with_kind(ExprKind::ColumnDefault, |ps| ps.transform_expr(d))?;
            let mut e = cx.coerce_to_specific_type(e, toid, "DEFAULT")?;
            crate::analyze::collate::assign_expr_collations(cx.cat, &mut e);
            if !e.vars().is_empty() {
                return Err(cx.pos(
                    error!(
                        sqlstate::INVALID_COLUMN_REFERENCE,
                        "cannot use table references in parameter default value"
                    ),
                    fp.location,
                ));
            }
            p.defaults.push(e);
            have_defaults = true;
        } else {
            if is_input && have_defaults {
                return Err(invalid(
                    "input parameters after one with a default value must also have defaults",
                    fp.location,
                ));
            }
            if is_procedure && have_defaults {
                return Err(invalid(
                    "procedure OUT parameters cannot appear after one with a default value",
                    fp.location,
                ));
            }
        }
    }
    if p.out_count > 1 {
        p.required = RECORD;
    }
    Ok(p)
}

fn is_polymorphic(t: Oid) -> bool {
    crate::analyze::is_polymorphic(t)
}

/// `check_valid_polymorphic_signature`: the detail message when a
/// polymorphic `ret` can't be deduced from `args`.
pub(crate) fn polymorphic_signature_detail(cx: &Cx, ret: Oid, args: &[Oid]) -> Option<Msg> {
    use catalog::pseudo::*;
    let fam1 = |t: Oid| {
        matches!(
            t,
            ANYELEMENT | ANYARRAY | ANYNONARRAY | ANYENUM | ANYRANGE | ANYMULTIRANGE
        )
    };
    let fam2 = |t: Oid| {
        matches!(
            t,
            ANYCOMPATIBLE
                | ANYCOMPATIBLEARRAY
                | ANYCOMPATIBLENONARRAY
                | ANYCOMPATIBLERANGE
                | ANYCOMPATIBLEMULTIRANGE
        )
    };
    let detail: Option<&'static str> = if matches!(ret, ANYRANGE | ANYMULTIRANGE) {
        (!args.iter().any(|&a| matches!(a, ANYRANGE | ANYMULTIRANGE))).then_some(
            "A result of type %s requires at least one input of type anyrange or anymultirange.",
        )
    } else if matches!(ret, ANYCOMPATIBLERANGE | ANYCOMPATIBLEMULTIRANGE) {
        (!args.iter().any(|&a| matches!(a, ANYCOMPATIBLERANGE | ANYCOMPATIBLEMULTIRANGE))).then_some(
            "A result of type %s requires at least one input of type anycompatiblerange or anycompatiblemultirange.",
        )
    } else if fam1(ret) {
        (!args.iter().any(|&a| fam1(a))).then_some(
            "A result of type %s requires at least one input of type anyelement, anyarray, anynonarray, anyenum, anyrange, or anymultirange.",
        )
    } else if fam2(ret) {
        (!args.iter().any(|&a| fam2(a))).then_some(
            "A result of type %s requires at least one input of type anycompatible, anycompatiblearray, anycompatiblenonarray, anycompatiblerange, or anycompatiblemultirange.",
        )
    } else {
        None
    };
    detail.map(|d| Msg {
        id: d,
        args: args![cx.format_type(ret)],
    })
}

/// `check_valid_polymorphic_signature` / `check_valid_internal_signature`.
fn check_signature(cx: &Cx, ret: Oid, args: &[Oid]) -> Result<()> {
    if let Some(d) = polymorphic_signature_detail(cx, ret, args) {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "cannot determine result data type"
        )
        .detail("%s", vec![Arg::Msg(d)]));
    }
    if ret == INTERNAL && !args.contains(&INTERNAL) {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "unsafe use of pseudo-type \"internal\""
        )
        .detail(
            "%s",
            vec![Arg::Msg(Msg::new(
                "A result of type internal requires at least one input of type internal.",
            ))],
        ));
    }
    Ok(())
}

/// `function_parse_error_transpose` + `match_prosrc_to_query`: an error
/// position in `prosrc` as one in the CREATE statement `sql`, or none.
pub fn transpose(sql: &str, prosrc: &str, pos: u32) -> Option<u32> {
    let mut found = None;
    let b = sql.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        let rest = &sql[i + 1..];
        let m = if c == b'$' && rest.starts_with(prosrc) && rest[prosrc.len()..].starts_with('$') {
            Some(pos)
        } else if c == b'\'' {
            // A quoted literal: '' and \ take two characters each.
            let mut lit = rest.chars().peekable();
            let mut newcp = pos as i64;
            let mut cursor = pos as i64;
            let mut ok = true;
            for pc in prosrc.chars() {
                cursor -= 1;
                let mut lc = lit.next();
                if lc == Some('\\') || (lc == Some('\'') && lit.peek() == Some(&'\'')) {
                    lc = lit.next();
                    if cursor > 0 {
                        newcp += 1;
                    }
                } else if lc == Some('\'') {
                    ok = false;
                    break;
                }
                if lc != Some(pc) {
                    ok = false;
                    break;
                }
            }
            let closes = ok && lit.next() == Some('\'') && lit.peek() != Some(&'\'');
            closes.then_some(newcp as u32)
        } else {
            None
        };
        if !sql.is_char_boundary(i + 1) {
            continue;
        }
        if let Some(m) = m {
            if found.is_some() {
                return None;
            }
            found = Some(sql[..i + 1].chars().count() as u32 + m);
        }
    }
    found
}

/// CREATE [OR REPLACE] FUNCTION / PROCEDURE.
fn create_function(
    cx: &Cx,
    s: &ast::CreateFunctionStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let mut shell_snap = None;
    let mut cat = cx.cat;
    // QualifiedNameGetCreationNamespace
    let names: Vec<&str> = s.funcname.iter().map(String::as_str).collect();
    let (schema, funcname) = cat.deconstruct_qualified_name(&names)?;
    let namespace = match schema {
        Some(sch) => cat.lookup_explicit_namespace(cx.sp, sch, false)?.unwrap(),
        None => cx.sp.creation.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_SCHEMA,
                "no schema has been selected to create in"
            )
        })?,
    };
    crate::opcmds::check_schema_create(cat, ctx, namespace)?;

    // compute_function_attributes
    let (mut as_item, mut lang_item, mut window_item) = (None, None, None);
    let mut transform_item: Option<&DefElem> = None;
    let mut common = Common::default();
    for d in &s.options {
        match d.defname.as_str() {
            "as" | "language" | "window" => {
                let slot = match d.defname.as_str() {
                    "as" => &mut as_item,
                    "language" => &mut lang_item,
                    _ => &mut window_item,
                };
                if slot.is_some() {
                    return Err(conflicting(cx, d));
                }
                if d.defname == "window" && s.is_procedure {
                    return Err(cx.pos(
                        error!(
                            sqlstate::INVALID_FUNCTION_DEFINITION,
                            "invalid attribute in procedure definition"
                        ),
                        d.location,
                    ));
                }
                *slot = Some(d);
            }
            "transform" => {
                if transform_item.is_some() {
                    return Err(conflicting(cx, d));
                }
                transform_item = Some(d);
            }
            _ => {
                if !common.take(cx, s.is_procedure, d)? {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "option \"%s\" not recognized", &d.defname
                    ));
                }
            }
        }
    }
    let lang_name = match lang_item {
        Some(d) => str_arg(d).to_string(),
        None if s.sql_body.is_some() => "sql".into(),
        None => {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "no language specified"
            ));
        }
    };
    let lang = cat
        .language_by_name(&lang_name)
        .ok_or_else(|| no_language(ctx, &lang_name))?;
    let lang_oid = lang.oid;
    if lang.lanpltrusted
        && !ctx.superuser
        && !cat.object_aclcheck(
            catalog::PG_LANGUAGE_RELID,
            lang_oid,
            ctx.role,
            catalog::ACL_USAGE,
        )
    {
        // trusted language: USAGE needed
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for language %s", &lang_name
        ));
    }
    if !lang.lanpltrusted && !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for language %s", &lang_name
        ));
    }
    // the TRANSFORM FOR TYPE list: base element types, and the transforms
    // the function then depends on
    let mut trftypes: Option<Vec<Oid>> = None;
    let mut trfoids = Vec::new();
    if let Some(Node::List(l)) = transform_item.and_then(|d| d.arg.as_ref()) {
        let mut types = Vec::new();
        for n in l {
            let Node::TypeName(t) = n else { continue };
            let names: Vec<&str> = t.names.iter().map(String::as_str).collect();
            let typeid = cat.typename_type_id(cx.sp, &names, !t.array_bounds.is_empty())?;
            let elt = cat.element_type(cat.base_type(typeid));
            let typeid = if elt != 0 { elt } else { typeid };
            // get_transform_oid
            let trf = cat
                .transform_by_type_lang(typeid, lang_oid)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "transform for type %s language \"%s\" does not exist",
                        crate::analyze::format_type_be(cat, cx.sp, typeid),
                        &lang_name
                    )
                })?;
            types.push(typeid);
            trfoids.push(trf.oid);
        }
        trftypes = Some(types);
    }
    let is_window = window_item.is_some_and(bool_arg);
    let strict = common.strict.is_some_and(bool_arg);
    let secdef = common.security.is_some_and(bool_arg);
    let leakproof = common.leakproof.is_some_and(bool_arg);
    let volatile = common.volatility.map_or(b'v', volatility);
    let par = common.parallel.map(parallel).transpose()?.unwrap_or(b'u');
    let config = proconfig(cx, ctx, None, &common.set)?;
    let mut cost = match common.cost {
        Some(d) => {
            let c = num_arg(d)?;
            if c <= 0.0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "COST must be positive"
                ));
            }
            c
        }
        None => -1.0,
    };
    let mut rows = match common.rows {
        Some(d) => {
            let r = num_arg(d)?;
            if r <= 0.0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "ROWS must be positive"
                ));
            }
            r
        }
        None => -1.0,
    };
    let support_oid = common
        .support
        .map(|d| support(cx, ctx, d))
        .transpose()?
        .unwrap_or(0);
    if leakproof && !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "only superuser can define a leakproof function"
        ));
    }

    let params = interpret_parameters(cx, ctx, &s.parameters, lang_oid, s.is_procedure, notices)?;
    let (rettype, retset) = if s.is_procedure {
        (
            if params.required != 0 {
                params.required
            } else {
                VOID
            },
            false,
        )
    } else if let Some(rt) = &s.return_type {
        // compute_return_type
        // (compute_return_type looks the type up with no ParseState: no position)
        let t = lookup_type_oid(cx, rt, notices).map_err(|mut e| {
            e.position = None;
            e
        })?;
        let t = match t {
            Some(t) => {
                if !cat.typ(t).is_some_and(|t| t.typisdefined) {
                    if lang_oid == SQL_LANGUAGE_ID {
                        return Err(error!(
                            sqlstate::INVALID_FUNCTION_DEFINITION,
                            "SQL function cannot return shell type %s",
                            type_name_to_string(rt)
                        ));
                    }
                    notices.push(report!(
                        Notice,
                        sqlstate::WRONG_OBJECT_TYPE,
                        "return type %s is only a shell",
                        type_name_to_string(rt)
                    ));
                }
                t
            }
            None => {
                let shell = !rt.pct_type
                    && rt.array_bounds.is_empty()
                    && rt.typmods.is_empty()
                    && (lang_oid == INTERNAL_LANGUAGE_ID || lang_oid == C_LANGUAGE_ID);
                if !shell {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "type \"%s\" does not exist",
                        type_name_to_string(rt)
                    ));
                }
                // a function returning an undefined type makes a shell
                // (compute_return_type)
                let (ns, name) = crate::typecmds::creation_namespace(cx, &rt.names)?;
                notices.push(
                    report!(
                        Notice,
                        sqlstate::UNDEFINED_OBJECT,
                        "type \"%s\" is not yet defined",
                        name.as_str()
                    )
                    .detail("Creating a shell type definition.", vec![]),
                );
                let (oid, snap) = cat.create_shell_type(ctx.xact, &name, ns, ctx.role)?;
                cat = shell_snap.insert(snap);
                ctx.xact.command_counter_increment()?;
                oid
            }
        };
        crate::aclchk::check_type_usage(ctx, cat, t)?;
        if params.required != 0 && t != params.required {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "function result type must be %s because of OUT parameters",
                cx.format_type(params.required)
            ));
        }
        (t, rt.setof)
    } else if params.required != 0 {
        (params.required, false)
    } else {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "function result type must be specified"
        ));
    };

    // interpret_AS_clause
    let as_list: Vec<String> = match as_item.and_then(|d| d.arg.as_ref()) {
        Some(Node::List(l)) => l
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    if s.sql_body.is_none() && as_item.is_none() {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "no function body specified"
        ));
    }
    if s.sql_body.is_some() && as_item.is_some() {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "duplicate function body specified"
        ));
    }
    if s.sql_body.is_some() && lang_oid != SQL_LANGUAGE_ID {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "inline SQL function body only valid for language SQL"
        ));
    }
    let fparams = FnParams {
        fname: funcname.to_string(),
        argtypes: params.in_types.clone(),
        argnames: params.in_names.clone(),
        collation: 0,
    };
    let (prosrc, probin, body_queries) = if lang_oid == C_LANGUAGE_ID {
        let probin = as_list.first().cloned().unwrap_or_default();
        let src = match as_list.get(1) {
            Some(s) if s != "-" => s.clone(),
            _ => funcname.to_string(),
        };
        (src, Some(probin), None)
    } else if let Some(body) = &s.sql_body {
        if params.in_types.iter().any(|&t| is_polymorphic(t)) {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "SQL function with unquoted function body cannot have polymorphic arguments"
            ));
        }
        let bcx = Cx {
            cat,
            sp: cx.sp,
            dt: cx.dt,
            sql: cx.sql,
            params: Some(&fparams),
            warnings: Default::default(),
            opened: Default::default(),
        };
        let (stmts, is_list): (Vec<&Stmt>, bool) = match body {
            Node::Stmt(st) => (vec![&**st], false),
            Node::List(l) => match l.first() {
                Some(Node::List(inner)) => (
                    inner
                        .iter()
                        .filter_map(|n| match n {
                            Node::Stmt(s) => Some(&**s),
                            _ => None,
                        })
                        .collect(),
                    true,
                ),
                _ => (Vec::new(), true),
            },
            _ => (Vec::new(), true),
        };
        let mut qs = Vec::new();
        for st in stmts {
            // functioncmds.c interpret_AS_clause: a utility statement
            if !crate::handles(st)
                && let Some(tag) = crate::evtrig::create_command_tag(st)
            {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "%s is not yet supported in unquoted SQL function body",
                    tag.as_str()
                ));
            }
            let q = crate::analyze::analyze(&bcx, st)?;
            qs.push(q);
        }
        (String::new(), None, Some((qs, is_list)))
    } else {
        if as_list.len() != 1 {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "only one AS item needed for language \"%s\"", &lang_name
            ));
        }
        let mut src = as_list[0].clone();
        if lang_oid == INTERNAL_LANGUAGE_ID && src.is_empty() {
            src = funcname.to_string();
        }
        (src, None, None)
    };
    if cost < 0.0 {
        cost = if lang_oid == INTERNAL_LANGUAGE_ID || lang_oid == C_LANGUAGE_ID {
            1.0
        } else {
            100.0
        };
    }
    if rows < 0.0 {
        rows = if retset { 1000.0 } else { 0.0 };
    } else if !retset {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "ROWS is not applicable when function does not return a set"
        ));
    }
    let sqlbody = match &body_queries {
        Some((qs, false)) => Some(crate::nodes::out::query_to_string(cat, &qs[0], true)?),
        Some((qs, true)) => Some(crate::nodes::out::body_to_string(cat, qs)?),
        None => None,
    };

    // ProcedureCreate
    if params.in_types.len() > FUNC_MAX_ARGS {
        return Err(error!(
            sqlstate::TOO_MANY_ARGUMENTS,
            "functions cannot have more than %d arguments", FUNC_MAX_ARGS as i32
        ));
    }
    check_signature(cx, rettype, &params.in_types)?;
    let has_modes = params.out_count > 0 || params.variadic != 0;
    if has_modes {
        for (i, &t) in params.all_types.iter().enumerate() {
            if !matches!(params.modes[i], b'i' | b'v') {
                check_signature(cx, t, &params.in_types)?;
            }
        }
    }
    let provariadic = match params.variadic {
        0 => 0,
        catalog::pseudo::ANY => catalog::pseudo::ANY,
        catalog::pseudo::ANYARRAY => catalog::pseudo::ANYELEMENT,
        catalog::pseudo::ANYCOMPATIBLEARRAY => catalog::pseudo::ANYCOMPATIBLE,
        t => cat.element_type(t),
    };
    let kind = if s.is_procedure {
        b'p'
    } else if is_window {
        b'w'
    } else {
        b'f'
    };
    let mut expr_deps = Vec::new();
    for d in &params.defaults {
        expr_deps.extend(crate::utility::expr_references(cat, d)?);
    }
    let mut body_deps = Vec::new();
    if let Some((qs, _)) = &body_queries {
        // recordDependencyOnExpr over the body (pg_proc.c ProcedureCreate)
        body_deps = crate::view::queries_references(cat, &qs.iter().collect::<Vec<_>>())?;
    }
    // matches src/backend/catalog/pg_proc.c ProcedureCreate: USAGE on the
    // types the body and the defaults use
    crate::aclchk::check_usage_on_types(ctx, cat, &body_deps)?;
    crate::aclchk::check_usage_on_types(ctx, cat, &expr_deps)?;
    expr_deps.extend(trfoids.iter().map(|&t| (catalog::PG_TRANSFORM, t, 0)));
    expr_deps.extend(body_deps);
    // matches pg_proc.c ProcedureCreate: warn about a dependency on a temporary object
    // (find_temp_object), unless the function itself is temporary.
    let temp_ns = cat
        .namespace(namespace)
        .is_some_and(|n| n.nspname.starts_with("pg_temp_"));
    let temp = expr_deps.iter().find_map(|&(c, o, _)| {
        (c == 1259 /* pg_class */
            && cat
                .rel(o)
                .is_some_and(|r| r.relpersistence == b't' && !temp_ns))
        .then_some(o)
    });
    // the return and parameter types come first in ProcedureCreate's list
    let temp_type = std::iter::once(rettype)
        .chain(if has_modes {
            params.all_types.iter().copied()
        } else {
            params.in_types.iter().copied()
        })
        .find(|&t| {
            !temp_ns
                && cat.typ(t).is_some_and(|ty| {
                    cat.namespace(ty.typnamespace)
                        .is_some_and(|n| n.nspname.starts_with("pg_temp_"))
                })
        });
    if let Some(t) = temp_type {
        ctx.session.notices.borrow_mut().push(
            report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "function \"%s\" will be effectively temporary",
                funcname
            )
            .detail(
                "It depends on temporary %s.",
                vec![Arg::Msg(Msg {
                    id: "type %s",
                    args: vec![Arg::from(cx.format_type(t))],
                })],
            ),
        );
    } else if let Some(t) = temp {
        let kind = match cat.rel(t).map(|r| r.relkind) {
            Some(b'v') => "view %s",
            Some(b'S') => "sequence %s",
            _ => "table %s",
        };
        ctx.session.notices.borrow_mut().push(
            report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "function \"%s\" will be effectively temporary",
                funcname
            )
            .detail(
                "It depends on temporary %s.",
                vec![Arg::Msg(Msg {
                    id: kind,
                    args: vec![Arg::from(cat.rel(t).map_or("", |r| r.relname.as_str()))],
                })],
            ),
        );
    }
    let def = ProcDef {
        name: funcname.to_string(),
        namespace,
        owner: ctx.role,
        lang: lang_oid,
        cost: cost as f32,
        rows: rows as f32,
        variadic: provariadic,
        support: support_oid,
        kind,
        secdef,
        leakproof,
        strict,
        retset,
        volatile,
        parallel: par,
        rettype,
        argtypes: params.in_types.clone(),
        allargtypes: has_modes.then(|| params.all_types.clone()),
        argmodes: has_modes.then(|| params.modes.clone()),
        argnames: params.have_names.then(|| params.names.clone()),
        ndefaults: params.defaults.len() as i16,
        argdefaults: (!params.defaults.is_empty())
            .then(|| crate::nodes::out::list_to_string(&params.defaults)),
        trftypes,
        prosrc,
        probin,
        sqlbody,
        config,
        expr_deps,
    };
    let (oid, snap) = match cat.proc_by_signature(funcname, &params.in_types, namespace) {
        Some(old) => {
            if !s.replace {
                return Err(error!(
                    sqlstate::DUPLICATE_FUNCTION,
                    "function \"%s\" already exists with same argument types", funcname
                ));
            }
            check_replace(cx, ctx, old, &def, &params)?;
            crate::extension::check_replace_in_current_extension(cx, ctx, (1255, old.oid, 0))?;
            (old.oid, cat.replace_proc(ctx.xact, old.oid, &def)?)
        }
        None => cat.create_proc(ctx.xact, &def)?,
    };
    ctx.xact.command_counter_increment()?;
    // matches src/backend/catalog/pg_proc.c ProcedureCreate: the validator runs with the
    // function's SET items applied at a new GUC nest level.
    let level = match &def.config {
        Some(items) if ctx.guc.guc().bool("check_function_bodies") => {
            let mut g = ctx.guc.guc();
            let level = g.new_nest_level();
            let sc = if ctx.superuser {
                guc::Context::Suset
            } else {
                guc::Context::Userset
            };
            if let Err(e) =
                crate::varcmds::set_function_items(&mut g, cx.cat, cx.sp, items, sc, ctx.role)
            {
                g.end_nest_level(false, level);
                return Err(e);
            }
            Some(level)
        }
        _ => None,
    };
    // a SET search_path item: the validator resolves names with it
    let sp = level.and_then(|_| {
        let path = ctx.guc.guc().str("search_path").to_string();
        let temp = ctx.session.temp_namespace(ctx.xact);
        (snap.search_path(&path, ctx.role, temp).ok()).map(|sp| ctx.session.intern_search_path(sp))
    });
    let (vcx, vctx);
    let outer = cx;
    let (cx, ctx) = match sp {
        Some(sp) => {
            vcx = Cx {
                cat: cx.cat,
                sp,
                sql: cx.sql,
                dt: cx.dt,
                params: cx.params,
                warnings: Default::default(),
                opened: Default::default(),
            };
            vctx = QueryCtx {
                search_path: sp,
                ..*ctx
            };
            (&vcx, &vctx)
        }
        None => (cx, ctx),
    };
    let r = validate(cx, ctx, &snap, oid, body_queries.as_ref().map(|b| &b.0));
    if !std::ptr::eq(cx, outer) {
        outer.warnings.borrow_mut().extend(cx.take_warnings());
    }
    if let Some(level) = level {
        ctx.guc.guc().end_nest_level(false, level);
    }
    r?;
    Ok(snap)
}

/// ProcedureCreate's checks before replacing `old` with `new`.
fn check_replace(
    cx: &Cx,
    ctx: &QueryCtx,
    old: &PgProc,
    new: &ProcDef,
    params: &Params,
) -> Result<()> {
    check_owner(ctx, old)?;
    if old.prokind != new.kind {
        let detail = match old.prokind {
            b'a' => Some("\"%s\" is an aggregate function."),
            b'f' => Some("\"%s\" is a function."),
            b'p' => Some("\"%s\" is a procedure."),
            b'w' => Some("\"%s\" is a window function."),
            _ => None,
        };
        let mut e = error!(sqlstate::WRONG_OBJECT_TYPE, "cannot change routine kind");
        if let Some(d) = detail {
            e = e.detail(d, args![&new.name]);
        }
        return Err(e);
    }
    let dropcmd = if new.kind == b'p' {
        "DROP PROCEDURE"
    } else {
        "DROP FUNCTION"
    };
    let hint = |e: PgError| {
        e.hint(
            "Use %s %s first.",
            args![dropcmd, format_procedure(cx, old.oid)],
        )
    };
    if new.rettype != old.prorettype || new.retset != old.proretset {
        let e = if new.kind == b'p' {
            error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "cannot change whether a procedure has output parameters"
            )
        } else {
            error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "cannot change return type of existing function"
            )
        };
        return Err(hint(e));
    }
    if new.rettype == RECORD {
        let outs = |modes: Option<&[u8]>, types: Option<&[Oid]>| -> Vec<Oid> {
            match (modes, types) {
                (Some(m), Some(t)) => m
                    .iter()
                    .zip(t)
                    .filter(|(m, _)| matches!(m, b'o' | b'b' | b't'))
                    .map(|(_, &t)| t)
                    .collect(),
                _ => Vec::new(),
            }
        };
        let names = |modes: Option<&[u8]>, n: Option<&[String]>| -> Vec<String> {
            match (modes, n) {
                (Some(m), Some(n)) => m
                    .iter()
                    .zip(n)
                    .filter(|(m, _)| matches!(m, b'o' | b'b' | b't'))
                    .map(|(_, n)| n.clone())
                    .collect(),
                _ => Vec::new(),
            }
        };
        let old_t = outs(old.proargmodes.as_deref(), old.proallargtypes.as_deref());
        let new_t = outs(new.argmodes.as_deref(), new.allargtypes.as_deref());
        let old_n = names(old.proargmodes.as_deref(), old.proargnames.as_deref());
        let new_n = names(new.argmodes.as_deref(), new.argnames.as_deref());
        // build_function_result_tupdesc: one OUT column is not a row type.
        let rowtype = |t: &Vec<Oid>| t.len() > 1 || (new.kind == b'p' && !t.is_empty());
        let differ = rowtype(&old_t) != rowtype(&new_t)
            || (rowtype(&old_t) && (old_t != new_t || old_n != new_n));
        if differ {
            return Err(hint(
                error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "cannot change return type of existing function"
                )
                .detail("Row type defined by OUT parameters is different.", vec![]),
            ));
        }
    }
    if old.proargnames.is_some() {
        let old_names = crate::exec::sqlfunc::input_arg_names(old);
        for (j, n) in old_names.iter().enumerate() {
            let Some(n) = n else { continue };
            if params.in_names.get(j).and_then(|x| x.as_deref()) != Some(n.as_str()) {
                return Err(hint(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "cannot change name of input parameter \"%s\"", n
                )));
            }
        }
    }
    if old.pronargdefaults != 0 {
        if (new.ndefaults) < old.pronargdefaults {
            return Err(hint(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "cannot remove parameter defaults from existing function"
            )));
        }
        let olds = match &old.proargdefaults {
            Some(s) => crate::nodes::read::string_to_list(s)?,
            None => Vec::new(),
        };
        let skip = params.defaults.len() - olds.len();
        for (o, n) in olds.iter().zip(&params.defaults[skip..]) {
            if o.typ() != n.typ() {
                return Err(hint(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "cannot change data type of existing parameter default value"
                )));
            }
        }
    }
    Ok(())
}

/// The language validators (`fmgr_internal_validator`,
/// `fmgr_c_validator`, `fmgr_sql_validator`).
fn validate(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    oid: Oid,
    body: Option<&Vec<Query>>,
) -> Result<()> {
    let p = cat.proc(oid).unwrap();
    match p.prolang {
        INTERNAL_LANGUAGE_ID => {
            let known = cat.rows.proc.iter().any(|q| {
                q.prolang == INTERNAL_LANGUAGE_ID && q.oid < 16384 && q.prosrc == p.prosrc
            });
            if !known {
                return Err(error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "there is no built-in function named \"%s\"", &p.prosrc
                ));
            }
        }
        C_LANGUAGE_ID => {
            let lib = p.probin.as_deref().unwrap_or_default();
            // stock's snowball module (snowball_create.sql, run by initdb):
            // the text search code has these built in (types::tsearch)
            if lib == "$libdir/dict_snowball"
                && matches!(p.prosrc.as_str(), "dsnowball_init" | "dsnowball_lexize")
            {
                return Ok(());
            }
            // fmgr_c_validator loads the library (its _PG_init)
            let libs = &cat.rows.libraries;
            if is_contrib_library(libs, lib) {
                crate::modules::load(libs, &mut ctx.guc.guc(), lib);
            }
            let found = if libs.library(lib).is_some() {
                ext_function(cat, lib, &p.prosrc).is_some()
            } else {
                return Err(error!(
                    sqlstate::UNDEFINED_FILE,
                    "could not access file \"%s\": No such file or directory", lib
                ));
            };
            if !found {
                return Err(error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not find function \"%s\" in file \"%s\"", &p.prosrc, lib
                ));
            }
        }
        SQL_LANGUAGE_ID => sql_validator(cx, ctx, cat, p, body)?,
        lang => {
            // fmgr_info of the validator loads its library
            if let Some(l) = cat.language(lang) {
                crate::modules::load_for_func(cat, ctx.guc, l.lanvalidator);
            }
            if let Some(h) = crate::spi::language_handler(cat, Some(ctx.session), lang) {
                h.validate(ctx, cat, cx.sql, oid)?;
            }
        }
    }
    Ok(())
}

fn sql_validator(
    cx: &Cx,
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    p: &PgProc,
    body: Option<&Vec<Query>>,
) -> Result<()> {
    let vcx = Cx {
        cat,
        sp: cx.sp,
        dt: cx.dt,
        sql: cx.sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let typtype = |t: Oid| cat.typ(t).map_or(0, |t| t.typtype);
    if typtype(p.prorettype) == b'p'
        && p.prorettype != RECORD
        && p.prorettype != VOID
        && !is_polymorphic(p.prorettype)
    {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "SQL functions cannot return type %s",
            vcx.format_type(p.prorettype)
        ));
    }
    let mut haspoly = false;
    let all = p.proallargtypes.as_ref().unwrap_or(&p.proargtypes);
    for (i, &t) in all.iter().enumerate() {
        if typtype(t) != b'p' {
            continue;
        }
        if is_polymorphic(t) {
            haspoly = true;
            continue;
        }
        let mode = p.proargmodes.as_ref().map_or(b'i', |m| m[i]);
        if matches!(t, RECORD | RECORDARRAY) && matches!(mode, b'o' | b't') {
            continue;
        }
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "SQL functions cannot have arguments of type %s",
            vcx.format_type(t)
        ));
    }
    if !ctx.guc.guc().bool("check_function_bodies") {
        return Ok(());
    }
    let context = |e: PgError| {
        add_context(
            e,
            Msg {
                id: "SQL function \"%s\"",
                args: args![&p.proname],
            },
        )
    };
    let mut queries = match body {
        Some(qs) => qs.clone(),
        None => {
            let src = &p.prosrc;
            let fix = |mut e: PgError| match e.position {
                Some(pos) => {
                    // function_parse_error_transpose: the portal's text (an
                    // extension script runs inside ALTER/CREATE EXTENSION's)
                    // must hold the body, else the body is the internal query
                    let t = (ctx.session.creating_extension.get() == 0)
                        .then(|| transpose(cx.sql, src, pos))
                        .flatten();
                    e.position = t;
                    if t.is_none() {
                        e.internal_position = Some(pos);
                        e.internal_query = Some(src.clone());
                    }
                    e
                }
                None => context(e),
            };
            let raws = parser::raw_parser(src, Default::default(), &mut Vec::new()).map_err(fix)?;
            if haspoly {
                return Ok(());
            }
            let fparams = FnParams {
                fname: p.proname.clone(),
                argtypes: p.proargtypes.clone(),
                argnames: crate::exec::sqlfunc::input_arg_names(p),
                collation: 0,
            };
            let bcx = Cx {
                cat,
                sp: cx.sp,
                dt: cx.dt,
                sql: src,
                params: Some(&fparams),
                warnings: Default::default(),
                opened: Default::default(),
            };
            let mut qs = Vec::new();
            for r in &raws {
                if let Stmt::Call(c) = &r.stmt {
                    // check_sql_fn_statement
                    let (_, callee) = analyze_call(&bcx, &c.funccall).map_err(fix)?;
                    if (callee.proargmodes.iter().flatten()).any(|&m| matches!(m, b'o' | b'b')) {
                        return Err(fix(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "calling procedures with output arguments is not supported in SQL functions"
                        )));
                    }
                    continue;
                }
                if !crate::handles(&r.stmt) {
                    // ponytail: stock analyzes utility statements too.
                    continue;
                }
                qs.push(crate::analyze::analyze(&bcx, &r.stmt).map_err(fix)?);
            }
            if qs.len() != raws.len() {
                // a utility statement last: check_sql_fn_retval's mismatch
                if raws.last().is_some_and(|r| !crate::handles(&r.stmt)) {
                    let cols = result_columns(cat, p, p.prorettype);
                    check_retval(&vcx, None, p.prorettype, cols.as_deref(), p.prokind)
                        .map_err(context)?;
                }
                return Ok(());
            }
            qs
        }
    };
    if haspoly {
        return Ok(());
    }
    let cols = result_columns(cat, p, p.prorettype);
    check_retval(
        &vcx,
        queries.last_mut(),
        p.prorettype,
        cols.as_deref(),
        p.prokind,
    )
    .map_err(context)?;
    Ok(())
}

/// `LookupFuncWithArgs`. `Ok(None)` only if `missing_ok`.
pub(crate) fn lookup_func_with_args(
    cx: &Cx,
    objtype: ObjectType,
    f: &ObjectWithArgs,
    missing_ok: bool,
) -> Result<Option<Oid>> {
    let cat = cx.cat;
    let what = match objtype {
        ObjectType::Procedure => "procedure",
        ObjectType::Routine => "routine",
        ObjectType::Aggregate => "aggregate",
        _ => "function",
    };
    if f.objargs.len() > FUNC_MAX_ARGS {
        return Err(if objtype == ObjectType::Procedure {
            error!(
                sqlstate::TOO_MANY_ARGUMENTS,
                "procedures cannot have more than %d arguments", FUNC_MAX_ARGS as i32
            )
        } else {
            error!(
                sqlstate::TOO_MANY_ARGUMENTS,
                "functions cannot have more than %d arguments", FUNC_MAX_ARGS as i32
            )
        });
    }
    let mut argoids = Vec::new();
    for t in &f.objargs {
        let Some(t) = t else { continue };
        let names: Vec<&str> = t.names.iter().map(String::as_str).collect();
        let found = cat.lookup_type_name(cx.sp, &names, !t.array_bounds.is_empty(), missing_ok)?;
        match found {
            Some(o) => argoids.push(o),
            None if missing_ok => return Ok(None),
            None => {
                // LookupTypeNameOid(NULL, ...): no pstate, so no error position
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "type \"%s\" does not exist",
                    type_name_to_string(t)
                ));
            }
        }
    }
    let names: Vec<&str> = f.objname.iter().map(String::as_str).collect();
    let nargs = (!f.args_unspecified).then_some(argoids.len());
    // LookupFuncNameInternal: Err(()) = ambiguous.
    let lookup =
        |kind: ObjectType, include_out: bool| -> Result<std::result::Result<Option<Oid>, ()>> {
            let opts = catalog::FuncOpts {
                include_out_arguments: include_out,
                missing_ok,
                ..Default::default()
            };
            let (cands, _) = cat.func_candidates(cx.sp, &names, nargs, opts)?;
            let mut result = None;
            for c in cands {
                if nargs.is_some() && c.args != argoids {
                    continue;
                }
                if c.oid == 0 {
                    return Ok(Err(()));
                }
                let pk = cat.proc(c.oid).map_or(0, |p| p.prokind);
                let ok = match kind {
                    ObjectType::Function | ObjectType::Aggregate => pk != b'p',
                    ObjectType::Procedure => pk == b'p',
                    _ => true,
                };
                if !ok {
                    continue;
                }
                if result.is_some() {
                    return Ok(Err(()));
                }
                result = Some(c.oid);
            }
            Ok(Ok(result))
        };
    let first_kind = if f.args_unspecified {
        objtype
    } else {
        ObjectType::Routine
    };
    let mut res = lookup(first_kind, false)?;
    let modes_given = f.objfuncargs.iter().any(|a| a.mode != M::Default);
    if matches!(objtype, ObjectType::Procedure | ObjectType::Routine)
        && !f.objfuncargs.is_empty()
        && res.is_ok()
        && !modes_given
    {
        match lookup(objtype, true)? {
            Ok(Some(p)) => {
                res = match res {
                    Ok(Some(o)) if o != p => Err(()),
                    _ => Ok(Some(p)),
                }
            }
            Err(()) => res = Err(()),
            Ok(None) => {}
        }
    }
    let sig = || func_signature(cx, &f.objname, &argoids);
    match res {
        Ok(Some(oid)) => {
            let pk = cat.proc(oid).map_or(0, |p| p.prokind);
            match objtype {
                ObjectType::Function if pk == b'p' => {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "%s is not a function",
                        sig()
                    ));
                }
                ObjectType::Procedure if pk != b'p' => {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "%s is not a procedure",
                        sig()
                    ));
                }
                ObjectType::Aggregate if pk != b'a' => {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "function %s is not an aggregate",
                        sig()
                    ));
                }
                _ => {}
            }
            Ok(Some(oid))
        }
        Ok(None) if missing_ok => Ok(None),
        Ok(None) => {
            let nl = f.objname.join(".");
            Err(match (objtype, f.args_unspecified) {
                (ObjectType::Procedure, true) => error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not find a procedure named \"%s\"", nl
                ),
                (ObjectType::Procedure, false) => error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "procedure %s does not exist",
                    sig()
                ),
                (ObjectType::Aggregate, true) => error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not find an aggregate named \"%s\"", nl
                ),
                (ObjectType::Aggregate, false) if argoids.is_empty() => error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "aggregate %s(*) does not exist", nl
                ),
                (ObjectType::Aggregate, false) => error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "aggregate %s does not exist",
                    sig()
                ),
                (_, true) => error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "could not find a function named \"%s\"", nl
                ),
                (_, false) => error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "function %s does not exist",
                    sig()
                ),
            })
        }
        Err(()) => {
            let nl = f.objname.join(".");
            let (msg, hint) = match what {
                "procedure" => (
                    "procedure name \"%s\" is not unique",
                    "Specify the argument list to select the procedure unambiguously.",
                ),
                "routine" => (
                    "routine name \"%s\" is not unique",
                    "Specify the argument list to select the routine unambiguously.",
                ),
                "aggregate" => (
                    "aggregate name \"%s\" is not unique",
                    "Specify the argument list to select the aggregate unambiguously.",
                ),
                _ => (
                    "function name \"%s\" is not unique",
                    "Specify the argument list to select the function unambiguously.",
                ),
            };
            let mut e = PgError::new(
                errors::Severity::Error,
                sqlstate::AMBIGUOUS_FUNCTION,
                msg,
                args![nl],
            );
            if f.args_unspecified {
                e = e.hint(hint, vec![]);
            }
            Err(e)
        }
    }
}

/// DROP FUNCTION / PROCEDURE / ROUTINE (`RemoveObjects` +
/// `performMultipleDeletions`).
fn drop_functions(
    cx: &Cx,
    stmt: &ast::DropStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let mut oids = Vec::new();
    for obj in &stmt.objects {
        let Node::ObjectWithArgs(owa) = obj else {
            return Err(crate::analyze::not_supported("this DROP target"));
        };
        match lookup_func_with_args(cx, stmt.remove_type, owa, stmt.missing_ok)? {
            Some(oid) => {
                let p = cat.proc(oid).unwrap();
                if stmt.remove_type == ObjectType::Function && p.prokind == b'a' {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "\"%s\" is an aggregate function",
                        owa.objname.join(".")
                    )
                    .hint("Use DROP AGGREGATE to drop aggregate functions.", vec![]));
                }
                check_owner(ctx, p)?;
                if !oids.contains(&oid) {
                    oids.push(oid);
                }
            }
            None => notices.push(does_not_exist_skipping(cx, stmt.remove_type, owa)),
        }
    }
    if oids.is_empty() {
        return Ok(None);
    }
    let roots: Vec<(Oid, Oid, i32)> = oids.iter().map(|&o| (PG_PROC, o, 0)).collect();
    crate::typecmds::perform_deletion(
        cx,
        ctx,
        &roots,
        stmt.behavior == ast::DropBehavior::Cascade,
        notices,
    )
    .map(Some)
}

/// `does_not_exist_skipping` for routines.
fn does_not_exist_skipping(cx: &Cx, t: ObjectType, owa: &ObjectWithArgs) -> PgError {
    let skip = |id: &'static str, a: Vec<Arg>| {
        PgError::new(
            errors::Severity::Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            id,
            a,
        )
    };
    let schema_missing = |names: &[String]| -> Option<String> {
        (names.len() >= 2)
            .then(|| names[names.len() - 2].clone())
            .filter(|s| cx.cat.namespace_by_name(s).is_none())
    };
    if let Some(s) = schema_missing(&owa.objname) {
        return skip("schema \"%s\" does not exist, skipping", args![s]);
    }
    for tn in owa.objargs.iter().flatten() {
        let names: Vec<&str> = tn.names.iter().map(String::as_str).collect();
        if cx
            .cat
            .lookup_type_name(cx.sp, &names, !tn.array_bounds.is_empty(), true)
            .ok()
            .flatten()
            .is_none()
        {
            if let Some(s) = schema_missing(&tn.names) {
                return skip("schema \"%s\" does not exist, skipping", args![s]);
            }
            return skip(
                "type \"%s\" does not exist, skipping",
                args![type_name_to_string(tn)],
            );
        }
    }
    let id = match t {
        ObjectType::Procedure => "procedure %s(%s) does not exist, skipping",
        ObjectType::Routine => "routine %s(%s) does not exist, skipping",
        ObjectType::Aggregate => "aggregate %s(%s) does not exist, skipping",
        _ => "function %s(%s) does not exist, skipping",
    };
    let argl: Vec<String> = owa
        .objargs
        .iter()
        .flatten()
        .map(type_name_to_string)
        .collect();
    skip(id, args![owa.objname.join("."), argl.join(",")])
}

/// ALTER FUNCTION ... actions (`AlterFunction`).
fn alter_function(cx: &Cx, a: &ast::AlterFunctionStmt, ctx: &QueryCtx) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let oid = lookup_func_with_args(cx, a.objtype, &a.func, false)?.unwrap();
    let p = cat.proc(oid).unwrap();
    if !crate::aclchk::owns(ctx, p.proowner) {
        return Err(crate::aclchk::not_owner_error(
            a.objtype,
            &a.func.objname.join("."),
        ));
    }
    if p.prokind == b'a' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is an aggregate function", &p.proname
        )
        .hint(
            "Use ALTER AGGREGATE to change owner of aggregate functions.",
            vec![],
        ));
    }
    let is_procedure = p.prokind == b'p';
    let mut c = Common::default();
    for d in &a.actions {
        if !c.take(cx, is_procedure, d)? {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "option \"%s\" not recognized", &d.defname
            ));
        }
    }
    use types::Datum;
    let mut vals: Vec<(&'static str, Option<Datum>)> = Vec::new();
    if let Some(d) = c.volatility {
        vals.push(("provolatile", Some(Datum::from_char(volatility(d)))));
    }
    if let Some(d) = c.strict {
        vals.push(("proisstrict", Some(Datum::from_bool(bool_arg(d)))));
    }
    if let Some(d) = c.security {
        vals.push(("prosecdef", Some(Datum::from_bool(bool_arg(d)))));
    }
    if let Some(d) = c.leakproof {
        let v = bool_arg(d);
        if v && !ctx.superuser {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "only superuser can define a leakproof function"
            ));
        }
        vals.push(("proleakproof", Some(Datum::from_bool(v))));
    }
    if let Some(d) = c.cost {
        let v = num_arg(d)?;
        if v <= 0.0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "COST must be positive"
            ));
        }
        vals.push(("procost", Some(Datum::from_f32(v as f32))));
    }
    if let Some(d) = c.rows {
        let v = num_arg(d)?;
        if v <= 0.0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "ROWS must be positive"
            ));
        }
        if !p.proretset {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "ROWS is not applicable when function does not return a set"
            ));
        }
        vals.push(("prorows", Some(Datum::from_f32(v as f32))));
    }
    if let Some(d) = c.support {
        let s = support(cx, ctx, d)?;
        vals.push(("prosupport", Some(Datum::from_oid(s))));
    }
    if let Some(d) = c.parallel {
        vals.push(("proparallel", Some(Datum::from_char(parallel(d)?))));
    }
    if !c.set.is_empty() {
        let cfg = proconfig(cx, ctx, p.proconfig.clone(), &c.set)?;
        let arr = cfg.map(|v| {
            let e: Vec<Datum> = v.iter().map(|s| Datum::from_bytes(s.as_bytes())).collect();
            catalog::make_array(25, 1, &e, -1, b'i')
        });
        vals.push(("proconfig", arr));
    }
    cat.alter_proc(ctx.xact, oid, &vals)
}

/// CALL's result columns (`CallStmtResultDesc`), analyzing the call
/// (errors come from Parse in the extended protocol, as in stock).
///
/// `param_types`: the types of its `$n` parameters (extended protocol
/// Parse), those not given deduced.
pub fn call_columns(
    sql: &str,
    fc: &ast::FuncCall,
    ctx: &QueryCtx,
    param_types: &mut Vec<Oid>,
) -> Result<Option<Vec<Column>>> {
    let pp = crate::analyze::ParseParams {
        types: std::cell::RefCell::new(std::mem::take(param_types)),
        variable: true,
    };
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: Some(&pp),
        warnings: Default::default(),
        opened: Default::default(),
    };
    let r = analyze_call(&cx, fc);
    *param_types = pp.types.into_inner();
    let (f, p) = r?;
    out_columns(ctx.catalog, &p, &f)
}

/// The OUT/INOUT parameters as result columns, if it returns a record.
pub(crate) fn out_columns(
    cat: &CatalogSnapshot,
    p: &PgProc,
    f: &FuncExpr,
) -> Result<Option<Vec<Column>>> {
    if p.prorettype != RECORD {
        return Ok(None);
    }
    let (Some(modes), Some(types)) = (&p.proargmodes, &p.proallargtypes) else {
        return Ok(None);
    };
    let types = resolve_out_types(cat, modes, types, f)?;
    let mut cols = Vec::new();
    for (i, m) in modes.iter().enumerate() {
        if matches!(m, b'o' | b'b') {
            let t = types[i];
            let name = p
                .proargnames
                .as_ref()
                .and_then(|n| n.get(i))
                .filter(|n| !n.is_empty())
                .cloned()
                .unwrap_or_else(|| format!("column{}", cols.len() + 1));
            cols.push(Column {
                name,
                table_oid: 0,
                column: 0,
                type_oid: t,
                type_size: cat.typ(t).map_or(-1, |t| t.typlen),
                type_modifier: -1,
            });
        }
    }
    Ok(Some(cols))
}

/// The procedure's argument types with polymorphic ones resolved from
/// the call's input arguments.
// matches src/backend/utils/fmgr/funcapi.c resolve_polymorphic_argtypes
// ponytail: element and array kinds only (no range catalog yet).
fn resolve_out_types(
    cat: &CatalogSnapshot,
    modes: &[u8],
    types: &[Oid],
    f: &FuncExpr,
) -> Result<Vec<Oid>> {
    // (family, is_array) of a polymorphic type.
    let kind = |t: Oid| match t {
        2283 | 2776 | 3500 => Some((0, false)),
        2277 => Some((0, true)),
        5077 | 5079 => Some((1, false)),
        5078 => Some((1, true)),
        _ => None,
    };
    if !types.iter().any(|&t| kind(t).is_some()) {
        return Ok(types.to_vec());
    }
    let inputs: Vec<Oid> = crate::exec::expr::expand_function_arguments(cat, f)?
        .iter()
        .map(Expr::typ)
        .collect();
    let mut elem = [0 as Oid; 2];
    let mut arr = [0 as Oid; 2];
    let mut k = 0;
    for (m, &t) in modes.iter().zip(types) {
        if *m == b'o' {
            continue;
        }
        let a = inputs.get(k).copied().unwrap_or(0);
        k += 1;
        match kind(t) {
            Some((fam, false)) if elem[fam] == 0 => elem[fam] = a,
            Some((fam, true)) if arr[fam] == 0 => arr[fam] = a,
            _ => {}
        }
    }
    for fam in 0..2 {
        if elem[fam] == 0 && arr[fam] != 0 {
            elem[fam] = cat.element_type(cat.base_type(arr[fam]));
        }
        if arr[fam] == 0 && elem[fam] != 0 {
            arr[fam] = cat.typ(elem[fam]).map_or(0, |t| t.typarray);
        }
    }
    Ok(types
        .iter()
        .map(|&t| match kind(t) {
            Some((fam, false)) if elem[fam] != 0 => elem[fam],
            Some((fam, true)) if arr[fam] != 0 => arr[fam],
            _ => t,
        })
        .collect())
}

/// `transformCallStmt`: the procedure call with only its input arguments.
pub(crate) fn analyze_call(cx: &Cx, fc: &ast::FuncCall) -> Result<(FuncExpr, PgProc)> {
    analyze_call_out(cx, fc).map(|(f, p, _)| (f, p))
}

/// `transformCallStmt`: the call, the procedure, and the arguments in
/// OUT and INOUT positions (`CallStmt.outargs`), in argument order.
pub(crate) fn analyze_call_out(
    cx: &Cx,
    fc: &ast::FuncCall,
) -> Result<(FuncExpr, PgProc, Vec<Expr>)> {
    let cat = cx.cat;
    let mut ps = ParseState::new(cx);
    let mut fargs = Vec::new();
    for a in &fc.args {
        fargs.push(match a {
            Node::NamedArgExpr(na) => Expr::NamedArg(Box::new(crate::nodes::NamedArgExpr {
                arg: ps.transform_expr(&na.arg)?,
                name: na.name.clone(),
                argnumber: -1,
                location: crate::nodes::Loc(na.location),
            })),
            a => ps.transform_expr(a)?,
        });
    }
    let e = cx.parse_proc_call(fc, fargs)?;
    let Expr::Func(mut f) = e else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "CALL did not produce a function call"
        ));
    };
    let p = cat.proc(f.funcid).unwrap().clone();
    let mut outargs = Vec::new();
    if let Some(modes) = &p.proargmodes {
        let mut slots: Vec<Option<Expr>> = vec![None; modes.len()];
        for (i, a) in f.args.iter().enumerate() {
            let (at, e) = match a {
                Expr::NamedArg(n) => (n.argnumber as usize, &n.arg),
                e => (i, e),
            };
            if let Some(s) = slots.get_mut(at) {
                *s = Some(e.clone());
            }
        }
        for (m, s) in modes.iter().zip(slots) {
            if matches!(m, b'o' | b'b') {
                outargs.extend(s);
            }
        }
    }
    // Drop the OUT arguments (they only select the procedure); renumber
    // named ones to input positions.
    if let Some(modes) = &p.proargmodes {
        let in_index: Vec<Option<usize>> = modes
            .iter()
            .scan(0usize, |k, m| {
                Some(if *m == b'o' {
                    None
                } else {
                    *k += 1;
                    Some(*k - 1)
                })
            })
            .collect();
        let mut args = Vec::new();
        for (i, a) in f.args.into_iter().enumerate() {
            match a {
                Expr::NamedArg(mut n) => {
                    if let Some(Some(j)) = in_index.get(n.argnumber as usize) {
                        n.argnumber = *j as i32;
                        args.push(Expr::NamedArg(n));
                    }
                }
                a => {
                    if matches!(in_index.get(i), Some(Some(_))) {
                        args.push(a);
                    }
                }
            }
        }
        f.args = args;
    }
    Ok((f, p, outargs))
}

/// CALL (`ExecuteCallStmt`): the OUT parameters' values as one row, if
/// the procedure has any.
fn call(
    cx: &Cx,
    fc: &ast::FuncCall,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<crate::utility::ResultRows>> {
    let cat = cx.cat;
    // a protocol portal's parameters (CALL p($1) through Parse/Bind)
    let (pp, vals) = crate::utility::bound_params(ctx);
    let pcx = Cx {
        params: Some(&pp),
        warnings: Default::default(),
        opened: Default::default(),
        ..*cx
    };
    let (f, p) = analyze_call(&pcx, fc)?;
    let r = run_call(ctx, &f, &vals)?;
    notices.extend(r.1);
    let Some(cols) = out_columns(cat, &p, &f)? else {
        return Ok(None);
    };
    let io = crate::exec::typeio::IoCx {
        cat,
        sp: cx.sp,
        cfg: ctx.output,
        dt: ctx.dt,
        env: None,
    };
    let row = r.0.unwrap_or_else(|| vec![None; cols.len()]);
    let mut out = Vec::new();
    for (c, v) in cols.iter().zip(row) {
        out.push(match v {
            Some(d) => Some(crate::exec::typeio::output(&io, c.type_oid, &d)?),
            None => None,
        });
    }
    Ok(Some((cols, vec![out])))
}

/// Run procedure call `f`: its result row (OUT values), and notices.
pub(crate) fn run_call(
    ctx: &QueryCtx,
    f: &FuncExpr,
    params: &[Option<types::Datum>],
) -> Result<(Option<crate::exec::expr::Row>, Vec<PgError>)> {
    use crate::exec::{
        ExecCx,
        expr::compile,
        typeio::{Env, IoCx},
    };
    let cat = ctx.catalog;
    // ExecuteCallStmt
    if !ctx.superuser
        && !cat.object_aclcheck(
            catalog::PG_PROC_RELID,
            f.funcid,
            ctx.role,
            catalog::ACL_EXECUTE,
        )
    {
        return Err(crate::aclchk::aclcheck_error(
            ObjectType::Procedure,
            cat.proc(f.funcid).map_or("", |p| p.proname.as_str()),
        ));
    }
    let exprs = crate::exec::expr::expand_function_arguments(cat, f)?;
    let layout = crate::exec::expr::Layout::new();
    let args = exprs
        .iter()
        .map(|e| compile(cat, e, &layout))
        .collect::<Result<Vec<_>>>()?;
    let argtypes = exprs.iter().map(Expr::typ).collect();
    let mut call = crate::exec::sqlfunc::SqlFnCall::new(
        f.funcid,
        f.funcresulttype,
        f.inputcollid,
        false,
        args,
        argtypes,
    );
    // ExecuteCallStmt: SECURITY DEFINER procedures and ones with SET
    // clauses (proconfig) run atomically.
    call.nonatomic = ctx.session.nonatomic.get()
        && cat
            .proc(f.funcid)
            .is_some_and(|p| !p.prosecdef && p.proconfig.is_none());
    let planned = crate::plan::Planned {
        plan: crate::nodes::Plan::Result {
            tlist: Vec::new(),
            qual: Vec::new(),
            child: None,
        },
        nparams: 0,
        ctes: Vec::new(),
        nworktables: 0,
        cte_info: Vec::new(),
        cte_params: Vec::new(),
        levels: Vec::new(),
        expr_stats_denied: Vec::new(),
    };
    let io = IoCx {
        cat,
        sp: ctx.search_path,
        cfg: ctx.output,
        dt: ctx.dt,
        env: Some(Env {
            guc: ctx.guc,
            session: ctx.session,
            role: ctx.role,
            superuser: ctx.superuser,
            xact: ctx.xact,
            read_only: ctx.read_only,
            cancel: ctx.cancel,
            snapshot: None,
        }),
    };
    let mut ecx = ExecCx::new(
        ctx.xact.cluster(),
        ctx.xact,
        ctx.snapshot,
        io,
        ctx.cancel,
        &planned,
    );
    ecx.xact_snapshot = ctx.xact_snapshot;
    ecx.read_only = ctx.read_only;
    ecx.ext_params = params.to_vec();
    let row = if f.funcresulttype == RECORD {
        call.rows(&[], &ecx)?.0.into_iter().next()
    } else {
        call.eval(&[], &ecx, None)?;
        None
    };
    Ok((row, ecx.notices.take()))
}

fn needs_hub() -> ext::Error {
    ext::host::error(error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "cumulative statistics are not available"
    ))
}

#[cfg(test)]
mod tests {
    use super::transpose;

    #[test]
    fn transpose_positions() {
        let sql = "CREATE FUNCTION f() RETURNS int AS 'not even SQL' LANGUAGE sql";
        // "even" is at 5 in the body; the literal opens at byte 35.
        assert_eq!(transpose(sql, "not even SQL", 5), Some(41));
        let sql = "create function f() returns int as $$select 1 +$$ language sql";
        assert_eq!(transpose(sql, "select 1 +", 10), Some(47));
        let sql = "create function f() returns text as 'select ''x'' foo' language sql";
        assert_eq!(transpose(sql, "select 'x' foo", 12), Some(51));
    }
}
