//! SQL-language functions (src/backend/executor/functions.c `fmgr_sql`,
//! `check_sql_fn_retval`). A call keeps its function's body, parsed,
//! analyzed and planned statement by statement on first use, kept by the
//! session while the plans stay valid ([`FnCache`]), and runs
//! the statements in order with the arguments as `PARAM_EXTERN` values.
//! The result is the final statement's first row (or all its rows, for a
//! set-returning function), coerced to the declared result type.
//!
//! Not here yet: inlining (`inline_function`), lazy evaluation of SETOF
//! results (they are materialized), composite results outside FROM, SET
//! clauses (`proconfig`) and SECURITY DEFINER at call time, utility
//! statements in bodies.

use super::ExecCx;
use super::expr::{ExprState, Row, compile, layout_of};
use super::typeio::IoCx;
use crate::analyze::{CoercionContext, Cx, FnParams, format_type_be};
use crate::nodes::*;
use catalog::{CatalogSnapshot, PgProc};
use errors::{Arg, Msg, PgError, Result, Severity, error, sqlstate};
use parser::ast::{CoercionForm, RawStmt};
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use storage::Oid;
use types::Datum;

const VOID: Oid = 2278;
const RECORD: Oid = catalog::pseudo::RECORD;

/// The declared result columns of a function returning a row
/// (`get_func_result_type`): `(type, typmod)` each, `None` for a dropped
/// column. `None` overall when unknown (RECORD without OUT parameters).
pub(crate) fn result_columns(
    cat: &CatalogSnapshot,
    p: &PgProc,
    rettype: Oid,
) -> Option<Vec<Option<(Oid, i32)>>> {
    if let Some(t) = cat.typ(rettype).filter(|t| t.typrelid != 0) {
        return Some(
            cat.columns(t.typrelid)
                .iter()
                .map(|a| (!a.attisdropped).then_some((a.atttypid, a.atttypmod)))
                .collect(),
        );
    }
    if rettype != RECORD {
        return None;
    }
    let (Some(modes), Some(types)) = (&p.proargmodes, &p.proallargtypes) else {
        return None;
    };
    let outs: Vec<_> = modes
        .iter()
        .zip(types)
        .filter(|(m, _)| matches!(m, b'o' | b'b' | b't'))
        .map(|(_, &t)| Some((t, -1)))
        .collect();
    (!outs.is_empty()).then_some(outs)
}

/// The function's result as computed from the final statement's row.
pub(crate) struct Projection {
    /// One expression per result column, over the final statement's
    /// non-junk columns as Vars `(1, i)`.
    pub exprs: Vec<Expr>,
    /// Several columns (a row) rather than one value.
    pub tuple: bool,
}

fn mismatch(cx: &Cx, rettype: Oid) -> PgError {
    error!(
        sqlstate::INVALID_FUNCTION_DEFINITION,
        "return type mismatch in function declared to return %s",
        cx.format_type(rettype)
    )
}

/// `check_sql_fn_retval` for the final statement `last` (`None`: empty
/// body). `None` for a VOID function. `cols`: see [`result_columns`].
pub(crate) fn check_retval(
    cx: &Cx,
    last: Option<&mut Query>,
    rettype: Oid,
    cols: Option<&[Option<(Oid, i32)>]>,
    prokind: u8,
) -> Result<Option<Projection>> {
    if rettype == VOID {
        return Ok(None);
    }
    // coerce_fn_result_column's tlist_is_modifiable
    let modifiable = last.as_ref().is_some_and(|q| q.set_operations.is_none());
    let tlist = match last {
        Some(q) if q.command_type == CmdType::Select => &mut q.target_list,
        Some(q) if !q.returning_list.is_empty() => &mut q.returning_list,
        _ => {
            return Err(mismatch(cx, rettype).detail(
                "Function's final statement must be SELECT or INSERT/UPDATE/DELETE/MERGE RETURNING.",
                vec![],
            ));
        }
    };
    // A ROW(...) column becomes the composite in place (coerce_fn_result_column
    // casts the TLE itself when it may): a record Var can't be cast.
    let complex = |t: Oid| cx.is_complex(t); // ISCOMPLEX: domains over composites too
    let single = tlist.iter().filter(|t| !t.resjunk).count() == 1;
    let targets: Vec<Option<(Oid, i32)>> = if single && prokind != b'p' {
        vec![Some((rettype, -1))]
    } else {
        cols.into_iter()
            .flatten()
            .flatten()
            .map(|c| Some(*c))
            .collect()
    };
    if modifiable {
        for (t, want) in tlist.iter_mut().filter(|t| !t.resjunk).zip(&targets) {
            if let (Some((typ, typmod)), Expr::Row(_)) = (want, &t.expr)
                && t.ressortgroupref == 0
                && t.expr.typ() == RECORD
                && complex(*typ)
            {
                let e = std::mem::replace(&mut t.expr, crate::analyze::null_const(RECORD));
                match cx.coerce_to_target_type(
                    e.clone(),
                    RECORD,
                    *typ,
                    *typmod,
                    CoercionContext::Assignment,
                    CoercionForm::ImplicitCast,
                    -1,
                ) {
                    Ok(Some(mut c)) => {
                        crate::analyze::collate::assign_expr_collations(cx.cat, &mut c);
                        t.expr = c;
                    }
                    _ => t.expr = e,
                }
            }
        }
    }
    let tlist = &*tlist;
    let vars: Vec<Expr> = tlist
        .iter()
        .filter(|t| !t.resjunk)
        .enumerate()
        .map(|(i, t)| {
            crate::analyze::var(
                1,
                i as i16 + 1,
                t.expr.typ(),
                t.expr.typmod(),
                t.expr.collation(),
            )
        })
        .collect();
    let coerce = |v: &Expr, t: Oid, typmod: i32| -> Result<Option<Expr>> {
        let mut e = cx.coerce_to_target_type(
            v.clone(),
            v.typ(),
            t,
            typmod,
            CoercionContext::Assignment,
            CoercionForm::ImplicitCast,
            -1,
        )?;
        if let Some(e) = &mut e {
            crate::analyze::collate::assign_expr_collations(cx.cat, e);
        }
        Ok(e)
    };
    let typtype = cx.cat.typ(rettype).map_or(0, |t| t.typtype);
    if matches!(typtype, b'b' | b'd' | b'e' | b'r' | b'm') {
        if vars.len() != 1 {
            return Err(mismatch(cx, rettype)
                .detail("Final statement must return exactly one column.", vec![]));
        }
        return match coerce(&vars[0], rettype, -1)? {
            Some(e) => Ok(Some(Projection {
                exprs: vec![e],
                tuple: false,
            })),
            None => Err(mismatch(cx, rettype).detail(
                "Actual return type is %s.",
                vec![Arg::from(cx.format_type(vars[0].typ()))],
            )),
        };
    }
    if typtype != b'c' && rettype != RECORD {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "return type %s is not supported for SQL functions",
            cx.format_type(rettype)
        ));
    }
    if vars.len() == 1
        && prokind != b'p'
        && let Some(e) = coerce(&vars[0], rettype, -1)?
    {
        return Ok(Some(Projection {
            exprs: vec![e],
            tuple: false,
        }));
    }
    let Some(cols) = cols else {
        return Ok(Some(Projection {
            exprs: vars,
            tuple: true,
        }));
    };
    let mut want = cols.iter().flatten();
    let mut exprs = Vec::new();
    for (i, v) in vars.iter().enumerate() {
        let Some(&(t, typmod)) = want.next() else {
            return Err(
                mismatch(cx, rettype).detail("Final statement returns too many columns.", vec![])
            );
        };
        match coerce(v, t, typmod)? {
            Some(e) => exprs.push(e),
            None => {
                return Err(mismatch(cx, rettype).detail(
                    "Final statement returns %s instead of %s at column %d.",
                    vec![
                        Arg::from(cx.format_type(v.typ())),
                        Arg::from(cx.format_type(t)),
                        Arg::from(i as i32 + 1),
                    ],
                ));
            }
        }
    }
    if want.next().is_some() {
        return Err(
            mismatch(cx, rettype).detail("Final statement returns too few columns.", vec![])
        );
    }
    Ok(Some(Projection { exprs, tuple: true }))
}

/// Add a `CONTEXT` line (errcontext stacks them, innermost first).
/// Adds a statement's context to the notices raised while it runs (the
/// error context callback applies to every report, not just errors).
struct NoticeContext<'a> {
    session: Option<&'a crate::Session>,
    mark: usize,
    msg: Msg,
}

impl Drop for NoticeContext<'_> {
    fn drop(&mut self) {
        let Some(s) = self.session else { return };
        for n in s.notices.borrow_mut().iter_mut().skip(self.mark) {
            let e = std::mem::replace(
                n,
                PgError::new(
                    errors::Severity::Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "",
                    vec![],
                ),
            );
            *n = add_context(e, self.msg.clone());
        }
    }
}

pub(crate) fn add_context(mut e: PgError, m: Msg) -> PgError {
    e.context = Some(match e.context.take() {
        None => m,
        Some(old) => Msg {
            id: "%s\n%s",
            args: vec![Arg::Msg(old), Arg::Msg(m)],
        },
    });
    e
}

/// Where a body comes from.
enum Source {
    /// `prosrc`, parsed.
    Text(String, Vec<RawStmt>),
    /// `prosqlbody`, read.
    Stored(Vec<Query>),
}

/// One planned query of a statement.
struct Step {
    planned: crate::plan::Planned,
    /// What it was planned from (its relations are locked at each run).
    query: Query,
    /// Checked at each run (`ExecCheckPermissions`).
    perms: crate::aclchk::Perms,
    command: CmdType,
    /// `queryId` (0: not computed) and the statement's place in the body.
    query_id: i64,
    span: (i32, i32),
}

/// One prepared statement of a body.
struct Prepared {
    /// What the rewriter made of the statement, in execution order
    /// (`init_execution_state`: one `execution_state` per query); empty
    /// for a special statement.
    steps: Vec<Step>,
    /// Which of `steps` sets the result (`canSetTag`).
    tag: Option<usize>,
    /// For the final statement: the result columns, compiled over its row.
    result: Option<(Vec<ExprState>, bool, Vec<Oid>)>,
    /// A utility statement or CALL, run through SPI (`ProcessUtility` in
    /// `postquel_getnext`); `planned` is then empty.
    special: Option<crate::spi::SpiStmt>,
    /// Row-level security was considered: the plan is only good for this
    /// user and `row_security` setting (`planUserId`, `hasRowSecurity`).
    rls_env: Option<crate::rowsecurity::RlsEnv>,
    /// How many times the statement was planned (`num_custom_plans`).
    plans: u32,
}

/// What a cached body is for: function, resolved argument types, result
/// type, column definition list, input collation (funccache.c
/// `CachedFunctionHashKey`).
type FnKey = (Oid, Vec<Oid>, Oid, Vec<(Oid, i32)>, Oid);

/// The session's SQL function bodies (funccache.c `cfunc_hashtable`), each
/// with the catalogs and search path its plans were made under: later calls
/// reuse the plans while plancache.c would (`plan_still_valid`).
#[derive(Default)]
pub(crate) struct FnCache(
    std::collections::HashMap<
        FnKey,
        (
            std::sync::Arc<CatalogSnapshot>,
            catalog::SearchPath,
            Rc<Body>,
        ),
    >,
);

/// A function's body for one set of argument types (`SQLFunctionCache`).
pub(crate) struct Body {
    proc: PgProc,
    params: FnParams,
    rettype: Oid,
    coldefs: Vec<(Oid, i32)>,
    src: Source,
    stmts: RefCell<Vec<Rc<Prepared>>>,
    readonly: bool,
}

impl Body {
    fn len(&self) -> usize {
        match &self.src {
            Source::Text(_, s) => s.len(),
            Source::Stored(q) => q.len(),
        }
    }

    fn statement_context(&self, i: usize) -> Msg {
        Msg {
            id: "SQL function \"%s\" statement %d",
            args: vec![Arg::from(&self.proc.proname), Arg::from(i as i32 + 1)],
        }
    }

    /// `sql_exec_error_callback`: a position in the body becomes an internal
    /// one (the body is the internal query), and the statement is context.
    fn error_context(&self, mut e: PgError, i: usize) -> PgError {
        if let (Some(pos), Source::Text(src, _)) = (e.position.filter(|&p| p > 0), &self.src) {
            e.position = None;
            e.internal_position = Some(pos);
            e.internal_query = Some(src.clone());
        }
        add_context(e, self.statement_context(i))
    }

    /// Statement `i` (0-based), analyzed and planned on first use
    /// (`prepare_next_query`).
    fn prepare(&self, i: usize, io: &IoCx) -> Result<Rc<Prepared>> {
        let cached = self.stmts.borrow().get(i).cloned();
        let mut plans = 0;
        if let Some(p) = cached {
            // choose_custom_plan: with arguments, the first five calls plan
            // the statement again (plan_cache_mode)
            // ponytail: the new plan is the same generic one (arguments
            // aren't folded in), only the planning is repeated
            let custom = p.special.is_none()
                && !self.params.argtypes.is_empty()
                && io
                    .env
                    .is_some_and(|e| match e.guc.guc().get("plan_cache_mode").as_deref() {
                        Some("force_custom_plan") => true,
                        Some("force_generic_plan") => false,
                        _ => p.plans < 5,
                    });
            if !custom
                && p.rls_env
                    .is_none_or(|e| Some(e) == crate::rowsecurity::RlsEnv::of_env(&io.env))
            {
                return Ok(p);
            }
            plans = p.plans;
            // plan invalidated: replan (and so recheck RLS) from here on
            self.stmts.borrow_mut().truncate(i);
        }
        let cat = io.cat;
        let sql = match &self.src {
            Source::Text(t, _) => t.as_str(),
            Source::Stored(_) => "",
        };
        let cx = Cx {
            cat,
            sp: io.sp,
            dt: io.dt,
            sql,
            params: Some(&self.params),
            warnings: Default::default(),
            opened: Default::default(),
        };
        let (mut query_id, mut span) = (0, (-1, 0));
        let mut query = match &self.src {
            Source::Text(_, raws) => {
                let raw = &raws[i];
                let special = if let parser::ast::Stmt::Call(c) = &raw.stmt {
                    let (func, p, outargs) = crate::funccmds::analyze_call_out(&cx, &c.funccall)?;
                    let columns = crate::funccmds::out_columns(cat, &p, &func)?.map(|cols| {
                        cols.into_iter()
                            .map(|c| crate::spi::SpiColumn {
                                name: c.name,
                                typ: c.type_oid,
                                typmod: c.type_modifier,
                            })
                            .collect()
                    });
                    Some(crate::spi::SpiStmt::Call {
                        func: Box::new(func),
                        columns,
                        outargs,
                    })
                } else if !crate::handles(&raw.stmt) {
                    Some(crate::spi::SpiStmt::Utility(raw.clone()))
                } else {
                    None
                };
                if let Some(special) = special {
                    // check_sql_fn_retval: no final SELECT
                    if i + 1 == self.len() {
                        let cols = self.result_columns(cat);
                        check_retval(&cx, None, self.rettype, cols.as_deref(), self.proc.prokind)?;
                    }
                    let p = Rc::new(Prepared {
                        steps: Vec::new(),
                        tag: None,
                        result: None,
                        special: Some(special),
                        rls_env: None,
                        plans: 0,
                    });
                    let mut stmts = self.stmts.borrow_mut();
                    if stmts.len() == i {
                        stmts.push(p.clone());
                    }
                    return Ok(p);
                }
                let q = crate::analyze::analyze(&cx, &raw.stmt)?;
                span = (raw.stmt_location, raw.stmt_len);
                query_id = crate::modules::analyzed(io, sql, span, &q)?;
                q
            }
            Source::Stored(qs) => {
                let mut q = qs[i].clone();
                crate::rewrite::complete(cat, io.sp, &mut q)?;
                q
            }
        };
        crate::aclchk::mark(cat, &mut query, None);
        if let Source::Text(_, raws) = &self.src
            && let parser::ast::Stmt::Select(sel) = &raws[i].stmt
        {
            query.row_marks = crate::rowsecurity::row_marks(&query, &sel.locking_clause);
        }
        if self.readonly
            && let Some(what) = query.not_read_only()
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "%s is not allowed in a non-volatile function", what
            ));
        }
        let mut result = None;
        if i + 1 == self.len() && !self.proc_is_void() {
            let mut cols = self.result_columns(cat);
            // get_call_result_type: polymorphic OUT columns resolved from
            // the actual arguments, so the final statement is coerced to them.
            for c in cols.iter_mut().flatten().flatten() {
                if crate::analyze::is_polymorphic(c.0) {
                    c.0 = cx.enforce_generic_type_consistency(
                        &self.params.argtypes,
                        &mut self.proc.proargtypes.clone(),
                        c.0,
                    )?;
                }
            }
            let pr = check_retval(
                &cx,
                Some(&mut query),
                self.rettype,
                cols.as_deref(),
                self.proc.prokind,
            )?;
            if let Some(pr) = pr {
                let tl = if query.command_type == CmdType::Select {
                    &query.target_list
                } else {
                    &query.returning_list
                };
                // Var (1, k) is the k-th non-junk column of the row.
                let keys: Vec<(usize, i16)> = tl
                    .iter()
                    .scan(0i16, |k, t| {
                        Some(if t.resjunk {
                            (0, -1)
                        } else {
                            *k += 1;
                            (1, *k)
                        })
                    })
                    .collect();
                let layout = layout_of(&keys);
                let exprs = pr
                    .exprs
                    .iter()
                    .map(|e| compile(cat, e, &layout))
                    .collect::<Result<Vec<_>>>()?;
                let types = pr.exprs.iter().map(|e| e.typ()).collect();
                result = Some((exprs, pr.tuple, types));
            }
        }
        crate::analyze::collate::assign_query_collations(cat, &mut query);
        let rls = crate::rowsecurity::RlsEnv::of_env(&io.env);
        // QueryRewrite: rules may make several queries (or none)
        let (queries, tag) = crate::rewrite::query_rewrite(cat, io.sp, io.dt, rls, query)?;
        let mut steps = Vec::new();
        let mut has_rls = false;
        let start = std::time::Instant::now();
        let nest = io.env.map(|e| e.session.nest());
        for q in queries {
            if q.utility.is_some() {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "%s is not supported yet", "a utility command made by a rule here"
                ));
            }
            has_rls |= q.has_row_security;
            // (moved, not cloned: a derived Clone of a deeply nested
            // query has no stack depth check)
            steps.push(Step {
                planned: crate::ri_triggers::plan_in_session(cat, io.env, &q)?,
                perms: crate::aclchk::perms_of(&q),
                command: q.command_type,
                query: q,
                query_id,
                span,
            });
        }
        drop(nest);
        crate::modules::planned(io, sql, span, query_id, start.elapsed())?;
        let p = Rc::new(Prepared {
            steps,
            tag,
            result: result.filter(|_| tag.is_some()),
            special: None,
            rls_env: has_rls.then_some(rls).flatten(),
            plans: plans + 1,
        });
        // (planning may have run the function itself, constant folding)
        let mut stmts = self.stmts.borrow_mut();
        if stmts.len() == i {
            stmts.push(p.clone());
        }
        Ok(p)
    }

    /// [`result_columns`], else the call's column definition list.
    fn result_columns(&self, cat: &CatalogSnapshot) -> Option<Vec<Option<(Oid, i32)>>> {
        result_columns(cat, &self.proc, self.rettype).or_else(|| {
            (!self.coldefs.is_empty()).then(|| self.coldefs.iter().map(|&c| Some(c)).collect())
        })
    }

    fn proc_is_void(&self) -> bool {
        self.rettype == VOID
    }
}

/// Run `f` (a call of function `funcid`) as the function's owner if it is
/// SECURITY DEFINER, with its `SET` items applied for the call
/// (`fmgr_security_definer`), else as is.
pub(crate) fn as_definer<T>(
    cx: &ExecCx,
    funcid: Oid,
    f: impl FnOnce(&ExecCx) -> Result<T>,
) -> Result<T> {
    let Some(p) = cx.io.cat.proc(funcid) else {
        return f(cx);
    };
    let run = |cx: &ExecCx| match (p.prosecdef, cx.io.env) {
        (true, Some(env)) => {
            // SECURITY_LOCAL_USERID_CHANGE for the call
            let n = &env.session.local_userid_change;
            n.set(n.get() + 1);
            let r = as_role(cx, p.proowner, f);
            n.set(n.get() - 1);
            r
        }
        (true, None) => as_role(cx, p.proowner, f),
        (false, _) => f(cx),
    };
    let (Some(items), Some(env)) = (&p.proconfig, cx.io.env) else {
        return run(cx);
    };
    // ProcessGUCArray at a new nest level; the owner's privileges decide
    // what the items may set.
    let owner = if p.prosecdef { p.proowner } else { env.role };
    let sc = if cx.io.cat.is_superuser(owner) {
        guc::Context::Suset
    } else {
        guc::Context::Userset
    };
    let is_role = |it: &String| {
        it.split('=').next().is_some_and(|n| {
            n.eq_ignore_ascii_case("role") || n.eq_ignore_ascii_case("session_authorization")
        })
    };
    for it in items {
        let (name, v) = it.split_once('=').unwrap_or((it, ""));
        if p.prosecdef {
            // fmgr_security_definer switches the user before ProcessGUCArray
            let n = &env.session.local_userid_change;
            n.set(n.get() + 1);
            let r = env.session.check_sec_rest(name);
            n.set(n.get() - 1);
            r?;
        } else {
            // the check hooks of role and session_authorization
            env.session.check_sec_rest(name)?;
            let su = env.guc.guc().str("session_authorization").to_string();
            let auth = env.session.auth_role.get();
            crate::varcmds::check_role_setting(cx.io.cat, auth, &su, name, v)?;
        }
    }
    let level = {
        let mut g = env.guc.guc();
        let level = g.new_nest_level();
        if let Err(e) =
            crate::varcmds::set_function_items(&mut g, cx.io.cat, cx.io.sp, items, sc, owner)
        {
            g.end_nest_level(true, level);
            return Err(e);
        }
        level
    };
    let (n0, s0) = (
        cx.notices.borrow().len(),
        env.session.notices.borrow().len(),
    );
    // a SET search_path item: the body resolves names with it
    let sp = items
        .iter()
        .any(|it| {
            it.split('=')
                .next()
                .is_some_and(|n| n.eq_ignore_ascii_case("search_path"))
        })
        .then(|| {
            let path = env.guc.guc().str("search_path").to_string();
            let temp = env.session.temp_namespace(env.xact);
            let sp = cx.io.cat.search_path(&path, owner, temp).ok()?;
            Some(env.session.intern_search_path(sp))
        })
        .flatten();
    // a SET role or session_authorization item: the call runs as that
    // role (SetCurrentRoleId, SetSessionAuthorization)
    let as_user = (!p.prosecdef && items.iter().any(is_role)).then(|| {
        let g = env.guc.guc();
        let r = match g.str("role") {
            "" | "none" => g.str("session_authorization"),
            r => r,
        };
        cx.io.cat.authid_by_name(r).map_or(env.role, |a| a.oid)
    });
    let run = |cx: &ExecCx| match as_user {
        Some(u) => as_role(cx, u, run),
        None => run(cx),
    };
    // SET datestyle / intervalstyle / timezone / extra_float_digits /
    // bytea_output items: the body's output functions read them from the
    // statement's IoCx, which was built before the call
    let touches = |names: &[&str]| {
        items.iter().any(|it| {
            let n = it.split('=').next().unwrap_or("");
            names.iter().any(|x| n.eq_ignore_ascii_case(x))
        })
    };
    let dt = touches(&["datestyle", "intervalstyle", "timezone", "time zone"]).then(|| {
        let g = env.guc.guc();
        let mut dt = cx.io.dt.clone();
        let (style, order) = (dt.date_style, dt.date_order);
        if let Ok((s, o, _)) =
            types::datetime::check_datestyle(g.str("DateStyle"), (style, order), "ISO, MDY")
        {
            (dt.date_style, dt.date_order) = (s, o);
        }
        if let Some(i) = types::datetime::interval_style(g.enum_str("IntervalStyle")) {
            dt.interval_style = i;
        }
        if let Ok(tz) = types::datetime::check_timezone(g.str("TimeZone"), &dt.tzdb) {
            dt.timezone = tz;
        }
        dt
    });
    let cfg = touches(&["extra_float_digits", "bytea_output"])
        .then(|| crate::output_config(&env.guc.guc()));
    let r = if sp.is_some() || dt.is_some() || cfg.is_some() {
        let io = IoCx {
            sp: sp.unwrap_or(cx.io.sp),
            dt: dt.as_ref().unwrap_or(cx.io.dt),
            cfg: cfg.unwrap_or(cx.io.cfg),
            ..cx.io
        };
        with_io(cx, io, run)
    } else {
        run(cx)
    };
    let mut g = env.guc.guc();
    // elog.c filters at raise time: drop what the call's own
    // client_min_messages hid (tcop filters by the outer setting).
    let min = match g.enum_str("client_min_messages") {
        "debug5" => Severity::Debug5,
        "debug4" => Severity::Debug4,
        "debug3" => Severity::Debug3,
        "debug2" => Severity::Debug2,
        "debug1" => Severity::Debug1,
        "log" => Severity::Log,
        "notice" => Severity::Notice,
        "warning" => Severity::Warning,
        _ => Severity::Error,
    };
    let keep = |n: &PgError| n.severity >= min || n.severity == Severity::Info;
    for (q, from) in [(&cx.notices, n0), (&*env.session.notices, s0)] {
        let mut q = q.borrow_mut();
        let mut i = 0;
        q.retain(|n| {
            i += 1;
            i <= from || keep(n)
        });
    }
    g.end_nest_level(true, level);
    r
}

/// Run `f` with `role` as the current user (`SetUserIdAndSecContext`).
pub(crate) fn as_role<T>(
    cx: &ExecCx,
    role: Oid,
    f: impl FnOnce(&ExecCx) -> Result<T>,
) -> Result<T> {
    let cat = cx.io.cat;
    let Some(mut env) = cx.io.env.filter(|e| e.role != role) else {
        return f(cx);
    };
    env.role = role;
    env.superuser = cat.is_superuser(role);
    let io = IoCx {
        cat,
        sp: cx.io.sp,
        cfg: cx.io.cfg,
        dt: cx.io.dt,
        env: Some(env),
    };
    with_io(cx, io, f)
}

/// Run `f` in an executor context like `cx` with `io` in place of its own.
fn with_io<T>(cx: &ExecCx, io: IoCx, f: impl FnOnce(&ExecCx) -> Result<T>) -> Result<T> {
    // context-free is fine: an empty query reads no tables
    let planned = crate::plan::plan(io.cat, &crate::analyze::empty_query(CmdType::Select))?;
    let mut inner = ExecCx::new(cx.cluster, cx.xact, cx.snapshot, io, cx.cancel, &planned);
    inner.xact_snapshot = cx.xact_snapshot;
    inner.read_only = cx.read_only;
    let r = f(&inner);
    cx.notices.borrow_mut().extend(inner.notices.take());
    r
}

/// Call the SQL or procedural function `funcid` from native code that has
/// no executor context (a cast function `to_json` uses), as the current user.
pub(crate) fn call_by_oid(io: &IoCx, funcid: Oid, args: Row) -> Result<Option<Datum>> {
    let cat = io.cat;
    let p = cat.proc(funcid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for function %u", funcid
        )
    })?;
    let env = io.env.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })?;
    let snap = env.snapshot.cloned().unwrap_or_else(|| env.xact.snapshot());
    // context-free is fine: an empty query reads no tables
    let planned = crate::plan::plan(cat, &crate::analyze::empty_query(CmdType::Select))?;
    let io = IoCx {
        cat,
        sp: io.sp,
        cfg: io.cfg,
        dt: io.dt,
        env: Some(env),
    };
    let mut cx = ExecCx::new(
        env.xact.cluster(),
        env.xact,
        &snap,
        io,
        env.cancel,
        &planned,
    );
    cx.read_only = env.read_only;
    let call = SqlFnCall::new(
        funcid,
        p.prorettype,
        0,
        p.proisstrict,
        Vec::new(),
        p.proargtypes.clone(),
    );
    call.eval_vals(args, &cx)
}

/// A compiled call of a SQL function.
pub struct SqlFnCall {
    pub funcid: Oid,
    /// The resolved result type (`funcresulttype`).
    pub rettype: Oid,
    pub inputcollid: Oid,
    pub strict: bool,
    pub args: Vec<ExprState>,
    pub argtypes: Vec<Oid>,
    /// A procedure called by a top-level CALL (or one non-atomic code
    /// CALLs): it may end transactions.
    pub nonatomic: bool,
    /// A `record` function's column definition list in FROM: the result
    /// columns the final statement is coerced to (`get_call_result_type`):
    /// (name, type, typmod).
    pub coldefs: Vec<(String, Oid, i32)>,
    /// The final statement's result column types, as of the last run.
    pub last_types: RefCell<Vec<Oid>>,
    body: OnceCell<Rc<Body>>,
}

impl SqlFnCall {
    fn coldef_types(&self) -> Vec<(Oid, i32)> {
        self.coldefs.iter().map(|c| (c.1, c.2)).collect()
    }

    pub fn new(
        funcid: Oid,
        rettype: Oid,
        inputcollid: Oid,
        strict: bool,
        args: Vec<ExprState>,
        argtypes: Vec<Oid>,
    ) -> SqlFnCall {
        SqlFnCall {
            funcid,
            rettype,
            inputcollid,
            strict,
            args,
            argtypes,
            nonatomic: false,
            coldefs: Vec::new(),
            last_types: RefCell::default(),
            body: OnceCell::new(),
        }
    }

    /// `init_sql_fcache` / `sql_compile_callback`.
    fn body(&self, io: &IoCx) -> Result<Rc<Body>> {
        if let Some(b) = self.body.get() {
            return Ok(b.clone());
        }
        let key: FnKey = (
            self.funcid,
            self.argtypes.clone(),
            self.rettype,
            self.coldef_types(),
            self.inputcollid,
        );
        // the session's catalogs, when they are the ones this call reads
        let session = io.env.as_ref().map(|e| e.session);
        let now = session
            .and_then(|s| s.catalog.borrow().clone())
            .filter(|c| std::ptr::eq(&**c, io.cat));
        if let (Some(s), Some(now)) = (session, &now) {
            let mut m = s.sql_fns.borrow_mut();
            if let Some((then, sp, b)) = m.0.get_mut(&key) {
                let rels: Vec<Oid> = (b.stmts.borrow().iter())
                    .flat_map(|p| p.steps.iter().flat_map(|s| s.perms.relids()))
                    .collect();
                if *sp == *io.sp
                    && (std::sync::Arc::ptr_eq(then, now) || then.plan_still_valid(now, &rels))
                {
                    *then = now.clone();
                    let b = b.clone();
                    return Ok(self.body.get_or_init(|| b).clone());
                }
                m.0.remove(&key);
            }
        }
        let b = self.make_body(io)?;
        if let (Some(s), Some(now)) = (session, now) {
            s.sql_fns
                .borrow_mut()
                .0
                .insert(key, (now, io.sp.clone(), b.clone()));
        }
        Ok(self.body.get_or_init(|| b).clone())
    }

    /// `sql_compile_callback`: parse the body.
    fn make_body(&self, io: &IoCx) -> Result<Rc<Body>> {
        let cat = io.cat;
        let p = cat.proc(self.funcid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for function %u", self.funcid
            )
        })?;
        let startup = |e: PgError| {
            add_context(
                e,
                Msg {
                    id: "SQL function \"%s\" during startup",
                    args: vec![Arg::from(&p.proname)],
                },
            )
        };
        let mut argtypes = p.proargtypes.clone();
        for (i, t) in argtypes.iter_mut().enumerate() {
            if crate::analyze::is_polymorphic(*t) {
                match self.argtypes.get(i) {
                    Some(&a) if a != 0 && !crate::analyze::is_polymorphic(a) => *t = a,
                    _ => {
                        return Err(error!(
                            sqlstate::DATATYPE_MISMATCH,
                            "could not determine actual type of argument declared %s",
                            format_type_be(cat, io.sp, *t)
                        ));
                    }
                }
            }
        }
        let argnames = input_arg_names(p);
        let params = FnParams {
            fname: p.proname.clone(),
            argtypes,
            argnames,
            collation: self.inputcollid,
        };
        let src = match cat.proc_sqlbody(p.oid) {
            Some(Some(b)) => {
                Source::Stored(crate::nodes::read::string_to_body(b).map_err(startup)?)
            }
            Some(None) => {
                return Err(startup(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "reading a compressed or TOASTed function body is not supported yet"
                )));
            }
            None => {
                let raws = parser::raw_parser(&p.prosrc, Default::default(), &mut Vec::new())
                    .map_err(|mut e| {
                        e.position = None;
                        startup(e)
                    })?;
                Source::Text(p.prosrc.clone(), raws)
            }
        };
        let b = Rc::new(Body {
            proc: p.clone(),
            params,
            rettype: self.rettype,
            coldefs: self.coldef_types(),
            src,
            stmts: RefCell::new(Vec::new()),
            readonly: p.provolatile != b'v',
        });
        if b.len() == 0 {
            let cx = Cx {
                cat,
                sp: io.sp,
                dt: io.dt,
                sql: "",
                params: None,
                warnings: Default::default(),
                opened: Default::default(),
            };
            let cols = b.result_columns(cat);
            check_retval(&cx, None, self.rettype, cols.as_deref(), p.prokind).map_err(startup)?;
        }
        Ok(b)
    }

    /// Evaluate the arguments; `None` if strict and one is NULL.
    fn arg_values(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Row>> {
        let mut vals = Vec::with_capacity(self.args.len());
        for a in &self.args {
            let v = a.eval(row, cx, case)?;
            if v.is_none() && self.strict {
                return Ok(None);
            }
            vals.push(v);
        }
        Ok(Some(vals))
    }

    /// A scalar call: the first result row's value, NULL if none.
    pub fn eval(
        &self,
        row: &[Option<Datum>],
        cx: &ExecCx,
        case: Option<&Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let Some(vals) = self.arg_values(row, cx, case)? else {
            return Ok(None);
        };
        self.eval_vals(vals, cx)
    }

    /// [`Self::eval`] with the arguments already evaluated (NULLIF and
    /// IS DISTINCT FROM evaluate theirs once). Strictness is the caller's.
    pub fn eval_vals(&self, vals: Row, cx: &ExecCx) -> Result<Option<Datum>> {
        let (rows, tuple) = self.run(vals, cx, false)?;
        if tuple {
            // A row result as one composite value.
            let Some(r) = rows.into_iter().next() else {
                return Ok(None);
            };
            let cat = cx.io.cat;
            let mut it = r.into_iter();
            let base = cat.base_type(self.rettype);
            if base != RECORD && cat.typ(base).is_some_and(|t| t.typrelid != 0) {
                let desc = super::record::named_desc(cat, base)?;
                let vals: Row = desc
                    .iter()
                    .map(|a| {
                        if a.typid == 0 {
                            None
                        } else {
                            it.next().flatten()
                        }
                    })
                    .collect();
                return super::record::form_as(cat, base, &desc, &vals).map(Some);
            }
            let p = cat.proc(self.funcid);
            let cols = p.and_then(|p| result_columns(cat, p, self.rettype));
            let Some(cols) = cols else {
                // `returns record` with no OUT parameters: the columns of
                // the final statement (an anonymous record)
                let desc: Vec<_> = (self.last_types.borrow().iter())
                    .map(|&t| super::record::attr_of_type(cat, t))
                    .collect();
                let vals: Row = it.collect();
                return super::record::form_as(cat, self.rettype, &desc, &vals).map(Some);
            };
            let mut types: Vec<Oid> = cols.iter().map(|c| c.map_or(0, |c| c.0)).collect();
            if let Some(p) = p
                && types.iter().any(|&t| crate::analyze::is_polymorphic(t))
            {
                // resolve_polymorphic_tupdesc: from the actual arguments
                let acx = Cx {
                    cat,
                    sp: cx.io.sp,
                    dt: cx.io.dt,
                    sql: "",
                    params: None,
                    warnings: Default::default(),
                    opened: Default::default(),
                };
                for t in types
                    .iter_mut()
                    .filter(|t| crate::analyze::is_polymorphic(**t))
                {
                    *t = acx.enforce_generic_type_consistency(
                        &self.argtypes,
                        &mut p.proargtypes.clone(),
                        *t,
                    )?;
                }
            }
            let desc: Vec<storage::Attr> = types
                .iter()
                .map(|&t| super::record::attr_of_type(cat, t))
                .collect();
            let vals: Row = it.collect();
            return super::record::form_as(cat, RECORD, &desc, &vals).map(Some);
        }
        Ok(rows
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next().flatten()))
    }

    /// A set-returning (or row-returning) call: all its rows, and whether
    /// they are whole rows (else one value each).
    pub fn rows(&self, row: &[Option<Datum>], cx: &ExecCx) -> Result<(Vec<Row>, bool)> {
        let Some(vals) = self.arg_values(row, cx, None)? else {
            return Ok((Vec::new(), true));
        };
        // matches functions.c fmgr_sql: a non-set function stops after the
        // first row of its last statement
        let retset = cx.io.cat.proc(self.funcid).is_none_or(|p| p.proretset);
        self.run(vals, cx, retset)
    }

    /// `fmgr_sql`: run every statement; the final one's projected rows
    /// (only the first unless `all`), and whether they are whole rows.
    fn run(&self, vals: Row, cx: &ExecCx, all: bool) -> Result<(Vec<Row>, bool)> {
        as_definer(cx, self.funcid, |cx| self.run_as(vals, cx, all))
    }

    fn run_as(&self, vals: Row, cx: &ExecCx, all: bool) -> Result<(Vec<Row>, bool)> {
        errors::check_stack_depth()?;
        let session = cx.io.env.map(|e| e.session);
        let depth = session.map_or(0, |s| s.sql_depth.get());
        if let Some(s) = session {
            s.sql_depth.set(depth + 1);
        }
        let prolang = cx.io.cat.proc(self.funcid).map_or(0, |p| p.prolang);
        // pgstat_init_function_usage: track_functions = pl counts the
        // procedural languages, all SQL functions too
        let track = cx.io.env.filter(|e| {
            match e.guc.guc().get("track_functions").as_deref().unwrap_or("") {
                "all" => true,
                "pl" => prolang != catalog::SQL_LANGUAGE_ID,
                _ => false,
            }
        });
        if let Some(e) = track {
            e.session.stats.borrow_mut().function_enter();
        }
        let t0 = std::time::Instant::now();
        let r = if prolang != catalog::SQL_LANGUAGE_ID {
            self.run_pl(prolang, vals, cx, all)
        } else {
            self.run_inner(vals, cx, all)
        };
        if let Some(e) = track {
            let us = t0.elapsed().as_micros() as i64;
            (e.session.stats.borrow_mut()).function_exit(self.funcid, us, r.is_ok());
        }
        if let Some(s) = session {
            s.sql_depth.set(depth);
        }
        r
    }

    /// A function in a procedural language: its handler runs it.
    fn run_pl(&self, prolang: Oid, vals: Row, cx: &ExecCx, all: bool) -> Result<(Vec<Row>, bool)> {
        let cat = cx.io.cat;
        let session = cx.io.env.map(|e| e.session);
        if let Some(e) = cx.io.env {
            crate::modules::load_for_lang(cat, e.guc, prolang);
        }
        let Some(h) = crate::spi::language_handler(cat, session, prolang) else {
            let lang = cat.language(prolang).map_or("", |l| l.lanname.as_str());
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "functions in language \"%s\" are not supported yet", lang
            ));
        };
        h.call(cx, self, vals, all)
    }

    fn run_inner(&self, vals: Row, cx: &ExecCx, all: bool) -> Result<(Vec<Row>, bool)> {
        let session = cx.io.env.map(|e| e.session);
        // The catalogs after a utility statement (later statements see
        // them), or the committed ones a lock wait of this statement took
        // up (Session::accept_invalidations).
        let mut newcat = session.and_then(|s| s.accepted_catalog(cx.io.cat));
        macro_rules! io_at {
            ($cat:expr) => {
                IoCx {
                    cat: $cat,
                    sp: cx.io.sp,
                    cfg: cx.io.cfg,
                    dt: cx.io.dt,
                    env: cx.io.env,
                }
            };
        }
        let body = self.body(&io_at!(newcat.as_deref().unwrap_or(cx.io.cat)))?;
        let n = body.len();
        let mut snap = cx.snapshot.clone();
        let mut fresh = false;
        let mut out = (Vec::new(), false);
        for i in 0..n {
            let ctx = |e| body.error_context(e, i);
            let _notices = NoticeContext {
                session,
                mark: session.map_or(0, |s| s.notices.borrow().len()),
                msg: body.statement_context(i),
            };
            let mut io = io_at!(newcat.as_deref().unwrap_or(cx.io.cat));
            let mut p = body.prepare(i, &io).map_err(ctx)?;
            // GetCachedPlan: lock what the plan uses; DDL committed
            // meanwhile that changes it plans this statement and the rest
            // again on the catalogs the locks took up
            // (matches src/backend/utils/cache/plancache.c CheckCachedPlan)
            if p.special.is_none()
                && let Some(s) = session
                && let Some(spi) = crate::spi::Spi::from_exec(cx, body.readonly)
            {
                let before = s.catalog.borrow().clone();
                for st in &p.steps {
                    spi.lock_query(&st.query).map_err(ctx)?;
                }
                let took_up = |now: &std::sync::Arc<CatalogSnapshot>| {
                    !before
                        .as_ref()
                        .is_some_and(|b| std::sync::Arc::ptr_eq(b, now))
                };
                if let Some(now) = s.accepted_catalog(io.cat).filter(took_up) {
                    let rels: Vec<Oid> = p.steps.iter().flat_map(|s| s.perms.relids()).collect();
                    let stale = !io.cat.plan_still_valid(&now, &rels);
                    newcat = Some(now);
                    io = io_at!(newcat.as_deref().unwrap());
                    if stale {
                        body.stmts.borrow_mut().truncate(i);
                        p = body.prepare(i, &io).map_err(ctx)?;
                    }
                }
            }
            if let Some(special) = &p.special {
                let sql = match &body.src {
                    Source::Text(t, _) => t.as_str(),
                    Source::Stored(_) => "",
                };
                let spi = crate::spi::Spi::from_exec(cx, body.readonly).ok_or_else(|| {
                    error!(
                        sqlstate::INTERNAL_ERROR,
                        "function needs a session but has none"
                    )
                });
                let spi = spi.map_err(ctx)?;
                // CommandCounterIncrement happens in SPI's next_snapshot
                let cat = spi.catalog().map_err(ctx)?;
                if let crate::spi::SpiStmt::Utility(raw) = special
                    && let parser::ast::Stmt::DeclareCursor(d) = &raw.stmt
                {
                    spi.declare_cursor(sql, d, &body.params, &vals)
                        .map_err(ctx)?;
                } else {
                    spi.execute_one(&cat, sql, special, &vals, 0).map_err(ctx)?;
                }
                newcat = spi.catalog().ok();
                fresh = false;
                continue;
            }
            let last = i + 1 == n;
            let mut rows = Vec::new();
            for (k, step) in p.steps.iter().enumerate() {
                if !body.readonly {
                    // CommandCounterIncrement, then a new snapshot (READ
                    // COMMITTED) or the old one with the new command id.
                    cx.xact.command_counter_increment().map_err(ctx)?;
                    if !fresh && !cx.xact_snapshot {
                        snap = cx.xact.snapshot();
                    }
                    fresh = true;
                    snap.curcid = cx.xact.command_id(false);
                }
                let sql = match &body.src {
                    Source::Text(t, _) => t.as_str(),
                    Source::Stored(_) => "",
                };
                let r = self
                    .run_statement(step, cx, &io, &snap, &vals, last && !all, sql)
                    .map_err(ctx)?;
                if p.tag == Some(k) {
                    rows = r;
                }
            }
            if last
                && let Some(t) = p.tag
                && let Some((exprs, tuple, types)) = &p.result
            {
                self.last_types.replace(types.clone());
                let mut res = Vec::with_capacity(rows.len());
                // The projection evaluates over the statement's row only.
                let pcx = ExecCx::new(
                    cx.cluster,
                    cx.xact,
                    &snap,
                    io,
                    cx.cancel,
                    &p.steps[t].planned,
                );
                for r in rows {
                    let v = exprs
                        .iter()
                        .map(|e| e.eval(&r, &pcx, None))
                        .collect::<Result<Row>>()
                        .map_err(ctx)?;
                    res.push(v);
                }
                out = (res, *tuple);
            }
        }
        Ok(out)
    }

    /// Run one prepared statement with the arguments as parameters; its
    /// rows (just the first if `first_only`).
    #[allow(clippy::too_many_arguments)]
    fn run_statement(
        &self,
        p: &Step,
        cx: &ExecCx,
        io: &IoCx,
        snap: &storage::Snapshot,
        vals: &Row,
        first_only: bool,
        sql: &str,
    ) -> Result<Vec<Row>> {
        let io = IoCx {
            cat: io.cat,
            sp: io.sp,
            cfg: io.cfg,
            dt: io.dt,
            env: io.env,
        };
        if let Some(env) = &cx.io.env {
            crate::aclchk::check_as(io.cat, env.role, env.superuser, &p.perms)?;
        }
        let mut ecx = ExecCx::new(cx.cluster, cx.xact, snap, io, cx.cancel, &p.planned);
        ecx.xact_snapshot = cx.xact_snapshot;
        ecx.read_only = cx.read_only;
        ecx.ext_params = vals.clone();
        // ExecutorStart_hook .. ExecutorEnd_hook (a copy of the plan, as
        // in Spi::execute_one)
        let spi = crate::modules::has_executor_hooks(&ecx.io)
            .then(|| crate::spi::Spi::from_exec(cx, false))
            .flatten();
        let hooked = spi.as_ref().map(|_| {
            let (q, pl) = (p.query.clone(), p.planned.clone());
            crate::Prepared::bare(q, pl, sql.into(), p.span, p.query_id)
        });
        let watch = match (&spi, &hooked) {
            (Some(spi), Some(bp)) => {
                spi.ctx_with(snap, |ctx| crate::modules::executor_start(ctx, bp, vals))?
            }
            _ => None,
        };
        let nest = cx.io.env.map(|e| e.session.nest());
        let (n, rows) = if p.command != CmdType::Select {
            super::modify::run(&ecx, &p.planned.plan)?
        } else {
            let mut node = super::init(&ecx, &p.planned.plan)?;
            let mut rows = Vec::new();
            while let Some(r) = node.next(&ecx)? {
                ecx.check_cancel()?;
                rows.push(r);
                if first_only {
                    break;
                }
            }
            // postquel_end: ExecutorFinish
            ecx.finish()?;
            (rows.len() as u64, rows)
        };
        drop(nest);
        if let (Some(w), Some(spi), Some(bp)) = (watch, &spi, &hooked) {
            spi.ctx_with(snap, |ctx| {
                crate::modules::executor_end(ctx, bp, vals, w, None, n)
            })?;
        }
        cx.notices.borrow_mut().extend(ecx.notices.take());
        Ok(rows)
    }
}

/// `get_func_input_arg_names`: the names of the input parameters, `None`
/// for unnamed ones.
pub(crate) fn input_arg_names(p: &PgProc) -> Vec<Option<String>> {
    let Some(names) = &p.proargnames else {
        return vec![None; p.proargtypes.len()];
    };
    names
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            p.proargmodes
                .as_ref()
                .is_none_or(|m| matches!(m.get(*i), Some(b'i' | b'b' | b'v')))
        })
        .map(|(_, n)| (!n.is_empty()).then(|| n.clone()))
        .collect()
}
